// The part of the binding that Blood's FFI cannot express: nested C structs, and waiting.
//
// Format. Everything crosses as one flat list, in both directions: a number is 8 little-endian
// bytes, a text or byte string is its length as a number and then its bytes. `wire.blood` reads and
// writes the same format, and `abi.blood` has the same `OP_*` and `REPLY_*` codes.
//
// Threads.
// - The pump thread (`pump`) is the only one that waits on Rivet's completion queue. It copies what
//   it gets into two lists and never runs a handler. Answers to calls go to `results`, for the thread
//   that made the call. Events go to `events`, and a byte in `wake_pipe` tells Blood to look there.
// - One of Blood's threads (`hand_out_events` in `serve.blood`) takes the next event that may run, with
//   `rivet_blood_next`, and passes it to a worker. It waits with Blood's own poller. A wait in here
//   would keep one of the few threads that Blood runs at once, and with one CPU no worker would run.
// - A worker calls `begin`, runs the handler, answers with `reply`, then calls `finish`. What it
//   handles is in thread-locals, so an SDK call from another thread has no actor.
//   `rivet_blood_call` starts an operation, and `rivet_blood_wait` blocks the worker for its result.
//
// Order. Events of one actor run at the same time. Rivet waits for the answer to a lifecycle event
// before it sends the next one, and a WebSocket is only read again after its last message was
// handled. So three orders are left to keep here, two of them with lanes: the hooks of one
// connection, the actions of an actor with `one_at_a_time`, and the end of an actor, which comes after
// everything else of that actor.
//
// Replies. Each event with a reply handle gets exactly one answer: from `reply`, from the head of a
// stream, or from `refuse` if it never ran. The first one that Rivet accepts uses the handle up.
//
// Handles. Those that come with an event stay in this file: `finish` or `refuse` releases them, and
// the actor's own one goes with its last event. Rivet does not send one for every actor: see
// `open_actors`. Blood names and releases the ones a handler opens: transactions, sockets, streams and
// holds.
//
// Settings. They arrive as values, and `getenv` fills in the ones that are missing. Nothing here
// changes the environment: the library's threads may read it at any time once they run.
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include "rivetkit.h"

// The version of the library in `lib`, which its C interface does not tell. `e2e.small.restart` checks it.
#define LIBRARY_VERSION "3.1.4"

enum {
    OP_OPEN = 1, OP_REGISTER, OP_SERVE, OP_METRICS, OP_ACTIVE_ACTORS, OP_VARIABLE,
    OP_SQL = 10, OP_TX_SQL, OP_TX_BEGIN, OP_TX_COMMIT, OP_TX_ROLLBACK, OP_TX_RELEASE, OP_SCRIPT, OP_TX_SCRIPT,
    OP_BROADCAST = 20, OP_CONN_LIST, OP_CONN_PARAMS, OP_CONN_SEND, OP_CONN_DISCONNECT,
    OP_SCHEDULE_AFTER = 30, OP_SCHEDULE_AT, OP_SCHEDULE_CANCEL, OP_SCHEDULE_LIST,
    OP_CRON_SET, OP_CRON_EVERY, OP_CRON_DELETE, OP_CRON_LIST,
    OP_SCHEDULE_GET, OP_CRON_GET, OP_CRON_HISTORY,
    OP_SLEEP = 50, OP_DESTROY, OP_KEEP_AWAKE, OP_ALLOW_SLEEP, OP_CLIENT_CONFIG, OP_BACKGROUND, OP_CRASH,
    OP_WS_SEND = 60, OP_WS_CLOSE, OP_WS_RECEIVE, OP_WS_RELEASE,
    OP_STREAM_OPEN = 70, OP_STREAM_WRITE, OP_STREAM_END, OP_STREAM_FAIL, OP_STREAM_RELEASE,
};
enum { REPLY_UNIT, REPLY_BYTES, REPLY_HTTP, REPLY_ERROR };
// Events that are made here. `REGISTRY_WAITING` is one more kind of registry event.
enum { EV_SOCKET = 100, EV_BACKGROUND, EV_LOG, REGISTRY_WAITING = 100 };
// A setting that is on, off or absent.
enum { SAYS_NOTHING, SAYS_YES, SAYS_NO };
enum { LOG_LANE = 2, BATCH = 64, MAX_RUNNING = 1024, QUIET_MS = 250, STOP_GRACE_MS = 5000, WAITING_MS = 3000 };

// An event, or the result of a call.
typedef struct Item {
    struct Item *next;
    // `id` is the token of a call, or the place in `running` of an event that runs.
    uint64_t kind, actor, reply, invocation, cancel, region, id, failed;
    // Events with the same lane run one after another. 0 is no lane.
    uint64_t lane, arrived_ms;
    size_t len, cap;
    unsigned char *bytes;
} Item;

typedef struct { Item *head, *tail; } List;

// These stay for as long as the process: a program can serve, stop, and serve again.
static rk_runtime *rt;
static uint64_t cq;
static int wake_pipe[2];
static bool logs_asked;

// The server that runs. There is one at a time, and `server` counts them. `serving` is true from its
// `OP_OPEN` until `rivet_blood_close`, and `driven` once a thread hands out its events. `use` guards these
// and keeps the registry while somebody looks at it.
static uint64_t server, registry, ready_limit_ms;
static bool serving, driven, pumping, by_signal, serve_failed, gave_up;
static size_t handles_before;
static pthread_t pump_thread;
static pthread_mutex_t use = PTHREAD_MUTEX_INITIALIZER;
static volatile sig_atomic_t stop_requested;

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t result_ready = PTHREAD_COND_INITIALIZER;
static List events, results;
// The events that run. Traffic is what callers send. It gets fewer places than there are, so that an
// actor can always start and stop.
// `call` is set once a worker has the event, and `left` once the reader of its stream has gone.
static struct Slot { bool used, traffic, left; uint64_t actor, lane, call, kind; } running[MAX_RUNNING];
static uint64_t running_count, traffic_count, running_limit, traffic_limit;
static uint64_t waiting_calls, waiting_background, waiting_limit, wait_limit_ms;
static bool pump_done, call_lines, stop_lines;
static _Atomic uint64_t last_token, last_call;

// The event this thread is handling. `context` is the handle its calls go through.
static _Thread_local uint64_t current_actor, current_call, context, invocation, cancel, region, answer, ending;
static _Thread_local size_t slot;
static _Thread_local Item *held;

// --- Writing a list ---

static Item *new_item(void) {
    Item *item = calloc(1, sizeof(Item));
    if (!item) abort();
    return item;
}

static void put_raw(Item *item, const void *data, size_t len) {
    if (item->len + len > item->cap) {
        item->cap = (item->len + len) * 2;
        item->bytes = realloc(item->bytes, item->cap);
        if (!item->bytes) abort();
    }
    if (len) memcpy(item->bytes + item->len, data, len);
    item->len += len;
}

static void put_num(Item *item, uint64_t value) { put_raw(item, &value, sizeof value); }

static void put_text(Item *item, const void *data, size_t len) {
    put_num(item, len);
    put_raw(item, data, len);
}

static void put_buffer(Item *item, rk_buffer *buffer) {
    rk_bytes view = {0};
    if (buffer) view = rk_buffer_bytes(buffer);
    put_text(item, view.ptr, view.len);
    if (buffer) rk_buffer_free(buffer);
}

static void put_error(Item *item, rk_status status, const rk_error *error) {
    item->failed = 1;
    item->len = 0;
    rk_str group = {0}, code = {0}, message = {0}, metadata = {0};
    if (error) {
        group = rk_error_group(error);
        code = rk_error_code(error);
        message = rk_error_message(error);
        metadata = rk_error_metadata_json(error);
    }
    char fallback[32];
    int len = snprintf(fallback, sizeof fallback, "status_%d", (int)status);
    put_text(item, group.len ? group.ptr : "rivet", group.len ? group.len : 5);
    put_text(item, code.len ? code.ptr : fallback, code.len ? code.len : (size_t)len);
    put_text(item, message.ptr, message.len);
    put_text(item, metadata.ptr, metadata.len);
}

