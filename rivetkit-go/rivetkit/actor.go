package rivetkit

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"net/url"
	"runtime/debug"
	"strconv"

	"github.com/rivet-dev/rivetkit-go/v3/internal/abi"
)

// actorInstance is one generation of one actor: the Go value plus the
// plumbing that turns runtime events into hook calls.
type actorInstance[A any] struct {
	core    *actorCore
	def     *Def[A]
	actor   A
	created bool
}

func newActorHostFactory[A any](rt abi.Runtime, def *Def[A]) abi.ActorHostFactory {
	return func(c *abi.Completion) abi.ActorHost {
		starting, _ := c.Payload.(*abi.ActorStarting)
		core := &actorCore{rt: rt, handle: c.Actor, aborted: make(chan struct{})}
		if starting != nil {
			core.id = starting.ActorID
			core.name = starting.Name
			core.region = starting.Region
			core.isNew = starting.IsNew
			core.hasInput = starting.HasInput
			core.input = starting.Input
			key, err := decodeKey(starting.KeyJSON)
			if err != nil {
				slog.Warn("rivetkit: actor key is not a JSON array", "actor_id", core.id, "error", err)
			}
			core.key = key
		}
		return &actorInstance[A]{core: core, def: def}
	}
}

// decodeKey reads the key the runtime reports: a JSON array of strings and
// numbers. Numbers are kept as their decimal text, which is how the engine
// shows them.
func decodeKey(text string) ([]string, error) {
	var segments []any
	if err := json.Unmarshal([]byte(text), &segments); err != nil {
		return nil, err
	}
	key := make([]string, 0, len(segments))
	for _, segment := range segments {
		switch v := segment.(type) {
		case string:
			key = append(key, v)
		case float64:
			key = append(key, strconv.FormatFloat(v, 'f', -1, 64))
		default:
			return nil, fmt.Errorf("unsupported key segment %T", segment)
		}
	}
	return key, nil
}

// Deliver routes one completion. It never blocks: every hook runs in its
// own goroutine, which is also where a panic is contained.
func (a *actorInstance[A]) Deliver(c *abi.Completion) {
	def := &a.def.def
	switch c.Kind {
	case abi.EvActorStarting:
		go a.start(c)
	case abi.EvOnCreate:
		go a.hook(c, "OnCreate", def.OnCreate)
	case abi.EvOnWake:
		go a.hook(c, "OnStart", def.OnStart)
	case abi.EvRun:
		go a.run(c)
	case abi.EvAction:
		go a.action(c)
	case abi.EvOnRequest:
		go a.request(c)
	case abi.EvOnWebSocket:
		go a.websocket(c)
	case abi.EvOnBeforeConnect:
		go a.beforeConnect(c)
	case abi.EvOnConnect:
		go a.connEvent(c, "OnConnect", def.OnConnect)
	case abi.EvOnDisconnectFinal:
		var fn func(A, *Context, *Conn) error
		if def.OnDisconnect != nil {
			fn = func(actor A, ctx *Context, conn *Conn) error {
				def.OnDisconnect(actor, ctx, conn)
				return nil
			}
		}
		go a.connEvent(c, "OnDisconnect", fn)
	case abi.EvOnBeforeSubscribe:
		go a.subscribe(c)
	case abi.EvOnSleep:
		go a.hook(c, "OnSleep", def.OnSleep)
	case abi.EvOnDestroy:
		go a.hook(c, "OnDestroy", def.OnDestroy)
	case abi.EvActorAborted:
		a.core.abort()
	case abi.EvActorEnded:
		go a.ended(c)
	default:
		// A callback this binding never declared; the runtime should not
		// have issued it. Fail it explicitly rather than hang the actor.
		go a.unexpected(c)
	}
}

// hookContext builds the context for one callback and the function that
// tears it down: cancellation stops, hook-owned handles are released, and
// the invocation and cancel handles go back to the runtime.
func (a *actorInstance[A]) hookContext(c *abi.Completion) (*Context, func()) {
	handle := a.core.handle
	if c.Invocation != 0 {
		handle = c.Invocation
	}
	base := context.Context(context.Background())
	cancel := context.CancelFunc(func() {})
	if c.Cancel != 0 {
		ctx, cancelFn := context.WithCancel(base)
		base = ctx
		cancel = cancelFn
		// The token is cancelled by the runtime on timeout, shutdown or when
		// the dispatch ends, so this watcher always finishes.
		go func() {
			_, _ = a.core.rt.Wait(context.Background(), func(tag uint64) error {
				return a.core.rt.CancelWatch(c.Cancel, tag)
			})
			cancelFn()
		}()
	}
	ctx := &Context{Context: base, core: a.core, handle: handle}
	return ctx, func() {
		cancel()
		ctx.releaseOwned()
		if c.Invocation != 0 {
			_ = a.core.rt.ActorRelease(c.Invocation)
		}
		if c.Cancel != 0 {
			_ = a.core.rt.CancelRelease(c.Cancel)
		}
	}
}

