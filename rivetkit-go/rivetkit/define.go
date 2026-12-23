package rivetkit

import (
	"net/http"
	"time"

	"github.com/rivet-dev/rivetkit-go/v3/internal/abi"
)

// ActorDef describes an actor type: how to construct an instance, the hooks
// it implements, the actions it handles, the events it emits and its runtime
// options. Every hook is a func-typed field set from a method expression, so
// a misspelled hook or a wrong signature does not compile:
//
//	var CounterDefinition = rivetkit.Define("counter", rivetkit.ActorDef[*Counter]{
//		New:       NewCounter,
//		OnConnect: (*Counter).OnConnect,
//		Actions: rivetkit.Actions(
//			rivetkit.Action((*Counter).Increment),
//		),
//		Events: rivetkit.Events(NewCountEvent{}),
//	})
//
// It is the Go form of the Rust `Actor` trait implementation.
type ActorDef[A any] struct {
	// New builds the instance for a generation. It runs first on every
	// start, like the Rust `create`, and is required.
	New func(ctx *Context) (A, error)

	// OnCreate runs once, after New, the first time the actor is created.
	OnCreate func(A, *Context) error
	// OnStart runs on every start, after New and OnCreate.
	OnStart func(A, *Context) error
	// Run is a long-running task started after the actor is ready. Its
	// context is cancelled when the actor stops; an error stops the actor.
	Run func(A, *Context) error
	// OnBeforeConnect can reject a connection before it is created.
	OnBeforeConnect func(A, *Context, ConnParams) error
	// OnConnect runs when a connection is established.
	OnConnect func(A, *Context, *Conn) error
	// OnDisconnect runs after a connection is gone.
	OnDisconnect func(A, *Context, *Conn)
	// OnSubscribe can reject a connection's subscription to the named event.
	OnSubscribe func(A, *Context, *Conn, string) error
	// OnRequest answers raw HTTP requests. The writer buffers the body until
	// the hook returns or calls Flush, after which it streams.
	OnRequest func(A, *Context, http.ResponseWriter, *http.Request)
	// OnWebSocket receives raw websocket connections. The hook sets up
	// readers and writers and returns; the socket outlives it.
	OnWebSocket func(A, *Context, *WebSocket, *http.Request) error
	// OnSleep runs before the actor sleeps.
	OnSleep func(A, *Context) error
	// OnDestroy runs before the actor is destroyed.
	OnDestroy func(A, *Context) error

	// Actions lists the methods clients can call, built with Action.
	Actions []Binding[A]
	// Events lists the events the actor emits, for the inspector. Emit and
	// Send work for any Event whether or not it is listed here.
	Events []Event
	// Options tunes the runtime; the zero value takes the defaults.
	Options ActorOptions
}

// ActorOptions mirrors the Rust `ActorConfig`. Zero durations and counts
// take the runtime's defaults.
type ActorOptions struct {
	// Icon shown in the inspector.
	Icon string
	// RemoteSQLite routes SQLite through the engine instead of a local
	// database.
	RemoteSQLite bool
	// CanHibernateWebSocket lets websocket connections survive sleep.
	CanHibernateWebSocket bool
	// NoSleep keeps the actor awake until it is destroyed.
	NoSleep bool

	CreateTimeout              time.Duration
	StartTimeout               time.Duration
	BeforeConnectTimeout       time.Duration
	ConnectTimeout             time.Duration
	ActionTimeout              time.Duration
	RequestTimeout             time.Duration
	SleepTimeout               time.Duration
	SleepGracePeriod           time.Duration
	ConnectionLivenessTimeout  time.Duration
	ConnectionLivenessInterval time.Duration

	MaxSchedules           int
	MaxIncomingMessageSize int
	MaxOutgoingMessageSize int
	// WebSocketInboxCapacity bounds frames buffered per websocket before
	// ReadMessage drains them; zero means 1024.
	WebSocketInboxCapacity int
	// TracingSampler is the per-actor trace sampling rate; nil defers to
	// the process sampler.
	TracingSampler *float64
}

func ms(d time.Duration) int64 {
	if d <= 0 {
		return -1
	}
	return d.Milliseconds()
}

func count(n int) int64 {
	if n <= 0 {
		return -1
	}
	return int64(n)
}

// Def is a defined actor: its wire name tied to its Go type, hooks, actions
// and events. Pass it to NewRegistry to serve it and to the client package to
// address it; the type parameter is what makes client calls type-check
// against the actor's methods.
type Def[A any] struct {
	name     string
	def      ActorDef[A]
	bindings map[string]Binding[A]
	actions  []string
	events   []string
}