static void put_request(Item *item, const rk_http_request *request) {
    put_text(item, request->method.ptr, request->method.len);
    put_text(item, request->uri.ptr, request->uri.len);
    put_num(item, request->header_count);
    for (size_t i = 0; i < request->header_count; i++) {
        put_text(item, request->headers[i].name.ptr, request->headers[i].name.len);
        put_text(item, request->headers[i].value.ptr, request->headers[i].value.len);
    }
    put_text(item, request->body.ptr, request->body.len);
}

// The id and parameters of a connection. Gives the handle back.
static void put_conn(Item *item, uint64_t conn) {
    rk_buffer *id = NULL, *params = NULL;
    if (conn) {
        rk_conn_id(rt, conn, &id, NULL);
        rk_conn_params(rt, conn, &params, NULL);
        rk_conn_release(rt, conn, NULL);
    }
    put_buffer(item, id);
    put_buffer(item, params);
}

static void put_rows(Item *item, const rk_sql_result *rows) {
    put_num(item, rows->column_count);
    for (size_t i = 0; i < rows->column_count; i++) put_text(item, rows->columns[i].ptr, rows->columns[i].len);
    put_num(item, rows->row_count);
    for (size_t i = 0; i < rows->row_count * rows->column_count; i++) {
        const rk_sql_value *cell = &rows->cells[i];
        put_num(item, cell->kind);
        if (cell->kind == RK_SQL_INTEGER) put_num(item, (uint64_t)cell->integer);
        else if (cell->kind == RK_SQL_FLOAT) put_raw(item, &cell->real, sizeof cell->real);
        else if (cell->kind != RK_SQL_NULL) put_text(item, cell->bytes.ptr, cell->bytes.len);
    }
    put_num(item, (uint64_t)rows->changes);
    put_num(item, rows->has_last_insert_row_id);
    put_num(item, (uint64_t)rows->last_insert_row_id);
}

static void put_result(Item *item, const rk_op_result *result) {
    switch (result->kind) {
    case RK_OP_BOOL: put_num(item, result->flag); break;
    case RK_OP_INT: put_num(item, (uint64_t)result->integer); break;
    case RK_OP_HANDLE: put_num(item, result->handle); break;
    case RK_OP_BYTES:
    case RK_OP_OPTIONAL_BYTES: put_text(item, result->bytes.ptr, result->bytes.len); break;
    case RK_OP_JSON: put_text(item, result->json.ptr, result->json.len); break;
    case RK_OP_SQL_RESULT: put_rows(item, result->sql); break;
    default: break;
    }
}

// --- Reading a list ---

typedef struct { const unsigned char *at, *end; } In;

static uint64_t num(In *in) {
    uint64_t value;
    if ((size_t)(in->end - in->at) < sizeof value) abort();
    memcpy(&value, in->at, sizeof value);
    in->at += sizeof value;
    return value;
}

static rk_str text(In *in) {
    size_t len = num(in);
    if ((size_t)(in->end - in->at) < len) abort();
    rk_str view = {(const char *)in->at, len};
    in->at += len;
    return view;
}

static rk_bytes data(In *in) {
    rk_str view = text(in);
    return (rk_bytes){(const uint8_t *)view.ptr, view.len};
}

static rk_sql_value *sql_values(In *in, size_t *count) {
    *count = num(in);
    rk_sql_value *values = calloc(*count + 1, sizeof *values);
    if (!values) abort();
    for (size_t i = 0; i < *count; i++) {
        values[i].kind = (rk_sql_value_kind)num(in);
        if (values[i].kind == RK_SQL_INTEGER) values[i].integer = (int64_t)num(in);
        else if (values[i].kind == RK_SQL_FLOAT) { uint64_t bits = num(in); memcpy(&values[i].real, &bits, 8); }
        else if (values[i].kind != RK_SQL_NULL) values[i].bytes = data(in);
    }
    return values;
}

// --- Lists of items ---

static void append(List *list, Item *item) {
    if (list->tail) list->tail->next = item;
    else list->head = item;
    list->tail = item;
}

static void unlink_item(List *list, Item *prev, Item *item) {
    if (prev) prev->next = item->next;
    else list->head = item->next;
    if (list->tail == item) list->tail = prev;
}

static void wake(void) {
    // A full pipe already has a byte that wakes the reader.
    if (write(wake_pipe[1], "", 1) < 0) return;
}

static void add_event(Item *item) {
    pthread_mutex_lock(&lock);
    append(&events, item);
    pthread_mutex_unlock(&lock);
    wake();
}

static void add_result(Item *item) {
    pthread_mutex_lock(&lock);
    append(&results, item);
    pthread_cond_broadcast(&result_ready);
    pthread_mutex_unlock(&lock);
}

static uint64_t now_ms(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (uint64_t)now.tv_sec * 1000 + (uint64_t)now.tv_nsec / 1000000;
}

// --- Which event may run ---

// What callers send, as opposed to what Rivet needs answered to keep an actor going.
static bool is_traffic(const Item *item) {
    return item->kind == RK_EV_ACTION || item->kind == RK_EV_ON_REQUEST || item->kind == RK_EV_ON_WEBSOCKET
        || item->kind == EV_SOCKET || item->kind == EV_BACKGROUND;
}

static bool may_run(const Item *item) {
    if (is_traffic(item) && traffic_count >= traffic_limit) return false;
    if (item->kind == RK_EV_ACTOR_ENDED)
        for (Item *earlier = events.head; earlier != item; earlier = earlier->next)
            if (earlier->actor == item->actor) return false;
    uint64_t seen = 0;
    for (int i = 0; seen < running_count; i++) {
        if (!running[i].used) continue;
        seen++;
        if (item->lane && running[i].lane == item->lane) return false;
        if (item->kind == RK_EV_ACTOR_ENDED && running[i].actor == item->actor) return false;
    }
    return true;
}

static uint64_t lane_of(const unsigned char *id, size_t len) {
    uint64_t hash = 14695981039346656037u;
    for (size_t i = 0; i < len; i++) hash = (hash ^ id[i]) * 1099511628211u;
    return hash | 1;
}

// The actors whose actions take turns, by type and by handle. Only `Config.one_at_a_time` puts any here.
static struct { char **types; size_t type_count; uint64_t *actors; size_t count, cap; } ordered;

static bool takes_turns(uint64_t actor) {
    for (size_t i = 0; i < ordered.count; i++)
        if (ordered.actors[i] == actor) return true;
    return false;
}

static void actor_starts(uint64_t actor, rk_str type) {
    bool found = false;
    for (size_t i = 0; i < ordered.type_count; i++)
        found |= strlen(ordered.types[i]) == type.len && !memcmp(ordered.types[i], type.ptr, type.len);
    if (!found) return;
    if (ordered.count == ordered.cap) {
        ordered.cap = ordered.cap ? ordered.cap * 2 : 16;
        ordered.actors = realloc(ordered.actors, ordered.cap * sizeof *ordered.actors);
        if (!ordered.actors) abort();
    }
    ordered.actors[ordered.count++] = actor;
}

static void actor_ends(uint64_t actor) {
    for (size_t i = 0; i < ordered.count; i++)
        if (ordered.actors[i] == actor) ordered.actors[i--] = ordered.actors[--ordered.count];
}

// The actors that have started and not ended. Only the pump thread uses it. Rivet sends no end for an
// actor whose handler outlives `Config.sleep_grace_ms`, nor for some that are still starting when a stop
// begins. The first kind ends here when it starts again, and the pump ends what is left once Rivet has
// stopped, so the table is empty between two servers.
typedef struct { uint64_t handle; char *id; size_t id_len; } OpenActor;
static struct { OpenActor *all; size_t count, cap; } open_actors;
static size_t unended;
static bool stopping;

