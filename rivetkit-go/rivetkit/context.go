package rivetkit

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"sync"
	"time"

	"github.com/rivet-dev/rivetkit-go/v3/internal/abi"
)

// ErrActorStopped is returned by operations on an actor whose generation has
// ended.
var ErrActorStopped = errors.New("rivetkit: actor stopped")

// actorCore is the per-generation state every Context and Conn shares. It is
// not generic so the public types stay simple.
type actorCore struct {
	rt       abi.Runtime
	handle   uint64
	id       string
	name     string
	region   string
	key      []string
	isNew    bool
	input    []byte
	hasInput bool

	abortOnce sync.Once
	aborted   chan struct{}

	mu     sync.Mutex
	closed bool
}

func (c *actorCore) abort() {
	c.abortOnce.Do(func() { close(c.aborted) })
}

func (c *actorCore) isClosed() bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.closed
}

// Context is the actor context every hook and action receives, the Go form of
// the Rust `Ctx<A>`. It is a context.Context: for actions and HTTP requests
// its Done channel fires when the runtime cancels the call (timeout or
// shutdown), and for Run when the actor stops. Lifecycle hooks have no
// cancellation beyond their budget. The actor-wide abort signal is Aborted,
// kept separate so cleanup hooks can still use the database after it fires.
type Context struct {
	context.Context
	// cancelRequest cancels the request-scoped context of an HTTP handler
	// once the response reader went away; nil outside OnRequest.
	cancelRequest context.CancelFunc
	core          *actorCore
	handle        uint64
	conn          *Conn
	request       *http.Request

	ownedMu sync.Mutex
	owned   []uint64
}

// own registers a handle to release when the hook that created this context
// returns.
func (c *Context) own(handle uint64) {
	c.ownedMu.Lock()
	c.owned = append(c.owned, handle)
	c.ownedMu.Unlock()
}

func (c *Context) releaseOwned() {
	c.ownedMu.Lock()
	owned := c.owned
	c.owned = nil
	c.ownedMu.Unlock()
	for _, handle := range owned {
		_ = c.core.rt.ConnRelease(handle)
	}
}

// ContextFrom returns the actor Context carried by a request context, or
// nil. Requests handed to OnRequest and OnWebSocket carry one, so handlers
// mounted behind a router can reach the actor.
func ContextFrom(ctx context.Context) *Context {
	c, _ := ctx.Value(contextKey{}).(*Context)
	return c
}

type contextKey struct{}

// ActorID is the actor's id.
func (c *Context) ActorID() string { return c.core.id }

// Name is the actor's wire name.
func (c *Context) Name() string { return c.core.name }

// Key is the actor's key.
func (c *Context) Key() []string { return append([]string(nil), c.core.key...) }

// Region is the region the actor runs in.
func (c *Context) Region() string { return c.core.region }

// IsNew reports whether this generation created the actor.
func (c *Context) IsNew() bool { return c.core.isNew }

// HasInput reports whether the actor was created with input.
func (c *Context) HasInput() bool { return c.core.hasInput }

// Input decodes the creation input into v.
func (c *Context) Input(v any) error {
	if !c.core.hasInput {
		return errors.New("rivetkit: actor was created without input")
	}
	return Decode(c.core.input, v)
}

// Conn is the connection the current action or hook belongs to, or nil for
// a stateless call, a scheduled action or a lifecycle hook. It is the Rust
// `Ctx::conn`.
func (c *Context) Conn() *Conn { return c.conn }

// Request is the HTTP request the current call belongs to, or nil.
func (c *Context) Request() *http.Request { return c.request }

// Aborted is closed when the actor's abort signal fires: work that is still
// running should stop. It fires before OnSleep and OnDestroy, which can
// still use the database.
func (c *Context) Aborted() <-chan struct{} { return c.core.aborted }

// Sleep asks the runtime to put the actor to sleep once it is idle.
func (c *Context) Sleep() error { return c.core.rt.ActorSleep(c.handle) }

// Destroy asks the runtime to destroy the actor.
func (c *Context) Destroy() error { return c.core.rt.ActorDestroy(c.handle) }

// StopWithError stops the actor with an error.
func (c *Context) StopWithError(message string) error {
	return c.core.rt.ActorStopWithError(c.handle, message)
}

