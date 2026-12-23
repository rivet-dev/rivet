# pkg/http

> [!WARNING]
> **The Blood TLS and cryptography used by `pkg/http` are early pre-alpha and unaudited. Do not use them in production. Their APIs will change.**

WebSocket handshakes use `std.crypto` even without TLS.

`pkg/http` provides HTTP/1.1 and HTTP/2 clients and servers, HPACK, TLS 1.3 over `pkg/tls`, routing, forms, cookies, HTML and SSE, all in Blood over `std`, `pkg/tls`, `pkg/tls/io` and `pkg/schedule`; `Conn`, `Reader`, `H2Conn` and `Hpack` operate on bytes without sockets, clocks or randomness.

## HTTP/1.1 client

`http.Client` is `shareable`; depend on `needs { http.Client }`. `http.ClientFetch(config)` is the network provider; `http.Client.Stub(move config)` (`ClientStubConfig.empty()`) answers offline with no host services. `ClientRequest` has `get`/`post`/`put`/`patch`/`delete`/`head`/`new` and `with_*` builders. `Client.execute(req)?` buffers a `ClientResponse` up to `req.max_response_bytes` (default `CLIENT_DEFAULT_MAX_RESPONSE_BYTES`, 8 MiB). `Client.execute_all(reqs, max_in_flight)` returns one result per request in input order: `0` uses the reactor's default upper bound of 256 in flight (`ClientFetch` and `Client.Stub` ignore `max_in_flight` and execute one request at a time), `Client.Reactor` caps per-host connections at 64 (or `cfg.max_conns_per_host`), and 256 MiB bounds bodies kept or in flight. `Client.open(req)?` returns a linear `OpenedResponse`.

```blood
let req: http.ClientRequest = http.ClientRequest.get("https://example.com/api")
let resp: http.ClientResponse = provide { http.ClientFetch(http.ClientFetchConfig.default()) } {
    http.Client.execute(req)?
}
```

- **ClientFetch:** each `open` runs one single-hop HTTP/1.1 exchange on a fresh connection (no pooling or keep-alive reuse) and buffers the body. `ClientTimeout` (10 s connect, 30 s headers, 60 s total, 30 s idle; `0` disables a phase) enforces `connect_ms` (DNS, dial, and TLS), `headers_ms` (request send and response head), and `idle_ms` (each body read) independently, each capped by `total_ms` (falling back to `CLIENT_FETCH_NO_TIMEOUT_MS` when both the active phase and `total_ms` are `0`), reporting the expiring `TimeoutPhase`. Task-scope cancellation fails `RequestError.Cancelled`.
- **Reactor and policy:** `http.Client.Reactor(config)` (`ClientReactorConfig.default()`) adds streaming, keep-alive pooling and per-phase timeouts over one `std.sys.Poller`; `max_idle_per_host: 0` or `idle_pool_timeout_ms: 0` disables pooling and emits `Connection: close`. Defaults refuse cleartext `http://` with `RequestError.Insecure` unless `allow_http: true`, and private addresses unless `allow_private_ips: true`; resolved addresses must pass strict `http.parse_ip` and be global RFC 6890 (`http.is_private`). The dialer connects to IPv4 only.
- **Redirects and retries:** `ClientFetch` is single-hop. `execute_with_redirects` (`RedirectConfig`: `301`/`302`/`303`/`307`/`308`, default `max_redirects` 10, `strip_sensitive_cross_origin: true`, `allow_https_downgrade: false` failing `RequestError.Downgrade`, rewriting `303` and `301`/`302` `POST` to `GET` without body or representation headers), `execute_with_retry` (`RetryConfig` over `pkg/schedule`: idempotent methods on `408`/`425`/`429`/`500`/`502`/`503`/`504`, `retry_non_idempotent: true` to widen, `Retry-After`) and `execute_with_retry_and_redirects`.
- **Streaming:** `http.HttpStream` streams HTTP/1.1 bodies and WHATWG §9.2.6 SSE over `http.Tls` or plain TCP `std.os.Fd`, with per-phase deadlines, task-scope cancellation and optional `std.tasks.CancelToken` abort. `StreamConfig.max_body_bytes` defaults to `None`; close linear streams with `defer http.HttpStream.close(move s)`.

## HTTP/1.1 server

`serve_handler` drives a `Handler` through the poll reactor. `check_head` runs once per request; a refusal closes the connection before the body is buffered. An accepted incomplete request with `Expect: 100-continue` gets one interim response after framing and size checks; its original read deadline holds across partial writes. `handle` receives a contiguous body, including for chunked input; use `header_in(rx, req.trailers, name)` for trailers and `req.wire_len()` for the pipeline boundary.

Head limit is 8 KiB and 32 fields; `Config` controls decoded bytes (1 MiB default), chunked wire bytes, timeouts and request count. The parser validates origin-form, HTTP(S) absolute-form and `OPTIONS *`; only one chunked transfer coding is decoded. `write_bytes_response` writes binary replies; `PreparedReply.new(status, content_type, move bytes)` implements `Handler`, reuses its serialized head only while Date and persistence agree, and omits HEAD bodies. `begin_chunks`/`write_chunk`/`finish_chunks` stream chunks; only the final call emits the zero chunk.