static void forget_actor(size_t place) {
    free(open_actors.all[place].id);
    open_actors.all[place] = open_actors.all[--open_actors.count];
}

// Returns the handle of this actor's last run if that has not ended, or 0. Rivet starts an actor again
// only once its last run is over.
static uint64_t actor_opens(uint64_t handle, rk_str id) {
    uint64_t last = 0;
    for (size_t i = 0; i < open_actors.count && !last; i++) {
        OpenActor *open = &open_actors.all[i];
        if (open->id_len != id.len || memcmp(open->id, id.ptr, id.len)) continue;
        last = open->handle;
        forget_actor(i);
    }
    if (open_actors.count == open_actors.cap) {
        open_actors.cap = open_actors.cap ? open_actors.cap * 2 : 16;
        open_actors.all = realloc(open_actors.all, open_actors.cap * sizeof *open_actors.all);
        if (!open_actors.all) abort();
    }
    char *copy = malloc(id.len + 1);
    if (!copy) abort();
    memcpy(copy, id.ptr, id.len);
    open_actors.all[open_actors.count++] = (OpenActor){handle, copy, id.len};
    return last;
}

static void actor_closes(uint64_t handle) {
    for (size_t i = 0; i < open_actors.count; i++)
        if (open_actors.all[i].handle == handle) { forget_actor(i); break; }
}

// The end that Rivet does not send. Its handler and `finish` release what belongs to the actor.
static void end_actor(uint64_t handle) {
    Item *end = new_item();
    end->kind = RK_EV_ACTOR_ENDED;
    end->actor = handle;
    actor_ends(handle);
    add_event(end);
}

static void free_item(Item *item) {
    free(item->bytes);
    free(item);
}

static bool is_call(const Item *item) {
    return item->kind == RK_EV_ACTION || item->kind == RK_EV_ON_REQUEST || item->kind == RK_EV_ON_WEBSOCKET;
}

// Uses the handle up. If the caller is gone, so is the answer.
static void fail_reply(uint64_t reply, const char *group, const char *code, const char *message) {
    rk_str none = {0};
    rk_reply_error(rt, reply, (rk_str){group, strlen(group)}, (rk_str){code, strlen(code)}, (rk_str){message, strlen(message)}, none, NULL);
}

// Answers a call that no handler has seen, and gives back all it holds.
static void refuse(Item *item) {
    if (item->kind == RK_EV_ON_WEBSOCKET) {
        uint64_t socket;
        memcpy(&socket, item->bytes, sizeof socket);
        rk_ws_release(rt, socket, NULL);
    }
    fail_reply(item->reply, "actor", "overloaded", "too many calls are waiting in this program");
    if (item->invocation) rk_actor_ctx_release(rt, item->invocation, NULL);
    if (item->cancel) rk_cancel_token_release(rt, item->cancel, NULL);
    free_item(item);
}

static bool nobody_waits(const Item *item) {
    bool cancelled = false;
    if (item->cancel) rk_cancel_token_is_cancelled(rt, item->cancel, &cancelled, NULL);
    return cancelled;
}

// Drops the waiting calls whose callers have given up, and refuses those that waited too long for a
// thread: every thread may be held by a call that waits for one of them. A call with a lane waits for
// its turn instead, and may do so until its caller gives up.
static void sweep_waiting(void) {
    static uint64_t swept_ms;
    uint64_t now = now_ms();
    if (now - swept_ms < QUIET_MS) return;
    swept_ms = now;
    List refused = {0};
    pthread_mutex_lock(&lock);
    for (Item *prev = NULL, *item = events.head, *next; item; item = next) {
        next = item->next;
        bool too_long = !item->lane && now - item->arrived_ms > wait_limit_ms;
        if (is_call(item) && (too_long || nobody_waits(item))) {
            unlink_item(&events, prev, item);
            waiting_calls--;
            item->next = NULL;
            append(&refused, item);
        } else {
            prev = item;
        }
    }
    pthread_mutex_unlock(&lock);
    // An actor may end once none of its calls wait.
    if (refused.head) wake();
    for (Item *item = refused.head, *next; item; item = next) {
        next = item->next;
        refuse(item);
    }
}

// Queues a call, or refuses it when too many wait already: memory for them must not grow forever.
static void add_call(Item *item) {
    pthread_mutex_lock(&lock);
    bool room = waiting_calls < waiting_limit;
    if (room) {
        waiting_calls++;
        append(&events, item);
    }
    pthread_mutex_unlock(&lock);
    if (room) wake();
    else refuse(item);
}

// --- The completion queue ---

// A socket receive completes as an event of its actor. Its tag is a pointer to this, marked with
// the top bit, which no token reaches.
typedef struct { uint64_t actor, ws; } Receive;
// A stream whose reader has left completes with its call, marked with `READER`.
static const uint64_t RECEIVE = 1ull << 63, LOG = 1ull << 62, READER = 1ull << 61;

static void reader_left(uint64_t call) {
    pthread_mutex_lock(&lock);
    for (int i = 0; i < MAX_RUNNING; i++) running[i].left |= running[i].used && running[i].call == call;
    pthread_mutex_unlock(&lock);
}

static void put_failure(Item *item, const char *group, const char *code, const char *message) {
    item->failed = 1;
    put_text(item, group, strlen(group));
    put_text(item, code, strlen(code));
    put_text(item, message, strlen(message));
    put_text(item, NULL, 0);
}

static void read_socket(Item *item, const rk_completion *c) {
    Receive *receive = (Receive *)(uintptr_t)(c->user_data & ~RECEIVE);
    item->kind = EV_SOCKET;
    item->actor = receive->actor;
    rk_ws_message closed = {.closed = true, .close_code = 1006};
    const rk_ws_message *message = &closed;
    if (c->status == RK_STATUS_OK) message = &((const rk_op_result *)c->payload)->ws_message;
    put_num(item, receive->ws);
    put_num(item, message->closed);
    put_num(item, message->closed ? message->close_code : message->binary);
    if (message->closed) put_text(item, message->close_reason.ptr, message->close_reason.len);
    else put_text(item, message->data.ptr, message->data.len);
    free(receive);
}