// Define validates an actor definition and names it. It panics on a definition
// that cannot be served: a missing New, an empty name, or two actions or two
// events with the same wire name. Defs are package-level values, so these
// surface when the program starts.
func Define[A any](name string, def ActorDef[A]) Def[A] {
	if name == "" {
		panic("rivetkit: Define: actor name is empty")
	}
	if def.New == nil {
		panic("rivetkit: Define(" + name + "): New is required")
	}
	d := Def[A]{name: name, def: def, bindings: make(map[string]Binding[A], len(def.Actions))}
	for _, b := range def.Actions {
		if _, dup := d.bindings[b.name]; dup {
			panic("rivetkit: Define(" + name + "): two actions have the wire name " + b.name)
		}
		d.bindings[b.name] = b
		d.actions = append(d.actions, b.name)
	}
	seen := make(map[string]bool, len(def.Events))
	for _, e := range def.Events {
		if e == nil {
			panic("rivetkit: Define(" + name + "): nil event")
		}
		eventName := e.EventName()
		if seen[eventName] {
			panic("rivetkit: Define(" + name + "): two events have the wire name " + eventName)
		}
		seen[eventName] = true
		d.events = append(d.events, eventName)
	}
	return d
}

// Name is the actor's wire name.
func (d Def[A]) Name() string { return d.name }

// ActionNames lists the actions' wire names in definition order.
func (d Def[A]) ActionNames() []string { return append([]string(nil), d.actions...) }

// EventNames lists the declared events' wire names in definition order.
func (d Def[A]) EventNames() []string { return append([]string(nil), d.events...) }

// Definition is any Def, as a registry stores it.
type Definition interface {
	// Name is the actor's wire name.
	Name() string
	// ActionNames lists the actions' wire names in definition order.
	ActionNames() []string
	// EventNames lists the declared events' wire names in definition order.
	EventNames() []string
	register(r *Registry)
}

func (d Def[A]) register(r *Registry) {
	def := d
	r.add(registeredActor{
		name:   d.name,
		config: d.actorConfig(),
		mask:   d.callbackMask(),
		host: func(rt abi.Runtime) abi.ActorHostFactory {
			return newActorHostFactory(rt, &def)
		},
	})
}

// callbackMask tells core which hooks the definition implements, so a hook
// left nil costs nothing and takes core's default.
func (d Def[A]) callbackMask() uint64 {
	def := d.def
	mask := uint64(0)
	if def.OnCreate != nil {
		mask |= abi.CallbackOnCreate
	}
	if def.OnStart != nil {
		mask |= abi.CallbackOnWake
	}
	if def.Run != nil {
		mask |= abi.CallbackRun
	}
	if len(def.Actions) > 0 {
		mask |= abi.CallbackAction
	}
	if def.OnRequest != nil {
		mask |= abi.CallbackOnRequest
	}
	if def.OnWebSocket != nil {
		mask |= abi.CallbackOnWebSocket
	}
	if def.OnBeforeConnect != nil {
		mask |= abi.CallbackOnBeforeConnect
	}
	if def.OnConnect != nil {
		mask |= abi.CallbackOnConnect
	}
	if def.OnDisconnect != nil {
		mask |= abi.CallbackOnDisconnect
	}
	if def.OnSubscribe != nil {
		mask |= abi.CallbackOnBeforeSubscribe
	}
	if def.OnSleep != nil {
		mask |= abi.CallbackOnSleep
	}
	if def.OnDestroy != nil {
		mask |= abi.CallbackOnDestroy
	}
	return mask
}

func (d Def[A]) actorConfig() abi.ActorConfig {
	o := d.def.Options
	cfg := abi.DefaultActorConfig()
	cfg.HasDatabase = true
	if o.Icon != "" {
		icon := o.Icon
		cfg.Icon = &icon
	}
	cfg.RemoteSQLite = o.RemoteSQLite
	cfg.CanHibernateWebSocket = o.CanHibernateWebSocket
	cfg.NoSleep = o.NoSleep
	cfg.OnCreateTimeoutMs = ms(o.CreateTimeout)
	cfg.OnWakeTimeoutMs = ms(o.StartTimeout)
	cfg.OnBeforeConnectTimeoutMs = ms(o.BeforeConnectTimeout)
	cfg.OnConnectTimeoutMs = ms(o.ConnectTimeout)
	cfg.ActionTimeoutMs = ms(o.ActionTimeout)
	cfg.OnRequestTimeoutMs = ms(o.RequestTimeout)
	cfg.SleepTimeoutMs = ms(o.SleepTimeout)
	cfg.SleepGracePeriodMs = ms(o.SleepGracePeriod)
	cfg.ConnectionLivenessTimeoutMs = ms(o.ConnectionLivenessTimeout)
	cfg.ConnectionLivenessIntervalMs = ms(o.ConnectionLivenessInterval)
	cfg.MaxSchedules = count(o.MaxSchedules)
	cfg.MaxIncomingMessageSize = count(o.MaxIncomingMessageSize)
	cfg.MaxOutgoingMessageSize = count(o.MaxOutgoingMessageSize)
	if o.WebSocketInboxCapacity > 0 {
		cfg.WebSocketInboxCapacity = int64(o.WebSocketInboxCapacity)
	}
	if o.TracingSampler != nil {
		cfg.TracingSampler = *o.TracingSampler
	}
	cfg.Actions = append([]string(nil), d.actions...)
	return cfg
}