// Emit broadcasts an event to every connection. The event's wire name comes
// from the payload type.
func (c *Context) Emit(event Event) error {
	return c.Broadcast(event.EventName(), event)
}

// Broadcast sends a value as the named event to every connection, for events
// whose payload type is not an Event, such as one defined in another
// language.
func (c *Context) Broadcast(name string, value any) error {
	data, err := Encode(value)
	if err != nil {
		return err
	}
	return c.core.rt.Broadcast(c.handle, name, data)
}

// SetAlarm schedules the actor's alarm. See ClearAlarm.
func (c *Context) SetAlarm(at time.Time) error {
	return c.core.rt.SetAlarm(c.handle, at.UnixMilli())
}

// ClearAlarm clears the actor's alarm.
func (c *Context) ClearAlarm() error {
	return c.core.rt.SetAlarm(c.handle, -1)
}

// KeepAwake holds the actor awake until the returned function is called,
// like the Rust `keep_awake_region`.
func (c *Context) KeepAwake() (release func(), err error) {
	region, err := c.core.rt.KeepAwakeBegin(c.handle)
	if err != nil {
		return nil, err
	}
	var once sync.Once
	return func() {
		once.Do(func() { _ = c.core.rt.RegionEnd(region) })
	}, nil
}

// Go runs fn in a goroutine the runtime waits for at shutdown, like the Rust
// `register_task`. The context it receives is cancelled when the actor
// aborts.
func (c *Context) Go(fn func(ctx context.Context)) error {
	region, err := c.core.rt.TaskBegin(c.handle)
	if err != nil {
		return err
	}
	c.spawn(region, fn)
	return nil
}

// WaitUntil runs fn in a goroutine that the actor waits for before sleeping.
func (c *Context) WaitUntil(fn func(ctx context.Context)) error {
	region, err := c.core.rt.WaitUntilBegin(c.handle)
	if err != nil {
		return err
	}
	c.spawn(region, fn)
	return nil
}

func (c *Context) spawn(region uint64, fn func(ctx context.Context)) {
	ctx, cancel := context.WithCancel(context.Background())
	go func() {
		select {
		case <-c.core.aborted:
			cancel()
		case <-ctx.Done():
		}
	}()
	go func() {
		defer cancel()
		defer func() {
			_ = c.core.rt.RegionEnd(region)
		}()
		fn(ctx)
	}()
}

type connInfo struct {
	ID             string `json:"id"`
	IsHibernatable bool   `json:"isHibernatable"`
}

// Conns lists the actor's live connections. The returned values are valid
// until the current hook returns.
func (c *Context) Conns() ([]*Conn, error) {
	text, err := c.core.rt.ConnsJSON(c.handle)
	if err != nil {
		return nil, err
	}
	var infos []connInfo
	if err := json.Unmarshal([]byte(text), &infos); err != nil {
		return nil, err
	}
	conns := make([]*Conn, 0, len(infos))
	for _, info := range infos {
		handle, err := c.core.rt.ConnLookup(c.handle, info.ID)
		if err != nil {
			// The connection closed between the listing and the lookup.
			continue
		}
		c.own(handle)
		conns = append(conns, &Conn{core: c.core, handle: handle, id: info.ID, hibernatable: info.IsHibernatable})
	}
	return conns, nil
}

// DisconnectConn closes the transport of the connection with `id` and drops
// it from Conns without running OnDisconnect, like the Rust
// `Ctx::disconnect_conn`. Use Conn.Disconnect for a disconnect the actor's
// hooks observe.
func (c *Context) DisconnectConn(ctx context.Context, id string) error {
	_, err := c.core.rt.Op(ctx, func(tag uint64) error {
		return c.core.rt.DisconnectConn(c.handle, id, tag)
	})
	return err
}