static void read_event(Item *item, const rk_completion *c) {
    switch (c->kind) {
    case RK_EV_ACTOR_STARTING: {
        const rk_ev_actor_starting *ev = c->payload;
        uint64_t last = actor_opens(c->actor, ev->actor_id);
        if (last) end_actor(last);
        actor_starts(c->actor, ev->name);
        put_text(item, ev->actor_id.ptr, ev->actor_id.len);
        put_text(item, ev->name.ptr, ev->name.len);
        put_text(item, ev->key_json.ptr, ev->key_json.len);
        put_text(item, ev->region.ptr, ev->region.len);
        put_num(item, ev->is_new);
        break;
    }
    case RK_EV_ON_CREATE: {
        const rk_ev_create *ev = c->payload;
        put_text(item, ev->input.ptr, ev->has_input ? ev->input.len : 0);
        break;
    }
    case RK_EV_ACTOR_ENDED:
        actor_ends(c->actor);
        actor_closes(c->actor);
        break;
    case RK_EV_ACTION: {
        if (takes_turns(c->actor)) item->lane = lane_of((const unsigned char *)&c->actor, sizeof c->actor);
        const rk_ev_action *ev = c->payload;
        put_text(item, ev->name.ptr, ev->name.len);
        put_text(item, ev->args.ptr, ev->args.len);
        put_num(item, ev->has_scheduled_fire);
        put_conn(item, ev->conn);
        break;
    }
    case RK_EV_ON_BEFORE_CONNECT: {
        const rk_ev_conn *ev = c->payload;
        put_text(item, NULL, 0);
        put_text(item, ev->params.ptr, ev->params.len);
        put_num(item, ev->has_request);
        if (ev->has_request) put_request(item, &ev->request);
        break;
    }
    case RK_EV_ON_CONNECT: {
        const rk_ev_conn *ev = c->payload;
        put_conn(item, ev->conn);
        item->lane = lane_of(item->bytes, item->len);
        put_num(item, ev->has_request);
        if (ev->has_request) put_request(item, &ev->request);
        break;
    }
    case RK_EV_ON_DISCONNECT_FINAL:
        put_conn(item, ((const rk_ev_conn *)c->payload)->conn);
        item->lane = lane_of(item->bytes, item->len);
        break;
    case RK_EV_ON_BEFORE_SUBSCRIBE: {
        const rk_ev_subscribe *ev = c->payload;
        put_conn(item, ev->conn);
        item->lane = lane_of(item->bytes, item->len);
        put_text(item, ev->event_name.ptr, ev->event_name.len);
        break;
    }
    case RK_EV_ON_REQUEST: put_request(item, &((const rk_ev_request *)c->payload)->request); break;
    case RK_EV_ON_WEBSOCKET: {
        const rk_ev_websocket *ev = c->payload;
        rk_http_request none = {0};
        put_num(item, ev->ws);
        put_conn(item, ev->conn);
        put_request(item, ev->has_request ? &ev->request : &none);
        break;
    }
    case RK_EV_REGISTRY: put_num(item, ((const rk_ev_registry *)c->payload)->event); break;
    default: break;
    }
}

static bool shutdown_done, serve_ended, answered;
static uint64_t stop_line_from;

// `RIVET_BLOOD_LOG_STOP`: when each stage of a stop was over, and what still ran every second.
static void stop_line(const char *stage) {
    if (!stop_lines) return;
    if (!stop_line_from) stop_line_from = now_ms();
    fprintf(stderr, "rivet: stop: %5llu ms: %s", (unsigned long long)(now_ms() - stop_line_from), stage);
    pthread_mutex_lock(&lock);
    for (int i = 0; i < MAX_RUNNING; i++)
        if (running[i].used) fprintf(stderr, " [runs: kind %llu, actor %llu]", (unsigned long long)running[i].kind, (unsigned long long)running[i].actor);
    for (Item *item = events.head; item; item = item->next)
        fprintf(stderr, " [waits: kind %llu, actor %llu]", (unsigned long long)item->kind, (unsigned long long)item->actor);
    pthread_mutex_unlock(&lock);
    fprintf(stderr, "\n");
}

static void add_registry_event(uint64_t event) {
    Item *item = new_item();
    item->kind = RK_EV_REGISTRY;
    put_num(item, event);
    add_event(item);
}

static void route(const rk_completion *c) {
    bool is_answer = false;
    // Both are asked for when a handler wants to know: see `rivet_blood_cancelled`.
    if (c->kind == RK_EV_ACTOR_ABORTED || c->kind == RK_EV_CANCELLED) return;
    if (c->kind == RK_EV_REGISTRY) {
        // A word from a server before this one.
        if (c->user_data != server) return;
        rk_registry_event event = c->payload ? ((const rk_ev_registry *)c->payload)->event : RK_REGISTRY_SERVE_ENDED;
        if (event == RK_REGISTRY_SHUTDOWN_DONE) shutdown_done = true;
        if (event == RK_REGISTRY_SHUTDOWN_DONE) stop_line("the library has shut down");
        if (event == RK_REGISTRY_SERVE_ENDED) stop_line("serving has ended");
        if (event == RK_REGISTRY_READY) is_answer = true;
        if (event == RK_REGISTRY_SERVE_ENDED) {
            serve_ended = true;
            serve_failed = c->status != RK_STATUS_OK || !stopping;
        }
        // This is no answer yet: the end of serving follows, and says why there is none.
        if (event == RK_REGISTRY_READY && c->status != RK_STATUS_OK) return;
    }
    if (c->kind == RK_EV_OP_COMPLETE && c->user_data == 0) return;
    if (c->kind == RK_EV_OP_COMPLETE && !(c->user_data & RECEIVE) && (c->user_data & READER)) {
        if (c->status == RK_STATUS_OK) reader_left(c->user_data & ~READER);
        return;
    }

    Item *item = new_item();
    item->kind = c->kind;
    item->actor = c->actor;
    item->reply = c->reply;
    item->invocation = c->invocation;
    item->cancel = c->cancel;
    item->arrived_ms = now_ms();
    item->id = c->user_data;
    bool receive = c->kind == RK_EV_OP_COMPLETE && (c->user_data & RECEIVE);
    if (c->kind == RK_EV_OP_COMPLETE && c->user_data == LOG) {
        // One at a time: `finish` asks for the next line once this one is printed. The rest waits in
        // the library, which drops lines when there are too many. The lane keeps lines from here on
        // out of the places for callers.
        item->kind = EV_LOG;
        item->lane = LOG_LANE;
        if (c->status == RK_STATUS_OK && c->payload) put_result(item, c->payload);
        add_event(item);
        return;
    }
    if (receive) read_socket(item, c);
    else if (c->status != RK_STATUS_OK) put_error(item, c->status, c->error);
    else if (c->kind == RK_EV_OP_COMPLETE) { if (c->payload) put_result(item, c->payload); }
    else read_event(item, c);

    if (c->kind == RK_EV_OP_COMPLETE && !receive) add_result(item);
    else if (is_call(item)) add_call(item);
    else add_event(item);
    // After its event, so that who waits for the answer finds it.
    if (is_answer) {
        pthread_mutex_lock(&lock);
        answered = true;
        pthread_mutex_unlock(&lock);
        wake();
    }
}

// Nothing is left to handle. Log lines do not count: Rivet writes them until the very end.
static bool all_quiet(void) {
    pthread_mutex_lock(&lock);
    bool quiet = true;
    for (Item *item = events.head; item; item = item->next) quiet &= item->kind == EV_LOG;
    for (int i = 0; i < MAX_RUNNING; i++) quiet &= !running[i].used || running[i].lane == LOG_LANE;
    pthread_mutex_unlock(&lock);
    return quiet;
}

