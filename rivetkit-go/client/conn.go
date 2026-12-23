package client

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"slices"
	"sync"
	"sync/atomic"
	"time"

	"github.com/coder/websocket"
)

// Status is a connection's state.
type Status int

const (
	StatusIdle Status = iota
	StatusConnecting
	StatusConnected
	StatusDisconnected
)

func (s Status) String() string {
	switch s {
	case StatusIdle:
		return "idle"
	case StatusConnecting:
		return "connecting"
	case StatusConnected:
		return "connected"
	case StatusDisconnected:
		return "disconnected"
	}
	return fmt.Sprintf("status %d", int(s))
}

// Event callbacks and status callbacks run in order on one goroutine per
// connection. The queue is bounded; a callback that never returns eventually
// drops events with a warning.
const eventQueueCapacity = 1024

const (
	reconnectInitialDelay = time.Second
	reconnectMaxDelay     = 30 * time.Second
)

// ErrConnectionClosed is returned by calls on a connection that was
// disconnected before they were answered.
var ErrConnectionClosed = errors.New("client: connection closed")

type rpcResult struct {
	output rawValue
	err    error
}

type subscription struct {
	id uint64
	fn func(RawEvent)
}

// Conn is a stateful connection to one actor, without a Go type: calls share
// it and events arrive on it. It is the Go form of the Rust
// ActorConnection: it connects in the background, reconnects with backoff
// until Disconnect, replays subscriptions after a reconnect, and queues
// calls made before the first connection. Call it with CallRaw and subscribe
// with OnRaw.
type Conn struct {
	rm     *remoteManager
	codec  codec
	query  actorQuery
	params any

	// ctx ends when Disconnect or Close is called or the client closes.
	ctx    context.Context
	cancel context.CancelFunc
	done   chan struct{}

	mu            sync.Mutex
	status        Status
	statusFns     []func(Status)
	disconnecting bool
	ws            *websocket.Conn
	// ready is set once the socket delivered Init; before that, messages
	// are queued rather than written.
	ready     bool
	pending   [][]byte
	actorID   string
	connID    string
	connToken string
	nextRPC   uint64
	inflight  map[uint64]chan rpcResult
	subs      map[string][]subscription
	nextSub   uint64

	events  chan func()
	dropped atomic.Uint64
}

func newConn(parent context.Context, rm *remoteManager, c codec, query actorQuery, params any) *Conn {
	ctx, cancel := context.WithCancel(parent)
	conn := &Conn{
		rm:       rm,
		codec:    c,
		query:    query,
		params:   params,
		ctx:      ctx,
		cancel:   cancel,
		done:     make(chan struct{}),
		inflight: make(map[uint64]chan rpcResult),
		subs:     make(map[string][]subscription),
		events:   make(chan func(), eventQueueCapacity),
	}
	go conn.deliverEvents()
	go conn.run()
	return conn
}

func (c *Conn) deliverEvents() {
	for {
		select {
		case fn := <-c.events:
			fn()
		case <-c.done:
			// Deliver what was queued before the loop ended, such as the
			// final status change, then stop.
			for {
				select {
				case fn := <-c.events:
					fn()
				default:
					return
				}
			}
		}
	}
}

func (c *Conn) enqueue(fn func()) {
	select {
	case c.events <- fn:
	default:
		if c.dropped.Add(1) == 1 {
			slog.Warn("client: connection event queue is full; dropping events until callbacks catch up", "capacity", eventQueueCapacity)
		}
	}
}

// run is the keepalive loop: connect, serve the socket until it ends, and
// reconnect with backoff until the connection is disconnected.
func (c *Conn) run() {
	defer close(c.done)
	for {
		delay := reconnectInitialDelay
		for {
			opened := c.tryConnect()
			if c.isDisconnecting() {
				return
			}
			if opened {
				// A connection that opened and then dropped reconnects at once.
				break
			}
			timer := time.NewTimer(delay)
			select {
			case <-timer.C:
			case <-c.ctx.Done():
				timer.Stop()
				return
			}
			if delay *= 2; delay > reconnectMaxDelay {
				delay = reconnectMaxDelay
			}
		}
	}
}

func (c *Conn) isDisconnecting() bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.disconnecting
}

// tryConnect opens one socket and serves it until it closes. It reports
// whether the connection reached the Init message.
func (c *Conn) tryConnect() bool {
	c.setStatus(StatusConnecting)
	c.mu.Lock()
	connID, connToken := c.connID, c.connToken
	c.mu.Unlock()

	target, err := c.rm.gatewayTarget(c.ctx, c.query)
	if err != nil {
		slog.Debug("client: resolve actor for connection failed", "error", err)
		c.setStatus(StatusDisconnected)
		return false
	}
	ws, err := c.rm.openWebSocket(c.ctx, target, c.codec.encoding(), c.params, connID, connToken)
	if err != nil {
		slog.Debug("client: websocket connect failed", "error", err)
		c.setStatus(StatusDisconnected)
		return false
	}
	c.mu.Lock()
	if c.disconnecting {
		c.mu.Unlock()
		_ = ws.Close(websocket.StatusNormalClosure, "disconnected")
		return false
	}
	c.ws = ws
	c.mu.Unlock()

	opened := false
	for {
		_, data, err := ws.Read(c.ctx)
		if err != nil {
			slog.Debug("client: websocket read ended", "error", err)
			break
		}
		body, err := decodeEnvelope(c.codec, data)
		if err != nil {
			slog.Debug("client: dropping undecodable message", "error", err)
			continue
		}
		if body.Tag == "Init" {
			opened = true
		}
		c.onMessage(body)
	}

	c.mu.Lock()
	if c.ws == ws {
		c.ws = nil
		c.ready = false
	}
	c.mu.Unlock()
	_ = ws.Close(websocket.StatusNormalClosure, "")
	c.setStatus(StatusDisconnected)
	return opened
}