// guard runs fn and turns a panic into an error, so a bug in one hook fails
// that call instead of the process.
func (a *actorInstance[A]) guard(fn func() error) (err error) {
	defer func() {
		if r := recover(); r != nil {
			slog.Error("rivetkit: actor hook panicked", "actor", a.core.name, "actor_id", a.core.id, "panic", fmt.Sprint(r), "stack", string(debug.Stack()))
			err = NewError("actor", "panicked", fmt.Sprintf("actor hook panicked: %v", r))
		}
	}()
	return fn()
}

func (a *actorInstance[A]) replyError(reply uint64, err error) {
	var e *Error
	if errors.As(err, &e) && e.Group != "" {
		_ = a.core.rt.ReplyError(reply, e.Group, e.Code, e.Message, e.Metadata)
		return
	}
	_ = a.core.rt.ReplyError(reply, "", "", err.Error(), "")
}

func (a *actorInstance[A]) replyUnit(reply uint64, err error) {
	if err != nil {
		a.replyError(reply, err)
		return
	}
	_ = a.core.rt.ReplyUnit(reply)
}

func notConfigured(hook string) error {
	return NewError("actor", "callback_not_configured", "actor defines no "+hook)
}

func (a *actorInstance[A]) start(c *abi.Completion) {
	ctx, done := a.hookContext(c)
	defer done()
	err := a.guard(func() error {
		actor, err := a.def.def.New(ctx)
		if err != nil {
			return err
		}
		a.actor = actor
		a.created = true
		return nil
	})
	a.replyUnit(c.Reply, err)
}

func (a *actorInstance[A]) hook(c *abi.Completion, name string, fn func(A, *Context) error) {
	ctx, done := a.hookContext(c)
	defer done()
	if fn == nil {
		a.replyError(c.Reply, notConfigured(name))
		return
	}
	err := a.guard(func() error { return fn(a.actor, ctx) })
	a.replyUnit(c.Reply, err)
}

func (a *actorInstance[A]) run(c *abi.Completion) {
	fn := a.def.def.Run
	if fn == nil {
		a.replyError(c.Reply, notConfigured("Run"))
		return
	}
	ctx, done := a.hookContext(c)
	defer done()
	err := a.guard(func() error { return fn(a.actor, ctx) })
	if err != nil {
		// Matches the Rust wrapper: a failed run stops the actor.
		slog.Error("rivetkit: actor run failed", "actor", a.core.name, "actor_id", a.core.id, "error", err)
		_ = a.core.rt.ActorStopWithError(a.core.handle, err.Error())
		a.replyError(c.Reply, err)
		return
	}
	_ = a.core.rt.ReplyBool(c.Reply, true)
}

func (a *actorInstance[A]) action(c *abi.Completion) {
	ev, _ := c.Payload.(*abi.Action)
	ctx, done := a.hookContext(c)
	defer done()
	if ev == nil {
		a.replyError(c.Reply, NewError("actor", "internal_error", "action event without payload"))
		return
	}
	if ev.Conn != 0 {
		ctx.conn = newConn(ctx, ev.Conn, nil)
	}
	binding, ok := a.def.bindings[ev.Name]
	if !ok {
		a.replyError(c.Reply, NewError("actor", "action_not_found", "action "+ev.Name+" not found"))
		return
	}
	var out []byte
	err := a.guard(func() error {
		result, err := binding.handle(a.actor, ctx, ev.Args)
		out = result
		return err
	})
	if err != nil {
		a.replyError(c.Reply, err)
		return
	}
	_ = a.core.rt.ReplyBytes(c.Reply, out)
}

func (a *actorInstance[A]) beforeConnect(c *abi.Completion) {
	ev, _ := c.Payload.(*abi.ConnEvent)
	ctx, done := a.hookContext(c)
	defer done()
	fn := a.def.def.OnBeforeConnect
	if fn == nil {
		a.replyError(c.Reply, notConfigured("OnBeforeConnect"))
		return
	}
	var params []byte
	if ev != nil {
		params = ev.Params
		if ev.HasRequest {
			ctx.request = httpRequest(ctx, &ev.Request)
		}
	}
	err := a.guard(func() error { return fn(a.actor, ctx, ConnParams{raw: params}) })
	a.replyUnit(c.Reply, err)
}