// The pump thread, from `serve` until Rivet has stopped and no event is left.
static void *pump(void *unused) {
    (void)unused;
    rk_completion batch[BATCH];
    uint64_t give_up_at = 0, line_at = 0, waiting_at = now_ms() + WAITING_MS;
    uint64_t started = now_ms();
    uint64_t too_late_at = ready_limit_ms && ready_limit_ms < UINT64_MAX - started ? started + ready_limit_ms : UINT64_MAX;
    bool told = false;
    for (;;) {
        if (stop_requested && !stopping) {
            pthread_mutex_lock(&lock);
            stopping = true;
            pthread_mutex_unlock(&lock);
            wake();
            stop_line("asked to stop");
            rk_registry_shutdown(rt, registry, server, NULL);
        }
        if (stopping && stop_lines && now_ms() > line_at) {
            line_at = now_ms() + 1000;
            stop_line("waiting");
        }
        size_t count = 0;
        uint64_t batch_id = 0;
        rk_status status = rk_cq_wait(rt, cq, batch, BATCH, QUIET_MS, &count, &batch_id, NULL);
        if (status != RK_STATUS_OK) {
            fprintf(stderr, "rivet: the completion queue failed with status %d\n", (int)status);
            _exit(1);
        }
        bool quiet = true;
        for (size_t i = 0; i < count; i++) {
            quiet &= batch[i].kind == RK_EV_OP_COMPLETE && batch[i].user_data == LOG;
            route(&batch[i]);
        }
        if (count) rk_cq_release(rt, cq, batch_id, NULL);
        sweep_waiting();
        if (!answered && !stopping && !serve_ended && now_ms() > waiting_at) {
            waiting_at = UINT64_MAX;
            add_registry_event(REGISTRY_WAITING);
        }
        if (!answered && !stopping && !serve_ended && now_ms() > too_late_at) {
            too_late_at = UINT64_MAX;
            Item *late = new_item();
            late->kind = RK_EV_REGISTRY;
            put_failure(late, "rivet", "not_ready", "no answer from the Engine in time");
            add_event(late);
        }

        if (serve_ended && (shutdown_done || !stopping)) {
            if (!give_up_at) give_up_at = now_ms() + STOP_GRACE_MS;
            // The last log lines still come, one by one.
            if (quiet && all_quiet() && (!count || now_ms() > give_up_at)) break;
            // Rivet has stopped. A handler that is still waiting for something has nobody to answer.
            if (now_ms() > give_up_at) {
                // `serve` is all the program does, so it ends here. A program that stops a server from
                // code goes on, and has to wait: its handlers cannot be ended from outside.
                if (by_signal) {
                    fprintf(stderr, "rivet: stopped with %llu events still running\n", (unsigned long long)running_count);
                    _exit(1);
                }
                if (!told) fprintf(stderr, "rivet: waiting for %llu events that still run\n", (unsigned long long)running_count);
                told = true;
            }
        }
    }
    // Rivet has shut down and no handler runs, so nothing calls into these actors any more. Rivet
    // keeps its own reference to an actor, so it does not notice when the handle goes.
    unended = open_actors.count;
    while (open_actors.count) {
        end_actor(open_actors.all[0].handle);
        forget_actor(0);
    }
    if (stopping) stop_line("no other event is left");
    pthread_mutex_lock(&lock);
    pump_done = true;
    pthread_mutex_unlock(&lock);
    wake();
    return NULL;
}

// The first Ctrl+C stops the actors in order, a second one ends the process.
static void on_stop_signal(int number) {
    signal(number, SIG_DFL);
    stop_requested = 1;
}

// --- Calls from Blood ---

static char *copy_text(rk_str view) {
    char *copy = calloc(view.len + 1, 1);
    if (!copy) abort();
    memcpy(copy, view.ptr, view.len);
    return copy;
}

// A number from the program, or else from the environment.
static uint64_t setting(uint64_t given, const char *name, uint64_t usual) {
    const char *value = getenv(name);
    if (!given && value) given = strtoull(value, NULL, 10);
    return given ? given : usual;
}

// What stays for the whole process.
static rk_status open_library(rk_str filter, rk_error **error) {
    if (rt) return RK_STATUS_OK;
    if (!filter.len) {
        const char *usual = getenv("RIVET_LOG_LEVEL");
        if (!usual || !*usual) usual = getenv("RUST_LOG");
        if (!usual) usual = "warn";
        filter = (rk_str){usual, strlen(usual)};
    }
    rk_tracing_init(filter, RK_TRACING_FORMAT_HOST);
    if (!wake_pipe[1] && pipe(wake_pipe)) return RK_STATUS_ERROR;
    for (int i = 0; i < 2; i++) {
        fcntl(wake_pipe[i], F_SETFL, O_NONBLOCK);
        fcntl(wake_pipe[i], F_SETFD, FD_CLOEXEC);
    }
    rk_status status = rk_runtime_new(0, 0, &rt, error);
    return status ? status : rk_cq_new(rt, 4096, &cq, error);
}

// Makes this the server of the program, unless there is one. All of it in one step: until then another
// thread may still ask to stop the server before this one, and must not reach this one.
static bool take_place(void) {
    pthread_mutex_lock(&use);
    bool free_place = !serving;
    if (free_place) {
        serving = true;
        server++;
        registry = 0;
        stop_requested = 0;
        driven = pumping = gave_up = serve_failed = shutdown_done = serve_ended = answered = pump_done = stopping = false;
        stop_line_from = unended = 0;
    }
    pthread_mutex_unlock(&use);
    return free_place;
}

// Begins a server.
static rk_status open_server(In *in, rk_error **error) {
    if (rk_abi_version() != RK_ABI_VERSION) return RK_STATUS_INVALID_STATE;
    ordered.count = 0;
    while (ordered.type_count) free(ordered.types[--ordered.type_count]);

    by_signal = num(in);
    ready_limit_ms = num(in);
    running_limit = num(in);
    rk_str filter = text(in);
    uint64_t lines = num(in);
    // For tests and for programs that must stay small.
    uint64_t wanted = setting(num(in), "RIVET_BLOOD_MAX_RUNNING", running_limit);
    if (wanted < running_limit) running_limit = wanted;
    if (running_limit < 2) running_limit = 2;
    uint64_t kept_free = running_limit / 8 ? running_limit / 8 : 1;
    traffic_limit = running_limit - kept_free;
    waiting_limit = setting(num(in), "RIVET_BLOOD_MAX_WAITING", 4096);
    wait_limit_ms = setting(num(in), "RIVET_BLOOD_MAX_WAIT_MS", 15000);
    const char *usual = getenv("RIVET_LOG_CALLS");
    call_lines = lines == SAYS_NOTHING ? !usual || (strcmp(usual, "0") && strcmp(usual, "false")) : lines == SAYS_YES;
    stop_lines = getenv("RIVET_BLOOD_LOG_STOP");
    rk_status status = open_library(filter, error);
    if (status) return status;
    handles_before = rk_runtime_live_handles(rt);
    return rk_registry_new(rt, cq, &registry, error);
}

// Metrics and counts, from any thread and at any time.
static rk_status look_at(uint32_t op, uint64_t wanted, rk_buffer **text, Item *out, rk_error **error) {
    rk_status status = RK_STATUS_INVALID_STATE;
    pthread_mutex_lock(&use);
    if (serving && wanted == server && registry) {
        size_t count = 0;
        if (op == OP_METRICS) status = rk_registry_metrics(rt, registry, text, error);
        else status = rk_registry_active_actor_count(rt, registry, &count, error);
        if (op == OP_ACTIVE_ACTORS && !status) put_num(out, count);
    }
    pthread_mutex_unlock(&use);
    return status;
}

// A setting of an actor. 0 leaves it to Rivet.
static int64_t limit(In *in) {
    uint64_t value = num(in);
    return value ? (int64_t)value : -1;
}

static rk_status register_actor(In *in, rk_error **error) {
    rk_str name = text(in);
    uint64_t mask = num(in);
    if (num(in)) {
        ordered.types = realloc(ordered.types, (ordered.type_count + 1) * sizeof *ordered.types);
        if (!ordered.types) abort();
        ordered.types[ordered.type_count++] = copy_text(name);
    }
    bool no_sleep = num(in);
    rk_actor_config config = {
        .has_database = true, .no_sleep = no_sleep,
        .state_save_interval_ms = -1, .create_state_timeout_ms = -1, .on_create_timeout_ms = -1,
        .create_vars_timeout_ms = -1, .create_conn_state_timeout_ms = -1,
        .on_before_connect_timeout_ms = -1, .on_connect_timeout_ms = -1, .on_migrate_timeout_ms = -1,
        .on_wake_timeout_ms = -1, .on_before_actor_start_timeout_ms = -1,
        .action_timeout_ms = -1, .on_request_timeout_ms = -1,
        .sleep_timeout_ms = -1, .sleep_grace_period_ms = -1,
        .connection_liveness_timeout_ms = -1, .connection_liveness_interval_ms = -1,
        .max_queue_size = -1, .max_schedules = -1, .max_queue_message_size = -1,
        .max_incoming_message_size = -1, .max_outgoing_message_size = -1, .tracing_sampler = -1.0,
    };
    config.icon = text(in);
    config.has_icon = config.icon.len;
    config.sleep_timeout_ms = limit(in);
    config.sleep_grace_period_ms = limit(in);
    config.action_timeout_ms = limit(in);
    config.on_create_timeout_ms = limit(in);
    config.on_wake_timeout_ms = limit(in);
    config.on_before_connect_timeout_ms = limit(in);
    config.on_connect_timeout_ms = limit(in);
    config.on_request_timeout_ms = limit(in);
    config.connection_liveness_timeout_ms = limit(in);
    config.connection_liveness_interval_ms = limit(in);
    config.max_incoming_message_size = limit(in);
    config.max_outgoing_message_size = limit(in);
    config.websocket_inbox_capacity = (int64_t)num(in);
    config.max_schedules = limit(in);
    uint64_t factory = 0;
    rk_status status = rk_actor_factory_new(rt, cq, &config, mask, &factory, error);
    if (status) return status;
    status = rk_registry_register(rt, registry, name, factory, error);
    rk_actor_factory_release(rt, factory, NULL);
    return status;
}