func (c *Conn) onMessage(body envelopeBody) {
	switch body.Tag {
	case "Init":
		var init initMessage
		if err := c.codec.unmarshal(body.Val, &init); err != nil {
			slog.Debug("client: bad init message", "error", err)
			return
		}
		c.handleOpen(init)
	case "ActionResponse":
		var resp actionResponse
		if err := c.codec.unmarshal(body.Val, &resp); err != nil {
			slog.Debug("client: bad action response", "error", err)
			return
		}
		c.finishRPC(uint64(resp.ID), rpcResult{output: resp.Output})
	case "Event":
		var ev eventMessage
		if err := c.codec.unmarshal(body.Val, &ev); err != nil {
			slog.Debug("client: bad event message", "error", err)
			return
		}
		c.dispatchEvent(ev)
	case "Error":
		var msg errorMessage
		if err := c.codec.unmarshal(body.Val, &msg); err != nil {
			slog.Debug("client: bad error message", "error", err)
			return
		}
		if msg.ActionID != nil {
			c.finishRPC(uint64(*msg.ActionID), rpcResult{err: errorFromMessage(c.codec, msg)})
			return
		}
		slog.Debug("client: connection error", "group", msg.Group, "code", msg.Code, "message", msg.Message)
	default:
		slog.Debug("client: unknown connection message", "tag", body.Tag)
	}
}

// handleOpen records the connection identity for reconnects, replays every
// subscription and flushes the calls queued while disconnected.
func (c *Conn) handleOpen(init initMessage) {
	c.mu.Lock()
	c.ready = true
	c.actorID = init.ActorID
	c.connID = init.ConnectionID
	if init.ConnectionToken != nil {
		c.connToken = *init.ConnectionToken
	}
	names := make([]string, 0, len(c.subs))
	for name := range c.subs {
		names = append(names, name)
	}
	pending := c.pending
	c.pending = nil
	c.mu.Unlock()

	c.setStatus(StatusConnected)
	for _, name := range names {
		c.sendSubscription(name, true)
	}
	for _, msg := range pending {
		c.send(msg, false)
	}
}

func (c *Conn) finishRPC(id uint64, result rpcResult) {
	c.mu.Lock()
	ch, ok := c.inflight[id]
	if ok {
		delete(c.inflight, id)
	}
	c.mu.Unlock()
	if !ok {
		slog.Debug("client: response for an unknown call", "id", id)
		return
	}
	ch <- result
}

func (c *Conn) dispatchEvent(ev eventMessage) {
	c.mu.Lock()
	subs := slices.Clone(c.subs[ev.Name])
	c.mu.Unlock()
	if len(subs) == 0 {
		return
	}
	event := RawEvent{Name: ev.Name, codec: c.codec, args: eventArgs(c.codec, ev.Args)}
	for _, sub := range subs {
		fn := sub.fn
		c.enqueue(func() { fn(event) })
	}
}

func (c *Conn) setStatus(status Status) {
	c.mu.Lock()
	if c.status == status {
		c.mu.Unlock()
		return
	}
	c.status = status
	fns := slices.Clone(c.statusFns)
	c.mu.Unlock()
	for _, fn := range fns {
		fn := fn
		c.enqueue(func() { fn(status) })
	}
}

// send writes an encoded message to the socket, or queues it until the next
// connection when there is none. Ephemeral messages, such as subscription
// requests, are dropped instead of queued because handleOpen rebuilds them.
func (c *Conn) send(msg []byte, ephemeral bool) {
	c.mu.Lock()
	ws := c.ws
	if ws == nil || !c.ready {
		if !ephemeral && !c.disconnecting {
			c.pending = append(c.pending, msg)
		}
		c.mu.Unlock()
		return
	}
	c.mu.Unlock()
	kind := websocket.MessageBinary
	if c.codec.encoding() == EncodingJSON {
		kind = websocket.MessageText
	}
	if err := ws.Write(c.ctx, kind, msg); err != nil {
		slog.Debug("client: websocket write failed", "error", err)
		if !ephemeral {
			c.mu.Lock()
			if !c.disconnecting {
				c.pending = append(c.pending, msg)
			}
			c.mu.Unlock()
		}
	}
}

