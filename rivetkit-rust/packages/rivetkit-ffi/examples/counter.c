/*
 * A counter actor served from C through the RivetKit C ABI.
 *
 * Build the library and this example from the repository root:
 *
 *   cargo build -p rivetkit-ffi
 *   cc -std=c11 -Wall -Wextra -Werror \
 *      -I rivetkit-rust/packages/rivetkit-ffi/include \
 *      rivetkit-rust/packages/rivetkit-ffi/examples/counter.c \
 *      -L target/debug -lrivetkit_ffi -lpthread -ldl -lm -o target/debug/counter
 *   LD_LIBRARY_PATH=target/debug target/debug/counter
 *
 * The program connects to the local engine named by `RIVET_ENDPOINT` (or
 * the default local engine), serves an actor named `counter` with the
 * actions `increment` and `getCount`, and stops on Ctrl-C.
 *
 * Every language binding has the same shape as the loop below: wait on the
 * completion queue, answer each event's reply slot, submit async work with a
 * `user_data` tag, match the `RK_EV_OP_COMPLETE` that carries the tag back,
 * and release every handle the event handed over.
 */

#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "rivetkit.h"

#define MAX_PENDING 64
#define BATCH 32

static const char SCHEMA[] =
	"CREATE TABLE IF NOT EXISTS counter (id INTEGER PRIMARY KEY, count INTEGER NOT NULL);"
	"INSERT OR IGNORE INTO counter (id, count) VALUES (0, 0);";
static const char INCREMENT[] =
	"UPDATE counter SET count = count + 1 WHERE id = 0 RETURNING count";
static const char GET_COUNT[] = "SELECT count FROM counter WHERE id = 0";

/* Work submitted to the runtime whose completion still has to be turned into a reply. */
typedef struct pending {
	uint64_t id;
	uint64_t reply;
	uint64_t invocation;
	uint64_t cancel;
	uint64_t conn;
	bool unit;
} pending;

typedef struct host {
	rk_runtime *rt;
	uint64_t cq;
	pending pendings[MAX_PENDING];
	size_t pending_count;
	uint64_t next_op;
	bool ready;
	bool shutdown_requested;
	bool shutdown_done;
	bool serve_ended;
} host;

static volatile sig_atomic_t stop_requested = 0;

static void on_sigint(int signo) {
	(void)signo;
	stop_requested = 1;
}

static rk_str str(const char *text) {
	rk_str view = {text, strlen(text)};
	return view;
}

static void check(enum rk_status status, rk_error *error, const char *what) {
	if (status == RK_STATUS_OK) {
		return;
	}
	if (error != NULL) {
		rk_str group = rk_error_group(error);
		rk_str code = rk_error_code(error);
		rk_str message = rk_error_message(error);
		fprintf(stderr, "%s failed (status %d): %.*s.%.*s: %.*s\n", what, (int)status,
			(int)group.len, group.ptr, (int)code.len, code.ptr, (int)message.len,
			message.ptr);
		rk_error_free(error);
	} else {
		fprintf(stderr, "%s failed (status %d)\n", what, (int)status);
	}
	exit(1);
}

/* Encodes one CBOR integer, which is what an action returning a number sends back. */
static size_t cbor_int(int64_t value, uint8_t out[9]) {
	uint8_t major = 0;
	uint64_t magnitude = (uint64_t)value;
	if (value < 0) {
		major = 1u << 5;
		magnitude = (uint64_t)(-1 - value);
	}
	if (magnitude < 24) {
		out[0] = (uint8_t)(major | magnitude);
		return 1;
	}
	if (magnitude <= 0xffu) {
		out[0] = major | 24;
		out[1] = (uint8_t)magnitude;
		return 2;
	}
	if (magnitude <= 0xffffu) {
		out[0] = major | 25;
		out[1] = (uint8_t)(magnitude >> 8);
		out[2] = (uint8_t)magnitude;
		return 3;
	}
	if (magnitude <= 0xffffffffu) {
		out[0] = major | 26;
		for (int i = 0; i < 4; i++) {
			out[1 + i] = (uint8_t)(magnitude >> (24 - 8 * i));
		}
		return 5;
	}
	out[0] = major | 27;
	for (int i = 0; i < 8; i++) {
		out[1 + i] = (uint8_t)(magnitude >> (56 - 8 * i));
	}
	return 9;
}

static void release_handles(host *h, const pending *p) {
	rk_error *error = NULL;
	if (p->invocation != 0) {
		check(rk_actor_ctx_release(h->rt, p->invocation, &error), error, "rk_actor_ctx_release");
	}
	if (p->cancel != 0) {
		check(rk_cancel_token_release(h->rt, p->cancel, &error), error,
			"rk_cancel_token_release");
	}
	if (p->conn != 0) {
		check(rk_conn_release(h->rt, p->conn, &error), error, "rk_conn_release");
	}
}