static rk_status serve(In *in, rk_error **error) {
    // Without a config, Rivet reads all of it from the environment. `target_of` in `serve.blood` has the
    // same rules, for a program that says some of it.
    bool configured = num(in);
    rk_serve_config config = {
        .serverless_package_version = {LIBRARY_VERSION, sizeof LIBRARY_VERSION - 1},
        .serverless_validate_endpoint = true, .serverless_max_start_payload_bytes = 1048576, .serverless_cache_envoy = true,
    };
    if (configured) {
        config.version = (uint32_t)num(in);
        config.endpoint = text(in);
        config.namespace_ = text(in);
        config.token = text(in);
        config.pool_name = text(in);
        config.engine_spawn = num(in) ? RK_ENGINE_SPAWN_ALWAYS : RK_ENGINE_SPAWN_NEVER;
        config.engine_host = text(in);
        config.engine_port = (uint16_t)num(in);
        config.engine_binary_path = text(in);
        config.engine_auto_download = num(in);
        config.start_services = num(in);
        config.services_binary_path = text(in);
        config.has_token = config.token.len;
        config.has_engine_host = config.engine_host.len;
        config.has_engine_port = config.engine_port;
        config.has_engine_binary_path = config.engine_binary_path.len;
        config.has_services_binary_path = config.services_binary_path.len;
    }
    if (by_signal) {
        signal(SIGINT, on_stop_signal);
        signal(SIGTERM, on_stop_signal);
    }
    rk_status status = rk_registry_serve(rt, registry, configured ? &config : NULL, server, error);
    bool started = !status;
    if (!status) status = rk_registry_wait_ready(rt, registry, server, error);
    // One request for a log line is open at any time, between two servers too.
    if (!status && !logs_asked) logs_asked = !rk_log_recv(rt, cq, LOG, NULL);
    if (!status) pumping = !pthread_create(&pump_thread, NULL, pump, NULL);
    // Releasing the registry does not stop it, and nobody else would.
    if (started && !pumping) rk_registry_shutdown(rt, registry, server, NULL);
    return status || pumping ? status : RK_STATUS_ERROR;
}

static rk_status with_conn(uint32_t op, In *in, Item *out, rk_error **error) {
    uint64_t conn = 0;
    rk_status status = rk_actor_ctx_conn(rt, context, text(in), &conn, error);
    if (status) return status;
    if (op == OP_CONN_PARAMS) {
        rk_buffer *params = NULL;
        status = rk_conn_params(rt, conn, &params, error);
        if (!status) put_buffer(out, params);
    } else if (op == OP_CONN_SEND) {
        rk_str name = text(in);
        rk_bytes args = data(in);
        status = rk_conn_send(rt, conn, name, args, error);
    } else {
        // This completes after the disconnect hook, which waits for the current event to end.
        status = rk_conn_disconnect(rt, conn, true, text(in), 0, error);
    }
    rk_conn_release(rt, conn, NULL);
    return status;
}

// Asks for the next message. It arrives as an `EV_SOCKET` of the current actor.
static rk_status receive_from(uint64_t ws, rk_error **error) {
    Receive *receive = malloc(sizeof *receive);
    if (!receive) abort();
    *receive = (Receive){current_actor, ws};
    rk_status status = rk_ws_recv(rt, ws, (uint64_t)(uintptr_t)receive | RECEIVE, error);
    if (status) free(receive);
    return status;
}

static rk_status begin_transaction(In *in, uint64_t token, rk_error **error) {
    uint64_t timeout_ms = num(in);
    return rk_sql_begin_transaction(rt, context, timeout_ms, text(in), token, error);
}

static rk_status sql(uint32_t op, uint64_t tx, In *in, uint64_t token, rk_error **error) {
    rk_str statement = text(in);
    size_t count = 0;
    rk_sql_value *values = sql_values(in, &count);
    rk_status status = op == OP_SQL
        ? rk_sql_execute(rt, context, statement, values, count, token, error)
        : rk_sql_tx_execute(rt, tx, statement, values, count, token, error);
    free(values);
    return status;
}

static rk_status cron_history(In *in, uint64_t token, rk_error **error) {
    rk_str name = text(in);
    uint64_t limit = num(in);
    return rk_cron_history(rt, context, name, limit, (int64_t)limit, token, error);
}

static rk_status schedule(uint32_t op, In *in, uint64_t token, rk_error **error) {
    if (op == OP_SCHEDULE_AFTER || op == OP_SCHEDULE_AT) {
        uint64_t ms = num(in);
        rk_str action = text(in);
        rk_bytes args = data(in);
        return op == OP_SCHEDULE_AFTER ? rk_schedule_after(rt, context, ms, action, args, token, error)
                                       : rk_schedule_at(rt, context, (int64_t)ms, action, args, token, error);
    }
    rk_str name = text(in);
    if (op == OP_CRON_EVERY) {
        uint64_t ms = num(in);
        rk_str action = text(in);
        rk_bytes args = data(in);
        uint64_t keep = num(in);
        return rk_cron_every(rt, context, name, (int64_t)ms, action, args, keep, (int64_t)keep - 1, token, error);
    }
    rk_str expression = text(in), timezone = text(in), action = text(in);
    rk_bytes args = data(in);
    uint64_t keep = num(in);
    return rk_cron_set(rt, context, name, expression, true, timezone, action, args, keep, (int64_t)keep - 1, token, error);
}

// The caller has given up on the event this thread handles, or the actor has to stop.
bool rivet_blood_cancelled(void) {
    if (!current_call) return false;
    bool cancelled = false;
    if (cancel) rk_cancel_token_is_cancelled(rt, cancel, &cancelled, NULL);
    else if (region) rk_actor_ctx_aborted(rt, current_actor, &cancelled, NULL);
    pthread_mutex_lock(&lock);
    cancelled |= running[slot].left;
    pthread_mutex_unlock(&lock);
    return cancelled;
}

// The ops that start something. The others end something, which a cancelled call still has to do.
static bool starts_work(uint32_t op) {
    switch (op) {
    case OP_SQL: case OP_TX_SQL: case OP_SCRIPT: case OP_TX_SCRIPT: case OP_TX_BEGIN: case OP_TX_COMMIT:
    case OP_BROADCAST: case OP_CONN_SEND:
    case OP_SCHEDULE_AFTER: case OP_SCHEDULE_AT: case OP_CRON_SET: case OP_CRON_EVERY:
    case OP_KEEP_AWAKE: case OP_BACKGROUND: case OP_CLIENT_CONFIG:
    case OP_STREAM_OPEN: case OP_STREAM_WRITE: return true;
    default: return false;
    }
}

