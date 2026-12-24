# tls.io

> [!WARNING]
> **Blood TLS is early pre-alpha and unaudited. Do not use it in production.** APIs will change.
>
> `tls.io` wraps [Blood's TLS 1.3 implementation](../README.md). See the [security policy](../../../.github/SECURITY.md).

`tls.io` connects the sans-I/O TLS state machines in `pkg/tls` to non-blocking sockets. It owns each `std.os.Fd` until the handshake or stream closes.

## Handshake

Construct a client or server with `Handshake.client` or `Handshake.server`. The socket must already be non-blocking. Call `Handshake.drive` once after construction, then again each time the socket is ready. A drive at or after the deadline fails with `HandshakeError.Timeout`.

`Drive.Waiting` retains the handshake. `Drive.Open` returns an established `Stream`. `HandshakeError` is `Timeout`, `Io` (socket failure or EOF before the handshake finishes) or `Protocol` (TLS failure). Every failure closes the socket and wipes handshake state. `Handshake.close` does the same for a waiting handshake.

If your event loop owns the deadline, construct with `Handshake.client_manual` or `Handshake.server_manual` and call `Handshake.advance()` instead. The client timestamp still sets the time for certificate checks. Check the deadline before each advance and call `Handshake.close` on timeout. Manual handshakes have no internal deadline. Calling `drive` on one closes the socket and fails with `HandshakeError.Timeout`.

`advance` returns the same `Drive` states and fails with the original `tls.Error`. `Io { fault }` carries the socket's `std.sys.IoError`, `Truncated { at }` identifies the phase interrupted by EOF, and `Protocol { rule, at }` keeps the rejected rule and phase.

On `Waiting`, watch for writes if `Handshake.wants_write()` is true, otherwise reads. On `Open`, `Stream.alpn()` retains the selected protocol for the lifetime of the stream (`None` if none was negotiated).

Use `Handshake.borrow_fd` or `Stream.borrow_fd` to register the socket with `std.sys.Poll`. A borrowed descriptor is valid only while its owner is alive. Borrow again from the `Stream` after `Drive.Open`.

## Streams

`Stream.write` accepts plaintext when earlier ciphertext has drained. `Flow.Blocked` means the caller should wait for writable readiness and retry. `Flow.Moved` counts accepted plaintext. Even after `Flow.Moved`, check `Stream.wants_write()` and drain any pending ciphertext before closing. Receiving the peer’s `close_notify` closes only the peer’s write side (RFC 8446 §6.1), so the local side can still write application data until it sends its own `close_notify` with `Stream.shutdown_write` or the session fails closed.

`Stream.read` delivers at most one non-empty application-data record per call and leaves any further buffered records for the next call. It returns `Flow.Moved` for that record and `Flow.Blocked` once the socket has nothing more to give. A partial record reads on (`NeedMore`) and a record that carries no data is absorbed while reading continues, so one call delivers plaintext as soon as the socket completes a record; empty application records are progress and never become `Moved { n: 0 }`.

`Stream.read` drains ciphertext this stream queued first, but transmit backpressure never becomes `Flow.Blocked` while a buffered record can still be opened: a reciprocal KeyUpdate waiting for a writable socket must not hold back the data behind it. A caller therefore asks for writable readiness for as long as `Stream.wants_write()` is true after `Flow.Blocked`, and readable readiness always, because reads must keep arriving.

`Stream.read_buffered` opens only records already in the receive buffer and never reads the socket: it returns `Flow.Blocked` as soon as a complete record must arrive from the socket. A caller uses it to decode coalesced traffic while earlier ciphertext is still flushing. `Stream.flush` drains queued ciphertext without opening records or reading the socket; a send failure fails the session closed and drops the buffered ciphertext.

A peer's `KeyUpdate(update_requested)` is answered once by a `KeyUpdate(update_not_requested)`. While that answer is undrained and no application data is sealed behind it, further requests still ratchet the read key but append nothing, so a peer that alternates requests with data cannot grow the transmit buffer without bound. The note clears when a call begins with an empty transmit buffer (`open`, `update_keys`: the answer reached the socket) or when `seal` or `seal_empty` appends application data behind it, so the next request is answered with a fresh record.

`Stream.read` returns `Flow.Ended` after the peer's `close_notify` arrives; trailing bytes coalesced behind the alert are discarded (RFC 8446 §6.1), so a later receive cannot open them. A failure to drain queued ciphertext while handling `PeerClosed` returns `Flow.Failed { error }` and fails the session closed instead of reporting a clean end. TCP EOF without `close_notify` returns `Flow.Failed { error: tls.Error.Truncated { at: tls.Phase.Connected } }` and fails the session closed as well: both traffic secrets and keys are wiped and buffered ciphertext is dropped, so later reads, writes and `Stream.shutdown_write` all fail closed rather than writing into a dead connection. Socket send or receive failures fail the session closed and drop buffered ciphertext, so a retry cannot send the same application data twice. Protocol failures keep their `tls.Error` rule and best-effort alert, discard the rejected record from `rx`, and `Flow.Failed` carries socket failures as `tls.Error.Io { fault }` with the original kind and path.

Call `Stream.shutdown_write` for a clean local close. It queues `close_notify`, wipes the session immediately, and returns `Shutdown`: `Shutdown.Done` once `close_notify` was fully sent, the socket's write side was shut down, and the descriptor closed; `Shutdown.Pending { closing }` on backpressure, keeping the descriptor open so the caller can poll `Closing.borrow` and retry `Closing.finish` (or discard via `Closing.close` / `Shutdown.close`); or `Shutdown.Failed { error }` with the descriptor closed on a dead session, send failure, or shutdown failure (`Io { fault }` preserves the socket error).

`Stream.close` aborts the session and closes the descriptor without sending `close_notify`.

## Buffered socket I/O

`Wire.drain()` returns `Ok(true)` when the transmit buffer is empty, `Ok(false)` on backpressure, or `Err(tls.Error.Io { fault })`. A zero-byte send with bytes pending counts as a broken pipe. `Wire.receive()` appends ciphertext and returns `Flow`; here `Ended` means TCP EOF.

`Wire.wants_write()` reports unsent bytes (`pending_write()`, `sent_bytes()`, `buffered_read()` expose buffer counts; `queue_write()`, `queue_read()`, `take_read()`, and `clear_read()` move bytes in and out without exposing internal fields). `Wire.needs_recv()` is true only when the receive buffer is empty or holds a partial record; TLS can process a complete record or reject an invalid header immediately. Use `Wire.flush()` for a status-only drain; `Flush.Failed { error }` keeps the socket failure instead of a bare unit variant. `Wire.into_fd()` and `Stream.into_fd()` zeroize buffered bytes and return the socket without closing it.

## Verification

```sh
blood test pkg/tls/io/stream_tests.blood
blood lint pkg/tls/io
```

The tests use loopback sockets for partial writes, slowloris timeout, descriptor reuse, application data, `close_notify`, plaintext rejection and truncation.