static void reply_error(host *h, uint64_t reply, const char *code, const char *message) {
	rk_error *error = NULL;
	check(rk_reply_error(h->rt, reply, str("actor"), str(code), str(message), str(""), &error),
		error, "rk_reply_error");
}

static bool add_pending(host *h, pending p) {
	if (h->pending_count == MAX_PENDING) {
		return false;
	}
	h->pendings[h->pending_count++] = p;
	return true;
}

static bool take_pending(host *h, uint64_t id, pending *out) {
	for (size_t i = 0; i < h->pending_count; i++) {
		if (h->pendings[i].id == id) {
			*out = h->pendings[i];
			h->pendings[i] = h->pendings[--h->pending_count];
			return true;
		}
	}
	return false;
}

static void on_create(host *h, const rk_completion *c) {
	rk_error *error = NULL;
	pending p = {h->next_op++, c->reply, 0, 0, 0, true};
	if (!add_pending(h, p)) {
		reply_error(h, c->reply, "overloaded", "too many operations in flight");
		return;
	}
	check(rk_sql_exec(h->rt, c->actor, str(SCHEMA), p.id, &error), error, "rk_sql_exec");
}

static void on_action(host *h, const rk_completion *c) {
	rk_error *error = NULL;
	const rk_ev_action *event = c->payload;
	uint64_t ctx = c->invocation != 0 ? c->invocation : c->actor;
	pending p = {h->next_op++, c->reply, c->invocation, c->cancel, event->conn, false};
	const char *sql = NULL;
	if (event->name.len == strlen("increment") &&
		memcmp(event->name.ptr, "increment", event->name.len) == 0) {
		sql = INCREMENT;
	} else if (event->name.len == strlen("getCount") &&
		memcmp(event->name.ptr, "getCount", event->name.len) == 0) {
		sql = GET_COUNT;
	}
	if (sql == NULL) {
		reply_error(h, c->reply, "action_not_found", "unknown action");
		release_handles(h, &p);
		return;
	}
	if (!add_pending(h, p)) {
		reply_error(h, c->reply, "overloaded", "too many operations in flight");
		release_handles(h, &p);
		return;
	}
	check(rk_sql_execute(h->rt, ctx, str(sql), NULL, 0, p.id, &error), error, "rk_sql_execute");
}

static void on_op_complete(host *h, const rk_completion *c) {
	rk_error *error = NULL;
	pending p;
	if (!take_pending(h, c->user_data, &p)) {
		fprintf(stderr, "completion for unknown op %llu\n", (unsigned long long)c->user_data);
		exit(1);
	}
	if (c->status != RK_STATUS_OK) {
		rk_str message = rk_error_message(c->error);
		char text[256];
		snprintf(text, sizeof text, "%.*s", (int)message.len, message.ptr);
		reply_error(h, p.reply, "internal", text);
	} else if (p.unit) {
		check(rk_reply_unit(h->rt, p.reply, &error), error, "rk_reply_unit");
	} else {
		const rk_op_result *result = c->payload;
		if (result->kind != RK_OP_SQL_RESULT || result->sql->row_count != 1 ||
			result->sql->column_count != 1 ||
			result->sql->cells[0].kind != RK_SQL_INTEGER) {
			reply_error(h, p.reply, "internal", "unexpected sql result shape");
		} else {
			uint8_t encoded[9];
			size_t len = cbor_int(result->sql->cells[0].integer, encoded);
			rk_bytes output = {encoded, len};
			check(rk_reply_bytes(h->rt, p.reply, output, &error), error, "rk_reply_bytes");
			printf("count is now %lld\n", (long long)result->sql->cells[0].integer);
		}
	}
	release_handles(h, &p);
}

static void handle(host *h, const rk_completion *c) {
	rk_error *error = NULL;
	switch (c->kind) {
	case RK_EV_ON_CREATE:
		on_create(h, c);
		break;
	case RK_EV_ACTION:
		on_action(h, c);
		break;
	case RK_EV_OP_COMPLETE:
		on_op_complete(h, c);
		break;
	case RK_EV_ACTOR_STARTING: {
		const rk_ev_actor_starting *event = c->payload;
		printf("actor %.*s starting (new: %s)\n", (int)event->actor_id.len,
			event->actor_id.ptr, event->is_new ? "yes" : "no");
		check(rk_reply_unit(h->rt, c->reply, &error), error, "rk_reply_unit");
		break;
	}
	case RK_EV_ACTOR_ENDED:
		printf("actor ended\n");
		check(rk_actor_ctx_release(h->rt, c->actor, &error), error, "rk_actor_ctx_release");
		break;
	case RK_EV_REGISTRY: {
		const rk_ev_registry *event = c->payload;
		if (c->status != RK_STATUS_OK) {
			rk_str message = rk_error_message(c->error);
			fprintf(stderr, "registry event %d failed: %.*s\n", (int)event->event,
				(int)message.len, message.ptr);
			exit(1);
		}
		switch (event->event) {
		case RK_REGISTRY_READY:
			printf("registry ready; Ctrl-C to stop\n");
			h->ready = true;
			break;
		case RK_REGISTRY_SHUTDOWN_DONE:
			h->shutdown_done = true;
			break;
		case RK_REGISTRY_SERVE_ENDED:
			h->serve_ended = true;
			break;
		case RK_REGISTRY_LISTENER_ENDED:
		case RK_REGISTRY_HEALTH:
		case RK_REGISTRY_SHUTDOWN_BUDGET:
			break;
		}
		break;
	}
	case RK_EV_ACTOR_ABORTED:
	case RK_EV_CANCELLED:
		break;
	default:
		/* Every other lifecycle event this example does not implement still
		 * owns a reply slot; answering unit keeps core's defaults. */
		if (c->reply != 0) {
			check(rk_reply_unit(h->rt, c->reply, &error), error, "rk_reply_unit");
		}
		break;
	}
}