// An action of the current actor as an event of its own. The hold keeps the actor awake until it ends.
static rk_status start_background(In *in, rk_error **error) {
    uint64_t awake = 0;
    rk_status status = rk_actor_ctx_keep_awake_begin(rt, current_actor, &awake, error);
    if (status) return status;
    rk_str name = text(in), args = text(in);
    Item *item = new_item();
    item->kind = EV_BACKGROUND;
    item->actor = current_actor;
    item->region = awake;
    put_text(item, name.ptr, name.len);
    put_text(item, args.ptr, args.len);
    pthread_mutex_lock(&lock);
    waiting_background++;
    pthread_mutex_unlock(&lock);
    add_event(item);
    return status;
}

static rk_header *read_headers(In *in, size_t *count) {
    *count = num(in);
    rk_header *headers = calloc(*count + 1, sizeof *headers);
    if (!headers) abort();
    for (size_t i = 0; i < *count; i++) {
        headers[i].name = text(in);
        headers[i].value = text(in);
    }
    return headers;
}

// Answers the current HTTP request with a head. The body follows.
static rk_status open_stream(In *in, uint64_t *stream, rk_error **error) {
    if (!answer) return RK_STATUS_INVALID_STATE;
    uint16_t status = (uint16_t)num(in);
    size_t count = 0;
    rk_header *headers = read_headers(in, &count);
    rk_status opened = rk_reply_http_stream(rt, answer, status, headers, count, stream, error);
    free(headers);
    if (!opened || opened == RK_STATUS_STALE_REPLY) answer = 0;
    if (!opened) rk_http_stream_closed_watch(rt, *stream, current_call | READER, NULL);
    return opened;
}

int32_t rivet_blood_close(void);

// Starts `op` on `target`, or on the current actor. `rivet_blood_wait(token)` returns its result,
// except for the calls that finish on their own: those are given token 0.
void rivet_blood_call(uint32_t op, uint64_t target, uint64_t token, const unsigned char *args, size_t len) {
    In in = {args, args + len};
    Item *out = new_item();
    out->id = token;
    rk_error *error = NULL;
    rk_status status = RK_STATUS_OK;
    rk_buffer *json = NULL;
    uint64_t handle = 0;
    bool later = false;
    if (starts_work(op) && rivet_blood_cancelled()) {
        put_failure(out, "actor", "aborted", "this call was cancelled");
        add_result(out);
        return;
    }
    if (op == OP_BACKGROUND && waiting_background >= waiting_limit) {
        put_failure(out, "actor", "overloaded", "too much background work is waiting in this program");
        add_result(out);
        return;
    }
    if (op == OP_SERVE && rk_runtime_mode_from_env() == RK_RUNTIME_MODE_SERVERLESS) {
        put_failure(out, "rivet", "unsupported", "serverless mode: Rivet Engine 3 has no serverless pools. Unset RIVETKIT_RUNTIME_MODE");
        add_result(out);
        return;
    }
    if (op == OP_OPEN && !take_place()) {
        put_failure(out, "rivet", "already_serving", "this program already has a server: stop it before the next one starts");
        add_result(out);
        return;
    }
    switch (op) {
    case OP_OPEN:
        status = open_server(&in, &error);
        if (status) rivet_blood_close();
        break;
    case OP_METRICS:
    case OP_ACTIVE_ACTORS:
        status = look_at(op, target, &json, out, &error);
        if (status != RK_STATUS_INVALID_STATE || error) break;
        put_failure(out, "rivet", "not_serving", "this server has stopped");
        add_result(out);
        return;
    case OP_REGISTER: status = register_actor(&in, &error); break;
    case OP_SERVE: status = serve(&in, &error); break;
    case OP_VARIABLE: {
        char *name = copy_text(text(&in));
        const char *value = getenv(name);
        put_text(out, value, value ? strlen(value) : 0);
        free(name);
        break;
    }

    case OP_SQL:
    case OP_TX_SQL: later = true; status = sql(op, target, &in, token, &error); break;
    case OP_TX_BEGIN: later = true; status = begin_transaction(&in, token, &error); break;
    case OP_SCRIPT: later = true; status = rk_sql_exec(rt, context, text(&in), token, &error); break;
    case OP_TX_SCRIPT: later = true; status = rk_sql_tx_exec(rt, target, text(&in), token, &error); break;
    case OP_TX_COMMIT: later = true; status = rk_sql_tx_commit(rt, target, token, &error); break;
    case OP_TX_ROLLBACK: later = true; status = rk_sql_tx_rollback(rt, target, token, &error); break;
    case OP_TX_RELEASE: status = rk_sql_tx_release(rt, target, &error); break;

    case OP_BROADCAST: { rk_str name = text(&in); status = rk_actor_ctx_broadcast(rt, context, name, data(&in), &error); break; }
    case OP_CONN_LIST: status = rk_actor_ctx_conns_json(rt, context, &json, &error); break;
    case OP_CONN_PARAMS:
    case OP_CONN_SEND:
    case OP_CONN_DISCONNECT: status = with_conn(op, &in, out, &error); break;

    case OP_SCHEDULE_AFTER:
    case OP_SCHEDULE_AT:
    case OP_CRON_EVERY:
    case OP_CRON_SET: later = true; status = schedule(op, &in, token, &error); break;
    case OP_SCHEDULE_CANCEL: later = true; status = rk_schedule_cancel(rt, context, text(&in), token, &error); break;
    case OP_SCHEDULE_LIST: later = true; status = rk_schedule_list(rt, context, token, &error); break;
    case OP_SCHEDULE_GET: later = true; status = rk_schedule_get(rt, context, text(&in), token, &error); break;
    case OP_CRON_GET: later = true; status = rk_cron_get(rt, context, text(&in), token, &error); break;
    case OP_CRON_HISTORY: later = true; status = cron_history(&in, token, &error); break;
    case OP_CRON_DELETE: later = true; status = rk_cron_delete(rt, context, text(&in), token, &error); break;
    case OP_CRON_LIST: later = true; status = rk_cron_list(rt, context, token, &error); break;

    case OP_SLEEP: status = rk_actor_ctx_sleep(rt, context, &error); break;
    case OP_DESTROY: status = rk_actor_ctx_destroy(rt, context, &error); break;
    case OP_CRASH: status = rk_actor_ctx_stop_with_error(rt, context, text(&in), &error); break;
    case OP_KEEP_AWAKE: status = rk_actor_ctx_keep_awake_begin(rt, context, &handle, &error); break;
    case OP_ALLOW_SLEEP: status = rk_region_end(rt, target, &error); break;
    case OP_BACKGROUND: status = start_background(&in, &error); break;
    case OP_CLIENT_CONFIG: status = rk_actor_ctx_client_config_json(rt, context, &json, &error); break;

    case OP_WS_SEND: { bool binary = num(&in); status = rk_ws_send(rt, target, data(&in), binary, &error); break; }
    case OP_WS_CLOSE: { uint16_t code = (uint16_t)num(&in); status = rk_ws_close(rt, target, true, code, true, text(&in), 0, &error); break; }
    case OP_WS_RECEIVE: status = receive_from(target, &error); break;
    case OP_WS_RELEASE: status = rk_ws_release(rt, target, &error); break;

    case OP_STREAM_OPEN: status = open_stream(&in, &handle, &error); break;
    case OP_STREAM_WRITE: later = true; status = rk_http_stream_write(rt, target, data(&in), token, &error); break;
    case OP_STREAM_END: later = true; status = rk_http_stream_end(rt, target, token, &error); break;
    case OP_STREAM_FAIL: later = true; status = rk_http_stream_error(rt, target, text(&in), token, &error); break;
    case OP_STREAM_RELEASE: status = rk_http_stream_release(rt, target, &error); break;
    default: status = RK_STATUS_INVALID_ARG; break;
    }
    if (status) put_error(out, status, error);
    else if (later) { free(out); return; }
    if (error) rk_error_free(error);
    if (!status && json) put_buffer(out, json);
    if (!status && handle) put_num(out, handle);
    add_result(out);
}

