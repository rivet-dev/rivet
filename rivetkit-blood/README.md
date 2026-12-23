# Rivet Actors for Blood

A distributed actor framework for [Blood](https://github.com/anomalyco/blood).

Blood is great for running a single server. To spread it across machines you need durability, realtime and orchestration, and that is what Rivet provides. Each Rivet Actor is a tiny computer that runs your Blood code: it has its own address, its own SQLite database, live events and durable schedules, and it sleeps when idle and wakes on the next call.

> **This is an experiment.** Blood is pre-alpha, and so is this SDK. Try it and tell us what you think, but do not run it in production.

## How it works

A Rivet Actor in Blood is a service, a layer and one derive. This is the counter example.

**The service is the contract.** It says what callers can do and how it can fail. `@derive(rivet.Actor)` turns it into an actor: it writes the routing, the JSON encoding, a typed client and typed scheduling. From [`actors/api.blood`](examples/counter/actors/api.blood):

```rust
@derive(rivet.Actor)
pub shareable service Counter {
    // Callable functions from clients: https://rivet.dev/docs/actors/actions
    fn increment(input: Increment) -> Count fails { NegativeAmount, rivet.Error };
}
```

**The layer is the implementation.** It names what it needs, here a database and events, and Rivet provides them. From [`actors/live.blood`](examples/counter/actors/live.blood):

```rust
pub layer CounterLive: Counter needs { rivet.Sql, rivet.Events } {
    fn increment(input: Increment) -> Count fails { NegativeAmount, rivet.Error } {
        if input.amount < 0 { fail NegativeAmount { amount: input.amount } }

        // Query the actor's own database. Each ${...} is a bound value, never pasted into the SQL.
        let count: Count = rivet.sql"""
            INSERT INTO counter VALUES (1, ${input.amount})
            ON CONFLICT (id) DO UPDATE SET value = value + ${input.amount}
            RETURNING value AS count
            """.one()?

        // Send a realtime event to all connected clients: https://rivet.dev/docs/actors/events
        rivet.Events.broadcast(count)?
        count
    }
}
```

**A program serves it.** `provide` connects the pieces, and `rivet.serve()` runs them. From [`actors/main.blood`](examples/counter/actors/main.blood):

```rust
provide { rivet.Live, CounterLive, Counter.Host(config()) } { rivet.serve() }
```

**A client calls it by key.** Each key is its own actor with its own database, created on first use. From [`client/main.blood`](examples/counter/client/main.blood):

```rust
let result = counter.Counter.at(key).increment(counter.Increment { amount })?
```

An action can take several inputs: `fn move_to(x: i64, y: i64) -> Position` is called with `Player.at(key).move_to(3, 4)?`.

**A client can also stay connected** and receive typed events as they happen. From the same file:

```rust
let live = counter.Counter.at(key).connect()?
let changes = live.actor.events<counter.Count>()?

let _ = live.increment(counter.Increment { amount: 1 })?
if changes.next() is .Some(change) { counter.print("   countChanged: ${change.count}") }
```

While a task waits on the connection, a lost one is opened again by itself. When no task waits, `run()` [keeps it alive](#keep-a-connection-alive). Events sent while it was down are missed.

## Examples

Each one has a server for one terminal and a client for another. Stop one example before you start the next. Do the setup in [Try it](#try-it) first, and put `RIVETKIT_ENGINE_AUTO_DOWNLOAD=1` before the first server command, so that it can download the Rivet Engine.

| Example | What it shows | Server | Client |
| --- | --- | --- | --- |
| [Counter](examples/counter) | The smallest Rivet Actor: SQLite, an error the caller can read, a live event, sleep and wake | `blood run counter.main` | `blood run counter.client` |
| [Chat room](examples/chat-room) | Live messages, presence, a refused name, a schedule, and one actor calling another | `blood run chat_room.main` | `blood run chat_room.client -- Ada` |
| [Multiplayer agent](examples/multiplayer-agent) | An AI agent that several people share, with tools that call other actors. Needs `ANTHROPIC_API_KEY` | `blood run multiplayer_agent.main` | `blood run multiplayer_agent.client -- Ada` |
| [Order state machine](examples/order-machine) | An order that cancels itself if nobody pays, saved in one transaction per step | `blood run order.main` | `blood run order.client` |
| [Reminders](examples/reminders) | A durable schedule that wakes a sleeping actor, and can be cancelled | `blood run reminders.main` | `blood run reminders.client -- 15 stand up` |

## Try it

You need [Rust](https://rustup.rs), Clang 18 or newer, and Blood, on Linux x86-64. Linux is what we have run. macOS on Apple Silicon may work, but we have not run it. After you install Rust, open a new terminal or run `. "$HOME/.cargo/env"`, so that `cargo` is found.

On Debian or Ubuntu, the system packages are:

```sh
sudo apt-get install git curl ca-certificates build-essential pkg-config clang
clang --version   # must say 18 or newer
```

If your distribution's `clang` is older, as on Debian 12, install a versioned one, for example with `sudo apt-get install clang-19`. Blood finds it by itself, and `clang --version` keeps showing the old one, which is fine.

Then install Blood:

```sh
curl -fsSLO https://github.com/anomalyco/blood/raw/HEAD/tools/install/install.sh && sh install.sh
export PATH="$HOME/.blood/bin:$PATH"
```

The `export` line lasts for one terminal. Repeat it in each new terminal, or add it to your shell profile.

This project pins Blood 0.0.19. If you have another version, Blood downloads the right one by itself.

### 1. Get the code and build the native library

The SDK runs on Rivet's Rust core through a C library. Building it takes about seven minutes on six cores, and you do it once. The build prints warnings about `sqlite-embedded`. They are harmless.

```sh
git clone --depth 1 --branch blood-sdk https://github.com/rivet-dev/rivet.git
cd rivet
cargo build --release -p rivetkit-ffi
mkdir -p rivetkit-blood/rivet/lib && cp target/release/librivetkit_ffi.a rivetkit-blood/rivet/lib/
cd rivetkit-blood
```

If `rivet/lib/` still has a `librivetkit_ffi.so` from an earlier build, delete it. Blood would use that file instead, and the program would fail to start.

Run everything below from `rivetkit-blood/`, because that is the Blood workspace. The library becomes part of each program, so each build takes a few seconds longer than a plain Blood build. A program built with `blood build counter.main -o /tmp/counter` starts from any folder.

### 2. Run the counter

```sh
RIVETKIT_ENGINE_AUTO_DOWNLOAD=1 blood run counter.main
```

The first run downloads the Rivet Engine, which stores the actors' data and routes calls to them. It runs on your machine at `http://127.0.0.1:6420` and stops when you press Ctrl+C. The counter is ready when you see `rivet: serving counter`.

In a second terminal, also in `rivetkit-blood/`:

```sh
blood run counter.client
```

```text
== 1. Add 1 three times on actor key demo-1798027225460
   count: 1
   count: 2
   count: 3
== 2. A second key is a separate actor with its own count
   count: 1
== 3. A typed error: a negative amount is refused
   user.negative_amount: the amount must not be negative, got -5
== 4. Connect, and hear about a change as it happens
   countChanged: 4
== 5. Wait 5 seconds: the actor sleeps, then the next call wakes it
   count: 5
```

Watch the first terminal during step 5. The actor goes to sleep, wakes on the next call, and still has its count.

An actor is also plain HTTP, so anything can call it:

```sh
curl -X POST 'http://127.0.0.1:6420/gateway/counter/action/increment?rvt-namespace=default&rvt-method=getOrCreate&rvt-key=my-counter&rvt-pool=default' \
  -H 'x-rivet-token: default' -H 'Content-Type: application/json' \
  -d '{"args":[{"amount":1}]}'
```

```json
{"output":{"count":1}}
```

### 3. Run the chat room with two people

Stop the counter with Ctrl+C, then start the chat room:

```sh
RIVETKIT_ENGINE_AUTO_DOWNLOAD=1 blood run chat_room.main
```

Start one client in a second terminal and another in a third, then type in either one:

```sh
blood run chat_room.client -- Ada
```

```sh
blood run chat_room.client -- Bob
```

Each message appears in the other terminal as soon as it is sent.

### Settings

The server and the client both read these variables:

| Variable | Default |
| --- | --- |
| `RIVET_ENDPOINT` | A local Engine on `http://127.0.0.1:6420` |
| `RIVET_NAMESPACE` | `default` |
| `RIVET_TOKEN` | `default` for a local Engine, otherwise none |
| `RIVET_POOL` | `default` |

Set `RIVET_ENDPOINT` to use an Engine you run yourself. It can carry the namespace and token, as in `https://namespace:token@host`. Give each of them only once, there or in its own variable. Write a `/` in the namespace or token of an endpoint as `%2F`. An endpoint that cannot be read is refused at the start with `rivet.invalid_config`, without showing it. To run several programs at once, give each one its own pool name, with lowercase letters, digits and hyphens only.

Only the server reads these:

| Variable | Field of `ServeOptions` | What it sets |
| --- | --- | --- |
| `RIVET_LOG_LEVEL` | `log_level` | Which messages of the Rivet library are printed: `error`, `warn`, `info`, `debug` or `off`. `warn` if unset |
| `RIVET_LOG_CALLS` | `log_calls` | `0` turns off the line for each call. Failures are always printed |
| `RIVET_BLOOD_MAX_RUNNING` | `max_running` | Lowers how many calls and other events run at once. One place in eight is kept free for starting and stopping actors |
| `RIVET_BLOOD_MAX_WAITING` | `max_waiting` | How many calls may wait for a place. 4,096 if unset |
| `RIVET_BLOOD_MAX_WAIT_MS` | `max_wait_ms` | How long a call may wait, in milliseconds. 15,000 if unset |
| `RIVET_BLOOD_LOG_STOP` | None | `1` prints the stages of stopping |

A server can also set all of these except `RIVET_BLOOD_LOG_STOP` in code, with `rivet.serve_with` in place of `rivet.serve()`. From [`e2e/small/main.blood`](e2e/small/main.blood):

```rust
rivet.serve_with(rivet.ServeOptions {
    engine_download: .Some(true)
    max_running: 8, max_waiting: 20, max_wait_ms: 1_500
    log_level: "error", log_calls: .Some(false)
})
```

The other fields are listed in [`ServeOptions`](rivet/native/serve.blood). A field you leave out comes from its variable. Settings in code never change the program's environment variables. Settings that contradict each other, such as a token both in the endpoint and in `RIVET_TOKEN`, fail with `rivet.invalid_config`.

If the server prints `rivet: no answer from the Engine yet, still trying`, check the endpoint, namespace and token.

A server runs up to 896 calls at once, or fewer if Blood allows fewer threads, and the rest wait. We measured 664 on a machine with 48 CPUs. A call is refused with `actor.overloaded` when too many calls are already waiting, or when it has waited too long.

### Start and stop a server from code

To start and stop a server from code, use `rivet.while_serving(options) { server => try use_actors(server) }?`, or `rivet.start(options)` with a task in `server.wait()`. Both are in [`e2e/small-restart/main.blood`](e2e/small-restart/main.blood):

```rust
let log = rivet.while_serving(options()) { server => try remembered(key, "round $round") }?
```

```rust
scope {
    let server = rivet.start(options())?
    let serving = fork { server.wait() }
    let told = try with_first(server, key)
    let stopped = server.stop()
    let ended = std.tasks.Task.join_ok<u8>(move serving)
    told?
    // ...
}
```

- Calls are answered only while a task is in `server.wait()`, or inside `while_serving`.
- `start` returns once the Engine has accepted the program. `ready_within_ms` in `ServeOptions` limits that wait, and then `start` fails with `rivet.not_ready`. Without it, `start` waits until the Engine answers, or until Rivet's own start limit of 30 seconds ends the server. The limit does not cut short the download or the start of a local Engine, which can take up to two minutes. `start` also fails with `rivet.not_ready` if the server ends before the Engine has answered, and with `rivet.no_poller` if the program cannot wait for events.
- `server.stop()` lets the actors go to sleep and waits until the server has ended. `server.request_stop()` does not wait, so an action of the same server must use that one.
- `server.metrics()?` returns the library's metrics as Prometheus text. `server.active_actors()?` returns how many actors are awake.
- A process runs one server at a time. A second one fails with `rivet.already_serving`. A program without actors fails with `rivet.no_actors`.
- Ctrl+C is left to your program. Only `rivet.serve()` and `rivet.serve_with` handle it.

### Options of an actor type

`rivet.Config` holds the settings of one actor type, next to its migrations. For the options below, 0 or `""` means Rivet's default. The defaults are in [`Config`](rivet/rivet.blood).

| Options | What they set |
| --- | --- |
| `no_sleep` | Keeps the actor awake until it is destroyed |
| `sleep_grace_ms` | How long hooks and running calls get to end when the actor stops |
| `create_timeout_ms`, `wake_timeout_ms`, `before_connect_timeout_ms`, `connect_timeout_ms`, `request_timeout_ms` | Time limits for the hooks and for raw HTTP requests |
| `liveness_interval_ms`, `liveness_timeout_ms` | How often Rivet checks that a client is still there, and how long the client may take to answer |
| `max_incoming_bytes`, `max_outgoing_bytes` | The largest message from and to a client |
| `socket_inbox` | How many messages of one raw WebSocket wait for the actor |
| `max_schedules` | How many calls can be planned at once |
| `icon` | An emoji or icon name for the inspector |

The end-to-end client checks `no_sleep`, `sleep_grace_ms`, the create, before connect and request timeouts, the message sizes and `max_schedules`. The other options are passed on to Rivet, but we have not checked their effect.

A setting in `rivet.Config` can be at most 4,294,967,295. The server does not start with a larger one.

If a handler runs longer than `sleep_grace_ms` after its actor was told to stop, the caller gets `actor.shutdown_timeout`, and the actor can start again while the old handler is still running.

## Calls run at the same time

One Rivet Actor can run several actions and raw HTTP requests at once, so another call can run between any two of your SQL statements. A single statement is safe by itself, like the one in the counter. When you read, decide and then write, use a transaction, and no other call's SQL runs in between. From the order's [`actors/live.blood`](examples/order-machine/actors/live.blood):

```rust
let step = rivet.transaction() {
    let step = transition(load()?, event, now)?
    save(step, event, now)?
    step
}?
```

Keep only SQL inside a transaction. If whole actions must not overlap, for example because they wait for a model, let them take turns with a setting. From the multiplayer agent's [`actors/live.blood`](examples/multiplayer-agent/actors/live.blood):

```rust
rivet.Config {
    // Two people can write at once. The model answers one message before it reads the next.
    one_at_a_time: true
    // ...
}
```

The setting covers actions, but not raw HTTP requests or background work. With it, an action that calls its own actor waits for itself until the timeout. The hooks of one connection, and the messages of one raw WebSocket, always run in order.

## Errors

A failure that an action declares reaches the caller as a `rivet.Error` with a `group`, a `code`, a `message` and `metadata`, which is JSON text. The caller does not get the failure's type. From the [probe actor](e2e/actors/probe.blood):

```rust
@derive(rivet.Failure)
@rivet.Failure(message: "only {left} of {item} left")
pub struct SoldOut { pub item: str, pub left: u64, pub refill: bool }
```

The caller reads the code `sold_out` in the group `user`, and metadata such as `{"item":"tea","left":2,"refill":true}`. The text, number and bool fields of a failure reach the caller as the error's `metadata`, so do not put secrets in them.

An error without a type of its own can carry metadata too:

```rust
fail rivet.Error.user("out_of_stock", "nothing left").with_metadata("{\"item\":\"coffee\",\"left\":0}")
```

Use `rivet.Error.user` for what the caller should read. Rivet hides the message and metadata of internal errors.

## Client connections

### Keep a connection alive

A connection is only looked after while a task waits on it, for example in `next()` or in a call. If your program does other things for a while, run `run()` in a task of its own. It keeps the connection alive and opens it again when it is lost:

```rust
scope {
    let running = fork { live.actor.run() }
    // Do other work here. Events are kept until you read them.
    live.actor.disconnect()
    let _ = running.join_ok()
}
```

A stream keeps up to 1,024 unread events and counts the ones it had to drop.

### Time limits

Calls and requests over HTTP fail with `client.timed_out` after five minutes; `with_time_limit(ms)` sets another limit, and `with_time_limit(0)` removes it. Calls over a connection have no limit unless you set one. The actor may still finish a call that timed out for its caller.

The limit covers the whole call, including the time to find the gateway and to connect. For `fetch_stream` it ends once the status and headers are there: `ResponseStream.next()` has no time limit, because an actor may stream for hours and be quiet in between. To give up, call `close` from another task.

`connect()` waits for up to 30 seconds in total. It tries again while the endpoint is down or overloaded, and fails at once if the endpoint gives a permanent answer such as a 404.

### Settings of the client

`rivet.Gateway.from_env()` reads the variables in [Settings](#settings). Three more fields are set in code:

- `Gateway.headers` are sent with every request and handshake, also those to the Engine. `with_header` wins over a header of the same name.
- Each argument of `call`, `send` and `send_args` must be exactly one JSON value. Anything else fails with `client.invalid_input` before it is sent.
- `max_input_bytes` is 4,096. A larger create input fails with `client.input_too_large` when a call, request or connection would have to put it into a URL. `create_new()` and `actor.resolve()` have no such limit, so create the actor with one of them first.
- `metadata_lookup` is `true`. The client asks the Engine's `/metadata` once before its first call. If that fails, the call fails, and the next one asks again. `rivet.Gateway { metadata_lookup: false, ..gateway }` turns the lookup off.

## What is supported

"Deprecated" means that Rivet itself is moving away from the feature, so this SDK does not offer it.

| Feature | Supported | Where to see it |
| --- | --- | --- |
| **Actors** |  |  |
| Actions with typed inputs and outputs, and declared failures | Yes | [Counter](examples/counter/actors/api.blood). A caller gets the group, code, message and metadata of a failure, not its type |
| Several inputs per action | Yes | [Probe actor](e2e/actors/probe.blood) and [more actor checks](e2e/client/actor_more.blood). It works over HTTP, over a connection, from one actor to another, in schedules and in the background. An optional last argument can be left out. A hook takes at most one input |
| Bytes in inputs and outputs, as `Vec<u8>` | Yes | [More actor checks](e2e/client/actor_more.blood). `Vec<u8>` reads bytes from Go and TypeScript clients. A TypeScript client gets bytes back as a list of numbers. We checked TypeScript's form by sending it by hand, not with a TypeScript client |
| Details in an error, as `metadata` | Yes | [Probe actor](e2e/actors/probe.blood). The text, number and bool fields of a failure reach the caller as the error's `metadata`, so do not put secrets in them |
| Refusing wrong arguments, or more than the action takes, with `user.invalid_input` | Yes | [More actor checks](e2e/client/actor_more.blood). The message says what was wrong, such as `moveTo: takes 2 arguments, but got 3` |
| Sleep when idle, wake on the next call | Yes | [Counter](examples/counter/actors/live.blood) |
| Hooks: create with input, wake, sleep, destroy | Yes | [Probe actor](e2e/actors/probe.blood) and [the check of the destroy hook](e2e/client/actor_more.blood) |
| Actor control: read its name and key, sleep now, destroy, keep awake | Yes | [Probe actor](e2e/actors/probe.blood) |
| Whether the actor is new, with `rivet.Context.is_new()`, and stopping it as if it had crashed, with `stop_with_error(message)` | Yes | [Probe actor](e2e/actors/probe.blood). The next call starts it again |
| How to reach the Engine, with `rivet.Context.engine()` | Yes | [Probe actor](e2e/actors/probe.blood). The result contains the token, so keep it secret |
| Calls from one actor to another | Yes | [Chat room](examples/chat-room/actors/live.blood) |
| Actions that only the actor's own schedule may run, with `@rivet.internal()` | Yes | [Reminders](examples/reminders/actors/api.blood) |
| Several calls at once inside one actor | Yes | [End-to-end client](e2e/client/main.blood) and [the rule to know](#calls-run-at-the-same-time) |
| Actions one at a time, with `one_at_a_time: true` | Yes | [Multiplayer agent](examples/multiplayer-agent/actors/live.blood) |
| Cancelling a running call, with `rivet.Context.cancelled()` | Yes | [Probe actor](e2e/actors/probe.blood) and [end-to-end client](e2e/client/main.blood). It also turns true about 100 ms after the reader of a streaming response leaves |
| Background work that outlives the reply, with `MyActor.background().action(input)` | Yes | [Probe actor](e2e/actors/probe.blood). It keeps the actor awake. It is not saved, so it does not resume if the program stops |
| Settings in code, with `rivet.serve_with(rivet.ServeOptions { ... })` | Yes | [`ServeOptions`](rivet/native/serve.blood) and [a server with small limits](e2e/small/main.blood) |
| Starting and stopping a server from code, with `rivet.while_serving(options) { ... }` or `rivet.start(options)` | Yes | [How to use it](#start-and-stop-a-server-from-code) and [a program that restarts its server](e2e/small-restart/main.blood) |
| Metrics as Prometheus text, with `server.metrics()` | Yes | [A program that restarts its server](e2e/small-restart/main.blood). It needs a server started from code |
| Timeouts, size limits and `no_sleep` for each actor type, with `rivet.Config` | Yes | [The options](#options-of-an-actor-type) and [two actors that use them](e2e/actors/limits.blood) |
| Using the services from a task forked inside a handler | Not yet |  |
| Serverless mode | Not yet |  |
| **Storage** |  |  |
| SQLite per actor, with bound values and migrations | Yes | [Counter](examples/counter/actors/live.blood). Values and rows can be text, bytes, bools, `i32`, `i64`, `u32`, `u64`, `f32` and `f64`. SQLite integers are signed, so a larger `u64` fails with `sql.integer_too_large` |
| Rows changed and last insert id, with `write()` on a statement | Yes | [Probe actor](e2e/actors/probe.blood) |
| Several statements at once, with `script()` | Yes | [Probe actor](e2e/actors/probe.blood). They cannot have bound values |
| Transactions, with `rivet.transaction() { ... }?` | Yes | [Order state machine](examples/order-machine/actors/live.blood) |
| Transactions with a time limit, with `rivet.transaction_within(timeout_ms) { ... }?` | Yes | [Probe actor](e2e/actors/probe.blood). An expired one fails with `sqlite.transaction_expired` and saves nothing |
| Blobs | Yes | [Probe actor](e2e/actors/probe.blood) |
| **Realtime** |  |  |
| Events to every connected client | Yes | [Chat room](examples/chat-room/actors/live.blood) |
| Events with several arguments, with `rivet.Events.send_args(name, args)` | Yes | [Probe actor](e2e/actors/probe.blood) |
| List connections, read their parameters, find the current one | Yes | [Chat room](examples/chat-room/actors/live.blood) and [probe actor](e2e/actors/probe.blood). The current one is also there in WebSocket message and closed events |
| Send to one connection, or disconnect it | Yes | [Probe actor](e2e/actors/probe.blood) |
| Disconnect every connection, or all but the caller's, with `disconnect_all` and `disconnect_others` | Yes | [Probe actor](e2e/actors/probe.blood). A Blood client connects again while a task waits on the connection or `run()` is running |
| Hooks: before connect, connect, disconnect | Yes | [Chat room](examples/chat-room/actors/api.blood) |
| The client's request in the before connect and connect hooks, with `rivet.Context.request()` | Yes | [Probe actor](e2e/actors/probe.blood). An actor can check a cookie, an Origin or an authorization header there |
| Hook that can refuse an event subscription, with `@rivet.on_subscribe()` | Yes | [Probe actor](e2e/actors/probe.blood). A refusal closes that client's whole connection. A Blood client gets the actor's own error and does not connect again |
| **Schedules** |  |  |
| Run once, after a delay or at a time | Yes | [Reminders](examples/reminders/actors/live.blood) and [probe actor](e2e/actors/probe.blood) |
| Repeat, every so often or by cron | Yes | [Probe actor](e2e/actors/probe.blood). `every` needs at least 5 seconds, and cron works in whole minutes |
| List and cancel | Yes | [Reminders](examples/reminders/actors/live.blood) and [probe actor](e2e/actors/probe.blood) |
| Look up one planned call and its input, with `rivet.Schedule.find(id)` and `find_repeating(name)` | Yes | [Probe actor](e2e/actors/probe.blood) |
| Past runs of a repeating call, with `rivet.Schedule.history(name, limit)` | Yes | [Probe actor](e2e/actors/probe.blood). Rivet keeps 100 for each repeating call. A `limit` of 0 returns the last 20 |
| How many past runs Rivet keeps, with `Counter.every(name, ms).keep_runs(count)`, also after `cron` | Yes | [Probe actor](e2e/actors/probe.blood). The count can be 0 to 1,000 |
| **HTTP and WebSockets** |  |  |
| Raw HTTP handler, with `@rivet.on_request()` | Yes | [Probe actor](e2e/actors/probe.blood). An invalid answer becomes a 500 at once |
| Two response headers with the same name, such as two `set-cookie` | Not yet | The native library keeps one value for each name, so the response fails with `http.repeated_header` |
| Raw WebSocket handler, with `@rivet.on_websocket()` | Yes | [Probe actor](e2e/actors/probe.blood) and [its tests](e2e/actors/probe_tests.blood) |
| Streaming HTTP responses, with `rivet.Response.stream(status, headers)` | Yes | [Probe actor](e2e/actors/probe.blood). Writes wait when the reader is slow |
| **Blood client** |  |  |
| Typed actions, keys of several parts, create input, connection parameters | Yes | [End-to-end client](e2e/client/main.blood) |
| Call an action by its name, with `actor.call<T>("add", [json, json])` | Yes | [More client checks](e2e/client/client_more.blood). For actors in another language. Names are as on the wire, such as `storeBytes` |
| Errors with the actor's group, code, message and `metadata`, over HTTP and over a connection | Yes | [More client checks](e2e/client/client_more.blood) |
| Live connections with typed event streams | Yes | [Chat room](examples/chat-room/client/main.blood). Several readers of one event each get every event |
| Read events by their name, with `actor.events_named<T>("newCount")` | Yes | [More client checks](e2e/client/client_more.blood) |
| Reconnecting after a lost connection | Yes | [More client checks](e2e/client/client_more.blood). It happens while a task waits on the connection or [`run()`](#keep-a-connection-alive) is running |
| Raw HTTP requests to an actor | Yes | [End-to-end client](e2e/client/main.blood) |
| Raw WebSocket client | Yes | [End-to-end client](e2e/client/main.blood) |
| Unsubscribe, connection state, count of dropped events | Yes | [End-to-end client](e2e/client/main.blood) |
| The id of the connected actor, with `actor.connected_id()`, and changes of the connection state, with `actor.state_changes()` | Yes | [More client checks](e2e/client/client_more.blood) |
| A time limit for calls, with `with_time_limit(ms)` | Yes | [More client checks](e2e/client/client_more.blood). [The limits without it](#time-limits) |
| The pool and region of a new actor, with `with_pool(pool)` and `with_region(name)` | Yes | [More client checks](e2e/client/client_more.blood). They only matter if the call creates the actor. Checked on an Engine with one region |
| Reach an actor without creating it, with `existing()` | Yes | [More client checks](e2e/client/client_more.blood). Calls and connections fail at once with `actor.not_found` if there is none |
| Create an actor that must not exist yet, with `create_new()` | Yes | [More client checks](e2e/client/client_more.blood). It fails with `actor.duplicate_key` if there is one |
| Reach an actor by its id, with `MyActor.with_id(id)`, and look the id up, with `actor.resolve()` | Yes | [More client checks](e2e/client/client_more.blood). `resolve` creates the actor first, unless you use `existing()` |
| Read an HTTP response as it arrives, with `actor.fetch_stream(request)` | Yes | [More client checks](e2e/client/client_more.blood) |
| Extra request headers, with `with_header(name, value)` | Yes | [More client checks](e2e/client/client_more.blood) |
| Extra subprotocols on a raw WebSocket, with `rivet.ClientSocket.open_with(actor, path, subprotocols)` | Yes | [More client checks](e2e/client/client_more.blood) |
| An actor's URLs for other clients, with `actor.gateway_url(path)` and `actor.websocket_url(path)` | Yes | [More client checks](e2e/client/client_more.blood). The URLs contain the token, so keep them secret. They point to the gateway that the endpoint names in `/metadata`, so the first call may send a request |
| Reading events with several arguments, with `next_args()` | Yes | [More client checks](e2e/client/client_more.blood) |
| Why a connection was refused or ended, with `actor.connection_error()` | Yes | [More client checks](e2e/client/client_more.blood). If `connect()` itself is refused, it fails with the actor's error |
| `https://` and `wss://` Engines | Yes | Runs on Blood's own TLS 1.3 package, which is pre-alpha. Checked against a local TLS proxy only |
| **Tests** |  |  |
| Stand-in layers, so tests need no Engine | Yes | [Counter tests](examples/counter/actors/counter_tests.blood) |
| **Left out on purpose** |  |  |
| Actor `state` and `vars`, and connection state | Deprecated | Use SQLite |
| Actor KV | Deprecated | Use SQLite |
| Queues | Deprecated |  |
| `preventSleep` | Deprecated | Use `rivet.Context.keep_awake()` |
| The plain `run` handler | Deprecated |  |
| Workflows | Out of scope for now |  |

In the client rows, `actor` is a field of the typed client, as in `Counter.at(key).actor.resolve()`. An action cannot be named `at`, `at_key`, `with_id`, `after`, `at_time`, `every`, `cron`, `background`, `dispatch`, `connect`, `existing`, `create_new`, `with_header`, `with_pool`, `with_region`, `with_time_limit` or `keep_runs`, because the generated code uses those names.

## Known limits

The ones that matter most come first.

- A failed assert or an integer overflow in a handler ends the whole program, with every actor in it. Blood cannot contain a trap inside a program.
- In-memory data per actor is not offered. Keep data in the actor's SQLite database.
- A `Vec<u8>` travels as a list of numbers. Go and Blood actors read it as bytes. A TypeScript actor gets a `number[]`, so wrap it in `new Uint8Array(...)` there.
- Values from TypeScript: input, replies and events are read exactly as they were sent. Only if a value does not fit its type are TypeScript's forms for bytes, big integers, sets and `undefined` converted. `send`, `send_args`, `next_args` and an error's `metadata` give the actor's JSON unchanged, so from a TypeScript actor they can contain forms such as `["$BigInt","7"]`.
- Bursts of several hundred new actors at once can fail with `actor.action_timed_out` or `guard.service_unavailable`. The server works normally afterwards.
- Stopping takes longer when many actors are awake. 40 stops took 1.6 to 7.0 seconds, with a median of 3.1.
- `Server.stop()` waits as long as a handler runs, so a handler that never returns blocks it, and an action must not stop its own server with it.
- WebSockets that stay open while an actor sleeps are not offered yet.
- An actor whose handler outlives `sleep_grace_ms` keeps a little memory in the server until that actor starts again or the server stops. The native library does not report the end of such an actor.
- If the Engine's `/metadata` cannot be reached, every client call fails, unless you turn the lookup off with `metadata_lookup: false`.
- The Engine sometimes closes a busy raw WebSocket with `1011 ups.consumer_closed`.
- A response cannot have two headers with the same name, such as two `set-cookie`.
- A task forked inside a handler cannot use the actor's services yet, and serverless mode is not there yet.
- A process runs one server at a time.
- TLS in the Blood client runs on Blood's own TLS 1.3 package, which is pre-alpha and unaudited.

## What is in this folder

- `rivet/`: the SDK. `rivet/native/` is the only part that knows the C library.
- `examples/`: the five examples. Each has its actors in `actors/` and a client in `client/`.
- `e2e/`: actors that use the SDK's features, and clients that check them against a real Engine.
- `pkg/`: packages copied from Blood 0.0.19, with its [license](pkg/LICENSE).

## Tests

An actor depends only on services, so a test can put its own in their place. From [`actors/counter_tests.blood`](examples/counter/actors/counter_tests.blood):

```rust
test "adding returns the new count" {
    provide { AlwaysThree, OnlyCountChanged, CounterLive } {
        assert Counter.increment(Increment { amount: 1 })?.count == 3
    }
}
```

Build the native library first, then run all the tests that need no Engine, network or API key:

```sh
blood test rivet examples e2e --release
```

They cover the examples' actors, the names and errors callers see, the code the derive writes, and the rules of the order state machine in every state an order can reach.

To check the SDK against a real Engine, start the probe actor in one terminal:

```sh
RIVETKIT_ENGINE_AUTO_DOWNLOAD=1 blood run e2e.main
```

Then run its client in another. It checks 248 behaviours, prints a line for each, and ends with `all passed`:

```sh
blood run e2e.client.main
```

The Engine sometimes closes a busy raw WebSocket with `1011 ups.consumer_closed`, so the check "one task sends while another reads" can fail once in a while. Running the client again passes. The Engine can also answer `guard.service_unavailable` when hundreds of new actors start in the same instant.

A second pair checks the overload limits when they are set only in code. Stop the first server, then start this one:

```sh
RIVETKIT_ENGINE_AUTO_DOWNLOAD=1 blood run e2e.small.main
```

```sh
blood run e2e.small.client.main
```

It makes 60 calls at once. In our run, 14 were answered and 46 were refused with `actor.overloaded`.

A third program needs no other program: it starts and stops its own server several times in one process, and checks that an actor's data survives a restart. With `RIVET_CHECK_HANDLES=1` it also prints after each stop how many handles of the native library are left, which should be 0. Stop the other servers first:

```sh
blood run e2e.small.restart.main
```

Start the server of either pair with `RIVET_CHECK_HANDLES=1` as well to look for leaks. When you stop it, it prints how many handles of the native library are left. It also prints how many actors it ended itself because Rivet reported no end for them. Those are cleaned up and are not a leak. Without the variable it prints nothing about them. Under `blood run` the line appears a moment after the prompt returns, and the exit code is always 130. To get an exit code that fails on a leak, build the server with `blood build e2e.main -o /tmp/e2e-server` and run that.

## Learn more

- [Rivet Actors documentation](https://rivet.dev/docs/actors)
- [Blood](https://github.com/anomalyco/blood)
- [Rivet Discord](https://rivet.dev/discord)