// DisconnectConns disconnects every connection the predicate selects. It
// mirrors the Rust `Ctx::disconnect_conns`: connections are listed once, the
// predicate runs on each, and the selected ones are disconnected in order.
// Like DisconnectConn, this closes the transport and drops the connection
// without running OnDisconnect; use Conn.Disconnect for a disconnect the
// actor's hooks observe. Core ignores a connection that already closed, so a
// race between the listing and the disconnect is not an error.
func (c *Context) DisconnectConns(ctx context.Context, pred func(conn *Conn) bool) error {
	conns, err := c.Conns()
	if err != nil {
		return err
	}
	for _, conn := range conns {
		if !pred(conn) {
			continue
		}
		if err := c.DisconnectConn(ctx, conn.ID()); err != nil {
			return err
		}
	}
	return nil
}

// ClientConfig is how an actor reaches other actors in its own engine: the
// endpoint, namespace, pool and token the runtime serves under. The client
// package's FromActor builds a client from it, which is the Rust
// `Ctx::client`.
type ClientConfig struct {
	Endpoint  string
	Namespace string
	Pool      string
	// Token is empty when the engine needs none.
	Token string
}

// ClientConfig returns the configuration a client needs to reach other
// actors from inside this one.
func (c *Context) ClientConfig() (ClientConfig, error) {
	text, err := c.core.rt.ActorClientConfigJSON(c.handle)
	if err != nil {
		return ClientConfig{}, err
	}
	var raw struct {
		Endpoint  string  `json:"endpoint"`
		Namespace string  `json:"namespace"`
		PoolName  string  `json:"poolName"`
		Token     *string `json:"token"`
	}
	if err := json.Unmarshal([]byte(text), &raw); err != nil {
		return ClientConfig{}, fmt.Errorf("rivetkit: actor client config: %w", err)
	}
	cfg := ClientConfig{Endpoint: raw.Endpoint, Namespace: raw.Namespace, Pool: raw.PoolName}
	if raw.Token != nil {
		cfg.Token = *raw.Token
	}
	return cfg, nil
}

// ConnParams are the parameters a client sent when connecting.
type ConnParams struct {
	raw []byte
}

// Raw is the CBOR encoding of the parameters.
func (p ConnParams) Raw() []byte { return p.raw }

// Decode unmarshals the parameters into v. Empty parameters leave v as is.
func (p ConnParams) Decode(v any) error {
	if len(p.raw) == 0 {
		return nil
	}
	return Decode(p.raw, v)
}

// Conn is one client connection to the actor, the Rust `ConnCtx`. A Conn
// handed to a hook or returned by Context.Conns is valid until that hook
// returns; keep its ID and look it up again through Context.Conns to reach
// it later.
type Conn struct {
	core         *actorCore
	handle       uint64
	id           string
	params       []byte
	hibernatable bool
}

// newConn wraps a connection handle the runtime handed over and makes the
// hook context release it when the hook returns.
func newConn(ctx *Context, handle uint64, params []byte) *Conn {
	ctx.own(handle)
	id, _ := ctx.core.rt.ConnID(handle)
	hibernatable, _ := ctx.core.rt.ConnIsHibernatable(handle)
	return &Conn{core: ctx.core, handle: handle, id: id, params: params, hibernatable: hibernatable}
}

// ID is the connection id.
func (c *Conn) ID() string { return c.id }

// IsHibernatable reports whether the connection survives actor sleep.
func (c *Conn) IsHibernatable() bool { return c.hibernatable }

// Params are the connection parameters.
func (c *Conn) Params() ConnParams {
	if c.params == nil {
		if raw, err := c.core.rt.ConnParams(c.handle); err == nil {
			c.params = raw
		}
	}
	return ConnParams{raw: c.params}
}

// Send delivers an event to this connection only.
func (c *Conn) Send(event Event) error {
	return c.SendNamed(event.EventName(), event)
}

// SendNamed delivers a value as the named event to this connection, for
// events whose payload type is not an Event.
func (c *Conn) SendNamed(name string, value any) error {
	data, err := Encode(value)
	if err != nil {
		return err
	}
	return c.core.rt.ConnSend(c.handle, name, data)
}

// Disconnect closes the connection with an optional reason.
func (c *Conn) Disconnect(ctx context.Context, reason string) error {
	var reasonPtr *string
	if reason != "" {
		reasonPtr = &reason
	}
	_, err := c.core.rt.Op(ctx, func(tag uint64) error {
		return c.core.rt.ConnDisconnect(c.handle, reasonPtr, tag)
	})
	return err
}