func (c *Conn) sendSubscription(name string, subscribe bool) {
	msg, err := encodeEnvelope(c.codec, "SubscriptionRequest", subscriptionRequest{EventName: name, Subscribe: subscribe})
	if err != nil {
		slog.Debug("client: encode subscription request", "error", err)
		return
	}
	c.send(msg, true)
}

// Action calls an action over the connection with the given argument list
// and returns the result in its wire encoding. CallRaw and Call are the typed
// forms.
func (c *Conn) Action(ctx context.Context, name string, args []any) (RawResult, error) {
	if args == nil {
		args = []any{}
	}
	c.mu.Lock()
	if c.disconnecting {
		c.mu.Unlock()
		return RawResult{}, ErrConnectionClosed
	}
	id := c.nextRPC
	c.nextRPC++
	ch := make(chan rpcResult, 1)
	c.inflight[id] = ch
	c.mu.Unlock()

	msg, err := encodeEnvelope(c.codec, "ActionRequest", actionRequest{ID: id, Name: name, Args: args})
	if err != nil {
		c.dropRPC(id)
		return RawResult{}, fmt.Errorf("client: encode %s arguments: %w", name, err)
	}
	c.send(msg, false)

	select {
	case result := <-ch:
		if result.err != nil {
			return RawResult{}, result.err
		}
		return RawResult{codec: c.codec, data: result.output}, nil
	case <-ctx.Done():
		c.dropRPC(id)
		return RawResult{}, ctx.Err()
	case <-c.ctx.Done():
		c.dropRPC(id)
		return RawResult{}, ErrConnectionClosed
	}
}

func (c *Conn) dropRPC(id uint64) {
	c.mu.Lock()
	delete(c.inflight, id)
	c.mu.Unlock()
}

// Subscription is an active event subscription on a connection.
type Subscription struct {
	conn *Conn
	name string
	id   uint64
	once sync.Once
}

// Unsubscribe stops delivery. The connection tells the actor once the last
// subscription to the event is gone.
func (s *Subscription) Unsubscribe(ctx context.Context) error {
	s.once.Do(func() {
		s.conn.removeSubscription(s.name, s.id)
	})
	return nil
}

// Subscribe registers fn for every delivery of the named event. The request
// reaches the actor on the current connection, or on the next one, and is
// replayed after every reconnect. On and OnRaw are the typed forms.
func (c *Conn) Subscribe(ctx context.Context, name string, fn func(RawEvent)) (*Subscription, error) {
	c.mu.Lock()
	if c.disconnecting {
		c.mu.Unlock()
		return nil, ErrConnectionClosed
	}
	id := c.nextSub
	c.nextSub++
	first := len(c.subs[name]) == 0
	c.subs[name] = append(c.subs[name], subscription{id: id, fn: fn})
	c.mu.Unlock()
	if first {
		c.sendSubscription(name, true)
	}
	return &Subscription{conn: c, name: name, id: id}, nil
}

func (c *Conn) removeSubscription(name string, id uint64) {
	c.mu.Lock()
	subs := c.subs[name]
	kept := subs[:0]
	for _, sub := range subs {
		if sub.id != id {
			kept = append(kept, sub)
		}
	}
	last := len(kept) == 0 && len(subs) > 0
	if len(kept) == 0 {
		delete(c.subs, name)
	} else {
		c.subs[name] = kept
	}
	disconnecting := c.disconnecting
	c.mu.Unlock()
	if last && !disconnecting {
		c.sendSubscription(name, false)
	}
}

// OnStatusChange registers fn for every status change.
func (c *Conn) OnStatusChange(ctx context.Context, fn func(Status)) error {
	c.mu.Lock()
	c.statusFns = append(c.statusFns, fn)
	c.mu.Unlock()
	return nil
}

// Status returns the connection's current status.
func (c *Conn) Status() Status {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.status
}

// ActorID is the id of the actor the connection reached, known once the
// status has been Connected.
func (c *Conn) ActorID() string {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.actorID
}

// Disconnect closes the connection, stops reconnecting and waits for the
// connection loop to end or ctx to expire. Calls still in flight fail with
// ErrConnectionClosed.
func (c *Conn) Disconnect(ctx context.Context) error {
	c.mu.Lock()
	if c.disconnecting {
		c.mu.Unlock()
		return c.waitDone(ctx)
	}
	c.disconnecting = true
	ws := c.ws
	c.ws = nil
	c.ready = false
	c.pending = nil
	inflight := c.inflight
	c.inflight = make(map[uint64]chan rpcResult)
	c.subs = make(map[string][]subscription)
	c.mu.Unlock()

	c.setStatus(StatusDisconnected)
	if ws != nil {
		_ = ws.Close(websocket.StatusNormalClosure, "disconnected")
	}
	c.cancel()
	for _, ch := range inflight {
		ch <- rpcResult{err: ErrConnectionClosed}
	}
	return c.waitDone(ctx)
}

func (c *Conn) waitDone(ctx context.Context) error {
	select {
	case <-c.done:
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}

// Close is Disconnect with a bounded wait, so a connection can be an
// io.Closer.
func (c *Conn) Close() error {
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	return c.Disconnect(ctx)
}