func (a *actorInstance[A]) connEvent(c *abi.Completion, name string, fn func(A, *Context, *Conn) error) {
	ev, _ := c.Payload.(*abi.ConnEvent)
	ctx, done := a.hookContext(c)
	defer done()
	if fn == nil {
		a.replyError(c.Reply, notConfigured(name))
		return
	}
	if ev == nil || ev.Conn == 0 {
		a.replyError(c.Reply, NewError("actor", "internal_error", "connection event without a connection"))
		return
	}
	conn := newConn(ctx, ev.Conn, ev.Params)
	ctx.conn = conn
	if ev.HasRequest {
		ctx.request = httpRequest(ctx, &ev.Request)
	}
	err := a.guard(func() error { return fn(a.actor, ctx, conn) })
	a.replyUnit(c.Reply, err)
}

func (a *actorInstance[A]) subscribe(c *abi.Completion) {
	ev, _ := c.Payload.(*abi.Subscribe)
	ctx, done := a.hookContext(c)
	defer done()
	fn := a.def.def.OnSubscribe
	if fn == nil {
		a.replyError(c.Reply, notConfigured("OnSubscribe"))
		return
	}
	if ev == nil || ev.Conn == 0 {
		a.replyError(c.Reply, NewError("actor", "internal_error", "subscribe event without a connection"))
		return
	}
	conn := newConn(ctx, ev.Conn, nil)
	ctx.conn = conn
	err := a.guard(func() error { return fn(a.actor, ctx, conn, ev.EventName) })
	a.replyUnit(c.Reply, err)
}

func (a *actorInstance[A]) request(c *abi.Completion) {
	ev, _ := c.Payload.(*abi.Request)
	ctx, done := a.hookContext(c)
	defer done()
	fn := a.def.def.OnRequest
	if fn == nil || ev == nil {
		a.replyError(c.Reply, notConfigured("OnRequest"))
		return
	}
	// The request context outlives nothing but the handler; it is also
	// cancelled when a streaming reader goes away.
	reqCtx, cancelRequest := context.WithCancel(ctx.Context)
	defer cancelRequest()
	ctx.Context = reqCtx
	ctx.cancelRequest = cancelRequest
	req := httpRequest(ctx, &ev.Request)
	ctx.request = req
	writer := newResponseWriter(ctx, c.Reply)
	defer writer.release()
	err := a.guard(func() error {
		fn(a.actor, ctx, writer, req)
		return nil
	})
	if writer.stream == 0 {
		if err != nil {
			a.replyError(c.Reply, err)
			return
		}
		_ = a.core.rt.ReplyHTTP(c.Reply, writer.statusCode(), writer.headers(), writer.body.Bytes())
		return
	}
	writer.finish(err)
}

func (a *actorInstance[A]) websocket(c *abi.Completion) {
	ev, _ := c.Payload.(*abi.WebSocketEvent)
	ctx, done := a.hookContext(c)
	defer done()
	fn := a.def.def.OnWebSocket
	if fn == nil || ev == nil {
		if ev != nil && ev.WS != 0 {
			_ = a.core.rt.WSRelease(ev.WS)
		}
		a.replyError(c.Reply, notConfigured("OnWebSocket"))
		return
	}
	if ev.Conn != 0 {
		ctx.conn = newConn(ctx, ev.Conn, nil)
	}
	var req *http.Request
	if ev.HasRequest {
		req = httpRequest(ctx, &ev.Request)
		ctx.request = req
	}
	ws := newWebSocket(a.core, ev.WS)
	err := a.guard(func() error { return fn(a.actor, ctx, ws, req) })
	if err != nil {
		ws.release()
	}
	a.replyUnit(c.Reply, err)
}

func (a *actorInstance[A]) ended(c *abi.Completion) {
	a.core.abort()
	a.core.mu.Lock()
	a.core.closed = true
	a.core.mu.Unlock()
	_ = a.core.rt.ActorRelease(c.Actor)
}

func (a *actorInstance[A]) unexpected(c *abi.Completion) {
	slog.Warn("rivetkit: runtime issued a callback the actor does not declare", "kind", int(c.Kind), "actor", a.core.name)
	if c.Reply != 0 {
		_ = a.core.rt.ReplyError(c.Reply, "actor", "callback_not_configured", fmt.Sprintf("callback %d is not configured", int(c.Kind)), "")
	}
	if c.Invocation != 0 {
		_ = a.core.rt.ActorRelease(c.Invocation)
	}
	if c.Cancel != 0 {
		_ = a.core.rt.CancelRelease(c.Cancel)
	}
}

// httpRequest builds the request a handler sees from the runtime's copy.
func httpRequest(ctx *Context, r *abi.HTTPRequest) *http.Request {
	target, err := url.ParseRequestURI(r.URI)
	if err != nil {
		target = &url.URL{Path: r.URI}
	}
	req := &http.Request{
		Method:        r.Method,
		URL:           target,
		Proto:         "HTTP/1.1",
		ProtoMajor:    1,
		ProtoMinor:    1,
		Header:        make(http.Header, len(r.Headers)),
		Body:          http.NoBody,
		ContentLength: int64(len(r.Body)),
		RequestURI:    r.URI,
		Host:          target.Host,
	}
	if len(r.Body) > 0 {
		req.Body = noopCloser{bytes.NewReader(r.Body)}
	}
	for _, h := range r.Headers {
		req.Header.Add(h.Name, h.Value)
	}
	if req.Host == "" {
		req.Host = req.Header.Get("Host")
	}
	return req.WithContext(context.WithValue(ctx, contextKey{}, ctx))
}