- **Routing, forms, cookies, SSE:** `Endpoint` tables match via `resolve` and generate OpenAPI via `openapi`; `serve`/`serve_with`/`serve_on`/`serve_on_signals` serve an `App` layer; `@derive(http.Route)`/`@derive(http.Api)` generate typed handlers and clients. Forms decode `application/x-www-form-urlencoded` and read `Cookie`; RFC 6265 `Set-Cookie` defaults to `HttpOnly; Secure; SameSite=Lax; Path=/` and rejects CR/LF/`;`; signed cookies use keyed BLAKE3 with constant-time `std.crypto.ct_eq`. `CookieJar` keeps cookies in memory with caller-supplied epoch seconds and RFC 6265 scope, path and `Secure`/`__Secure-`/`__Host-` checks. `sse_writer` writes `text/event-stream` and Datastar frames, sanitizing line breaks.
- **Exchange and lifecycle:** `http.Exchange` is non-`shareable` (middleware hooks delegate via trailing `..`); for optional offload, `Outcome.Pipe` returns `501 Not Implemented` under `PipeLane.None`; `BodyPlan.Worker` runs inline on `Exchange.handle` under `WorkerLane.None` and returns `501` under `WorkerHandler.None` (or when a worker returns `Outcome.Upgrade`); `SseHub.None` returns `false` from `subscribe`; overload sheds `503 Service Unavailable` with optional `Retry-After`; `WorkerPool.new` requires `std.tasks.Tasks` (`WorkerLimitExceeded` above `max_workers()`). Each in-memory `SseHub` and `WorkerPool` attaches to one reactor at a time, and `ServerHandle` / `WorkerPool` handles are non-`Discard` and require explicit `share`/`release`. `BoundServer.bind`/`bind_unix`/`from_listener` return `(BoundServer, ServerHandle)`, where linear `BoundServer` runs via `run`/`run_tls` variants or `close`; `run_tls*` serve HTTP/1.1 over TLS 1.3 (absent or `http/1.1` ALPN only, `IoKind.Invalid` for Unix sockets); `ServerHandle` is `shareable`/`Portable` with immediate `addr`/`port` including the resolved ephemeral port when bound to `0`.

## HTTP/2

For HTTPS the client verifies the certificate and requires ALPN `h2`; cleartext prior knowledge requires `H2Policy { allow_http: true }`; private addresses opt in separately. The dialer connects to IPv4 only; synchronous `HostLookup` is outside the deadline.

Call `socket.next(deadline)` until streams complete; match replies by stream ID. `Informational` is not final, `Reset` ends one exchange, `GoAway` reports the last stream the peer might have processed, and a nonzero `H2Error.stream` is local. Close after a connection/transport error or EOF; drain with `drain`, finish active streams, `flush`, then `close`.

`H2Socket.accept(move fd, config)` serves clear listeners. For TLS configure `tls.TlsServer` with `alpn: ["h2", "http/1.1"]` and call `http.accept_tls(move fd, server, config, deadline)`: `Negotiated.Http1` owns an `H1Server` whose `serve(mut handler, config)` runs HTTP/1.1 and closes the peer; `Negotiated.Http2` owns an `H2Socket` whose `respond(stream, move reply)` plus flush answers requests.

### Incremental full-duplex streaming is opt-in

`H2Config { mode: .Streaming }` (or `H2Config.streaming()`: 4 MiB + 64 KiB stream window, 16 MiB connection window) switches from default `H2Mode.Buffered`. `H2Conn.receive_stream`/`H2Socket.next_stream` emit `H2StreamEvent` values. Both expose `open_stream`, `send_headers`, `send_data`, `send_trailers`, `release_stream_capacity` and `reset`. Connection credit returns on frame acceptance; stream credit waits for `release_stream_capacity` to emit WINDOW_UPDATE. `poll_stream(deadline)` returns `H2Poll.Event`, `.Progress`, `.Timeout` or `.Eof`; a read `.Timeout` is non-terminal, write failures are terminal.

### Bounds and protocol choices

- Buffered defaults: 256 active streams, 1 MiB per body, 8 MiB queued body bytes per direction; streaming uses explicit credit and caller-owned events/output.
- Frames are at most 16 KiB; field blocks permit 64 KiB compressed and decoded including HPACK overhead, 128 fields and 64 continuations; `Hpack` decoder: 4 KiB dynamic table and RFC 7541 Huffman; `Hpack` encoder: static indices and uncompressed never-indexed literals with a zero-sized dynamic table.
- Push is disabled; no HTTP/1.1 Upgrade to h2c, CONNECT tunnel, priority tree or automatic fallback; gRPC framing/metadata/compression live outside `pkg/http`; no transparent content decompression.

## TLS 1.3, package shape and tests

TLS 1.3 comes from `pkg/tls` and `pkg/tls/io`, used by `ClientFetch`, `HttpStream` (via `http.Tls`/`http.tls.Live`), `H2Socket`, `http.accept_tls` and `BoundServer.run_tls`/`run_tls_on_signals`; `http.TlsNone` omits native TLS. `pkg/http` declares `caps: [.Net]` and depends on `schedule`, `tls` and `tls.io`. Explore with `blood map pkg/http` / `blood show <sym>`.

```sh
blood test pkg/http/
```

Caveats: TLS and cryptography are pre-alpha and unaudited; WebSocket handshakes use `std.crypto` even without TLS. `ClientFetch` is single-hop; the dialer is IPv4-only. gRPC framing and compression live outside `pkg/http`.