// Whether to print a line for each call.
bool rivet_blood_call_lines(void) { return call_lines; }

uint64_t rivet_blood_token(void) { return ++last_token; }

uint64_t rivet_blood_current_actor(void) { return current_actor; }

uint64_t rivet_blood_current_call(void) { return current_call; }

int32_t rivet_blood_wake_fd(void) { return wake_pipe[0]; }

// Announces a list, which `rivet_blood_take` then copies.
static void hold(Item *item, uint64_t *meta) {
    meta[0] = item->kind;
    meta[1] = item->failed;
    meta[2] = item->len;
    held = item;
}

// Blocks until the call `token` completes.
void rivet_blood_wait(uint64_t token, uint64_t *meta, size_t meta_len) {
    if (meta_len < 3) abort();
    pthread_mutex_lock(&lock);
    for (;;) {
        Item *prev = NULL;
        for (Item *item = results.head; item; prev = item, item = item->next) {
            if (item->id != token) continue;
            unlink_item(&results, prev, item);
            pthread_mutex_unlock(&lock);
            hold(item, meta);
            return;
        }
        pthread_cond_wait(&result_ready, &lock);
    }
}

// The next event that may run, or 0. It counts as running from here on. 1 means there are no more.
//
// With `news` it takes only what is about the server itself. 1 then means that the Engine has answered
// or that a signal stopped the program, and 2 that the server ends without an answer.
uint64_t rivet_blood_next(bool news) {
    char drained[256];
    while (read(wake_pipe[0], drained, sizeof drained) > 0) {}
    pthread_mutex_lock(&lock);
    Item *prev = NULL, *item = running_count < running_limit ? events.head : NULL;
    while (item && (!may_run(item) || (news && item->kind != RK_EV_REGISTRY && item->kind != EV_LOG))) {
        prev = item;
        item = item->next;
    }
    if (item) {
        unlink_item(&events, prev, item);
        waiting_calls -= is_call(item);
        waiting_background -= item->kind == EV_BACKGROUND;
        size_t free_slot = 0;
        while (running[free_slot].used) free_slot++;
        running[free_slot] = (struct Slot){.used = true, .traffic = is_traffic(item), .actor = item->actor, .lane = item->lane, .kind = item->kind};
        running_count++;
        traffic_count += is_traffic(item);
        item->id = free_slot;
    }
    uint64_t none = news ? (answered || (stopping && by_signal) ? 1 : stopping || pump_done ? 2 : 0) : pump_done && !events.head;
    pthread_mutex_unlock(&lock);
    return item ? (uint64_t)(uintptr_t)item : none;
}

// Makes this thread the one that handles `event`.
void rivet_blood_begin(uint64_t event, uint64_t *meta, size_t meta_len) {
    if (meta_len < 3) abort();
    Item *item = (Item *)(uintptr_t)event;
    current_actor = item->actor;
    current_call = ++last_call;
    invocation = item->invocation;
    context = invocation ? invocation : current_actor;
    cancel = item->cancel;
    region = item->region;
    answer = item->reply;
    slot = item->id;
    ending = item->kind == RK_EV_ACTOR_ENDED;
    pthread_mutex_lock(&lock);
    running[slot].call = current_call;
    pthread_mutex_unlock(&lock);
    hold(item, meta);
}

// Ends the event of this thread, and frees its place.
void rivet_blood_finish(void) {
    if (invocation) rk_actor_ctx_release(rt, invocation, NULL);
    if (cancel) rk_cancel_token_release(rt, cancel, NULL);
    if (region) rk_region_end(rt, region, NULL);
    if (ending) rk_actor_ctx_release(rt, current_actor, NULL);
    if (running[slot].kind == EV_LOG) rk_log_recv(rt, cq, LOG, NULL);
    pthread_mutex_lock(&lock);
    running_count--;
    traffic_count -= running[slot].traffic;
    running[slot].used = false;
    bool more = events.head;
    pthread_mutex_unlock(&lock);
    current_actor = current_call = context = invocation = cancel = region = answer = ending = 0;
    if (more) wake();
}

// Copies the list announced by the last `begin` or `wait`.
void rivet_blood_take(unsigned char *out, size_t cap) {
    Item *item = held;
    if (!item || cap < item->len) abort();
    if (item->len) memcpy(out, item->bytes, item->len);
    held = NULL;
    free_item(item);
}

// Answers the current event once. An answer that comes too late has nobody to go to. One that Rivet
// refuses, such as a header with a line break, becomes an error: the caller must not wait for nothing.
void rivet_blood_reply(uint32_t kind, const unsigned char *args, size_t len) {
    uint64_t reply = answer;
    if (!reply) return;
    answer = 0;
    In in = {args, args + len};
    rk_status sent = RK_STATUS_OK;
    if (kind == REPLY_UNIT) sent = rk_reply_unit(rt, reply, NULL);
    if (kind == REPLY_BYTES) sent = rk_reply_bytes(rt, reply, data(&in), NULL);
    if (kind == REPLY_ERROR) {
        rk_str group = text(&in), code = text(&in), message = text(&in);
        sent = rk_reply_error(rt, reply, group, code, message, text(&in), NULL);
    }
    if (kind == REPLY_HTTP) {
        uint16_t status = (uint16_t)num(&in);
        size_t count = 0;
        rk_header *headers = read_headers(&in, &count);
        sent = rk_reply_http(rt, reply, status, headers, count, data(&in), NULL);
        free(headers);
    }
    if (sent == RK_STATUS_OK || sent == RK_STATUS_STALE_REPLY || kind != REPLY_HTTP) return;
    static const char problem[] = "the actor's answer is not valid: check the status and headers";
    fprintf(stderr, "rivet: %s\n", problem);
    fail_reply(reply, "actor", "invalid_answer", problem);
}

uint64_t rivet_blood_server(void) { return server; }

// Asks server `which` to stop, as a signal does. It has if it is not the current one.
void rivet_blood_stop(uint64_t which) {
    pthread_mutex_lock(&use);
    if (serving && which == server) stop_requested = 1;
    pthread_mutex_unlock(&use);
}

// Whether this thread is the one to hand out the events of server `which`.
bool rivet_blood_drive(uint64_t which) {
    pthread_mutex_lock(&use);
    bool mine = serving && which == server && !driven;
    if (mine) driven = true;
    pthread_mutex_unlock(&use);
    return mine;
}

// Stops the server as one that has failed. Returns whether that is news.
bool rivet_blood_give_up(void) {
    bool news = !gave_up;
    gave_up = true;
    stop_requested = 1;
    return news;
}

// Ends the server after its last event, or after a start that failed. With `RIVET_CHECK_HANDLES` set it
// also prints how many handles were left behind, and any at all is a failure. Returns 1 for a failure.
//
// The queue and the runtime stay for the next server.
int32_t rivet_blood_close(void) {
    if (pumping) pthread_join(pump_thread, NULL);
    if (stopping) stop_line("the workers have ended");
    pthread_mutex_lock(&use);
    if (registry) rk_registry_release(rt, registry, NULL);
    registry = 0;
    pthread_mutex_unlock(&use);
    size_t live = rt ? rk_runtime_live_handles(rt) : 0, left = live > handles_before ? live - handles_before : 0;
    bool check = getenv("RIVET_CHECK_HANDLES");
    if (check) fprintf(stderr, "rivet: %zu handles left\n", left);
    if (check && unended) fprintf(stderr, "rivet: %zu actors were ended here, because Rivet sent no end for them\n", unended);
    if (stopping) stop_line("closed");
    if (by_signal) {
        signal(SIGINT, SIG_DFL);
        signal(SIGTERM, SIG_DFL);
    }
    pthread_mutex_lock(&use);
    bool failed = !pumping || gave_up || serve_failed || (check && left);
    serving = false;
    pthread_mutex_unlock(&use);
    return failed;
}
