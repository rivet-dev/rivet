# http.tls

> [!WARNING]
> **Blood TLS in `http.tls` is early pre-alpha and unaudited. Do not use it in production.** APIs will change.

Pure-Blood client TLS provider (`http.tls.Live`) implementing `pkg/http`'s
`service http.Tls` over `pkg/tls/io` and `pkg/tls`.

Callers using `service http.Tls` (such as `http.HttpStream`) that provide `http.TlsNone`
omit the native TLS transport (note: host validation still reuses `tls.ServerName.parse`,
and `http.ClientFetch`, `http.H2Socket`, and `http.accept_tls` still depend on `pkg/tls` and
`pkg/tls/io` directly);
callers that
want TLS 1.3 provide `http.tls.Live` alongside the host (or simulated)
`std.sys` services it needs:

- `std.sys.Net`
- `std.sys.Poll`
- `std.sys.Clock`
- `std.sys.Random`
- `std.sys.TlsRoots`

The package declares the `caps` ceiling of its `http` dependency (see
`package.blood`, with no `provide` sites of its own) and zero FFI: every OS interaction passes through
those explicit service requirements.

## Surface

- `http.tls.Live`: zero-argument layer implementing `http.Tls`. Each
  `provide { http.tls.Live }` scope mints a fresh `http.TlsMintCap` via
  `http.TlsIssuer.next()` and maintains an isolated, mutex-guarded,
  generation-stamped slot table. Live linear `tls.io.Stream` instances sit in
  shared typed `std.hot` boxes so the slot-table mutex is never held across
  network or poll I/O.

`http.tls.Live` is the sole public export; `map_alpn` and `map_tls_error` are
package-private helpers.

## Ownership and lifecycle

- `connect(fd_raw_or_token, config)` validates the token and server name (via
  `tls.ServerName.parse`), loads trust anchors via `tls.TrustStore.system()`,
  draws and zeroizes a 32-byte handshake seed from `std.sys.Random`, configures
  the socket non-blocking, and drives the TLS 1.3 handshake over `tls.io.Wire`
  under `config.timeout_ms` (defaulting to 30 seconds when `0`, retrying `EINTR`,
  and offering `["h2", "http/1.1"]` when `config.alpn_h2` is `true`, otherwise
  `["http/1.1"]`), flushing the client `Finished` flight before returning
  `http.TlsOpened`.
- On any `connect` failure, `http.tls.Live` aborts the handshake, closes its
  `std.sys.Poller`, and releases the descriptor back via `std.os.into_raw`
  without calling `std.sys.Net.close`, so the caller retains ownership of the
  underlying descriptor or token as promised by `http.Tls.connect`.
- `connect_start(fd_raw_or_token, config)` performs the same validation, setup,
  and `tls.TlsHandshake.client` construction without blocking on handshake I/O,
  leaving descriptor ownership with the caller on error and transferring it to
  the returned linear `http.TlsStream` on success. `handshake_within(s,
  timeout_ns)` advances that single in-progress handshake (and flushes the
  final client `Finished` flight) in bounded 50 ms `CLOSE_POLL_SLICE_NS`
  slices, returning `None` when `timeout_ns` elapses without closing the
  stream, `Some(alpn)` once established, or failing on TLS/I/O/state error.
  `read_within` and `write_some_within` fail `TlsErrorKind.Protocol` until
  `handshake_within` returns `Some(alpn)`.
- On `connect` success (or `connect_start` success), `http.tls.Live` owns the
  descriptor inside the returned linear `http.TlsStream`. `read_within` (and
  the unbounded `http.Tls.read`
  helper) buffers any unread tail of a decrypted TLS record so returning at most
  `max_bytes` never drops plaintext, retries `EINTR`, and returns `None` when
  its `timeout_ns` elapses without closing the stream. `write_some_within`
  (and `http.Tls.write_some`) seals up to 16 KiB per call, drains queued
  ciphertext, returns `Some(n)` once sealed (so callers never double-seal on a
  flush timeout), and flushes queued ciphertext when passed an empty slice.
- `close(move s)` always consumes `s` via `http.TlsStream.unpack(cap, move s)`.
  Handles with a zero, foreign, out-of-range, or stale generation are ignored
  without touching any live slot. For a valid handle, `close` frees the slot,
  bumps its generation, closes the poller, zeroizes any buffered unread
  plaintext, and calls `tls.io.Stream.shutdown_write().close()`, which sends a
  best-effort `close_notify`, wipes the TLS session, and closes the underlying
  descriptor on every outcome.

## Verification

```sh
blood check pkg/http/tls
blood lint pkg/http/tls
blood test pkg/http/tls/native_tls_tests.blood
```