int main(void) {
	signal(SIGINT, on_sigint);
	rk_error *error = NULL;
	check(rk_tracing_init(str(""), RK_TRACING_FORMAT_TEXT), NULL, "rk_tracing_init");

	host h;
	memset(&h, 0, sizeof h);
	h.next_op = 1;
	check(rk_runtime_new(0, 0, &h.rt, &error), error, "rk_runtime_new");
	check(rk_cq_new(h.rt, 1024, &h.cq, &error), error, "rk_cq_new");

	rk_str actions[] = {str("increment"), str("getCount")};
	rk_actor_config config = {
		.has_database = true,
		.state_save_interval_ms = -1,
		.create_state_timeout_ms = -1,
		.on_create_timeout_ms = -1,
		.create_vars_timeout_ms = -1,
		.create_conn_state_timeout_ms = -1,
		.on_before_connect_timeout_ms = -1,
		.on_connect_timeout_ms = -1,
		.on_migrate_timeout_ms = -1,
		.on_wake_timeout_ms = -1,
		.on_before_actor_start_timeout_ms = -1,
		.action_timeout_ms = -1,
		.on_request_timeout_ms = -1,
		.sleep_timeout_ms = -1,
		.sleep_grace_period_ms = -1,
		.connection_liveness_timeout_ms = -1,
		.connection_liveness_interval_ms = -1,
		.max_queue_size = -1,
		.max_schedules = -1,
		.max_queue_message_size = -1,
		.max_incoming_message_size = -1,
		.max_outgoing_message_size = -1,
		.actions = actions,
		.action_count = 2,
		.tracing_sampler = -1.0,
	};
	uint64_t factory = 0;
	check(rk_actor_factory_new(h.rt, h.cq, &config, RK_CALLBACK_ON_CREATE | RK_CALLBACK_ACTION,
			  &factory, &error),
		error, "rk_actor_factory_new");
	uint64_t registry = 0;
	check(rk_registry_new(h.rt, h.cq, &registry, &error), error, "rk_registry_new");
	check(rk_registry_register(h.rt, registry, str("counter"), factory, &error), error,
		"rk_registry_register");
	/* A null serve config resolves the endpoint, namespace and pool from the environment. */
	check(rk_registry_serve(h.rt, registry, NULL, 1, &error), error, "rk_registry_serve");
	check(rk_registry_wait_ready(h.rt, registry, 2, &error), error, "rk_registry_wait_ready");

	rk_completion batch[BATCH];
	while (!(h.shutdown_done && h.serve_ended)) {
		if (stop_requested && !h.shutdown_requested) {
			h.shutdown_requested = true;
			printf("shutting down\n");
			check(rk_registry_shutdown(h.rt, registry, 3, &error), error, "rk_registry_shutdown");
		}
		size_t count = 0;
		uint64_t batch_id = 0;
		enum rk_status status =
			rk_cq_wait(h.rt, h.cq, batch, BATCH, 250, &count, &batch_id, &error);
		if (status == RK_STATUS_CLOSED) {
			break;
		}
		check(status, error, "rk_cq_wait");
		if (count == 0) {
			continue;
		}
		for (size_t i = 0; i < count; i++) {
			handle(&h, &batch[i]);
		}
		check(rk_cq_release(h.rt, h.cq, batch_id, &error), error, "rk_cq_release");
	}

	check(rk_registry_release(h.rt, registry, &error), error, "rk_registry_release");
	check(rk_actor_factory_release(h.rt, factory, &error), error, "rk_actor_factory_release");
	check(rk_cq_close(h.rt, h.cq, &error), error, "rk_cq_close");
	check(rk_cq_free(h.rt, h.cq, &error), error, "rk_cq_free");
	size_t live = rk_runtime_live_handles(h.rt);
	if (live != 0) {
		fprintf(stderr, "%zu handles leaked\n", live);
		return 1;
	}
	check(rk_runtime_free(h.rt), NULL, "rk_runtime_free");
	return 0;
}