type noopCloser struct{ *bytes.Reader }

func (noopCloser) Close() error { return nil }

// responseWriter is the http.ResponseWriter OnRequest writes to. The body is
// buffered and sent as one reply when the hook returns, unless the hook calls
// Flush: from then on the status and headers are already on the wire and
// every Write streams a chunk, waiting for core to accept it so a slow reader
// applies backpressure to the handler. This is the Go form of the Rust
// `on_fetch_response` choice between a buffered and a streaming response.
type responseWriter struct {
	ctx    *Context
	reply  uint64
	header http.Header
	status int
	wrote  bool
	body   bytes.Buffer
	// stream is the runtime stream handle once Flush switched to streaming.
	stream uint64
	// err is the first streaming failure; later writes fail with it.
	err error
	// watch stops the reader-gone watcher started by Flush.
	watch context.CancelFunc
}

func newResponseWriter(ctx *Context, reply uint64) *responseWriter {
	return &responseWriter{ctx: ctx, reply: reply, header: make(http.Header)}
}

func (w *responseWriter) Header() http.Header { return w.header }

func (w *responseWriter) WriteHeader(status int) {
	if w.wrote {
		return
	}
	w.wrote = true
	w.status = status
}

func (w *responseWriter) Write(p []byte) (int, error) {
	if !w.wrote {
		w.WriteHeader(http.StatusOK)
	}
	if w.stream == 0 {
		return w.body.Write(p)
	}
	if w.err != nil {
		return 0, w.err
	}
	if err := w.send(p); err != nil {
		w.err = err
		return 0, err
	}
	return len(p), nil
}

// Flush sends the status and headers and switches the body to streaming.
// Headers changed after the first Flush are not sent, as with net/http.
func (w *responseWriter) Flush() {
	if !w.wrote {
		w.WriteHeader(http.StatusOK)
	}
	if w.stream != 0 || w.err != nil {
		return
	}
	rt := w.ctx.core.rt
	stream, err := rt.ReplyHTTPStream(w.reply, w.status, w.headers())
	if err != nil {
		w.err = err
		return
	}
	w.stream = stream
	// Cancel the handler's request context when the reader goes away, the
	// way net/http does, so a loop writing to a departed client stops.
	watchCtx, stopWatch := context.WithCancel(context.Background())
	w.watch = stopWatch
	cancelRequest := w.ctx.cancelRequest
	go func() {
		_, err := rt.Wait(watchCtx, func(tag uint64) error {
			return rt.HTTPStreamClosedWatch(stream, tag)
		})
		if err == nil && cancelRequest != nil {
			cancelRequest()
		}
	}()
	if w.body.Len() > 0 {
		if err := w.send(w.body.Bytes()); err != nil {
			w.err = err
		}
		w.body.Reset()
	}
}

func (w *responseWriter) send(p []byte) error {
	rt := w.ctx.core.rt
	_, err := rt.Op(w.ctx, func(tag uint64) error {
		return rt.HTTPStreamWrite(w.stream, p, tag)
	})
	return err
}

// finish ends a streaming body after the handler returned: cleanly, or with
// the handler's error so the reader sees a failed transfer.
func (w *responseWriter) finish(handlerErr error) {
	if w.err != nil {
		// The reader is gone or a write already failed; there is nothing
		// left to deliver.
		return
	}
	rt := w.ctx.core.rt
	_, _ = rt.Op(w.ctx, func(tag uint64) error {
		if handlerErr != nil {
			return rt.HTTPStreamError(w.stream, handlerErr.Error(), tag)
		}
		return rt.HTTPStreamEnd(w.stream, tag)
	})
}

// release frees the stream handle and stops the reader watcher.
func (w *responseWriter) release() {
	if w.watch != nil {
		w.watch()
	}
	if w.stream != 0 {
		_ = w.ctx.core.rt.HTTPStreamRelease(w.stream)
		w.stream = 0
	}
}

func (w *responseWriter) statusCode() int {
	if !w.wrote {
		return http.StatusOK
	}
	return w.status
}

func (w *responseWriter) headers() []abi.Header {
	headers := make([]abi.Header, 0, len(w.header))
	for name, values := range w.header {
		for _, value := range values {
			headers = append(headers, abi.Header{Name: name, Value: value})
		}
	}
	return headers
}
