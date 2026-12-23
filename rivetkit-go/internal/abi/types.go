// Package abi holds the Go view of the C ABI: every event, payload and
// configuration type, and the Runtime interface the cgo layer implements. It
// imports no cgo, so packages built on it stay pure Go.
package abi

import "fmt"

// Status is the `rk_status` of a call.
type Status int

const (
	StatusOK Status = iota
	StatusError
	StatusInvalidArg
	StatusInvalidState
	StatusNotFound
	StatusOverloaded
	StatusStaleReply
	StatusClosed
	StatusPoisoned
	StatusPanic
)

func (s Status) String() string {
	switch s {
	case StatusOK:
		return "ok"
	case StatusError:
		return "error"
	case StatusInvalidArg:
		return "invalid argument"
	case StatusInvalidState:
		return "invalid state"
	case StatusNotFound:
		return "not found"
	case StatusOverloaded:
		return "overloaded"
	case StatusStaleReply:
		return "stale reply"
	case StatusClosed:
		return "closed"
	case StatusPoisoned:
		return "runtime poisoned"
	case StatusPanic:
		return "panic"
	}
	return fmt.Sprintf("status %d", int(s))
}

// Error is a structured error from the library, the engine or an actor.
// Group and Code are empty for errors that carry only a status.
type Error struct {
	Status   Status
	Group    string
	Code     string
	Message  string
	Metadata string
}

func (e *Error) Error() string {
	if e.Group != "" {
		return e.Group + "." + e.Code + ": " + e.Message
	}
	if e.Message != "" {
		return e.Message
	}
	return e.Status.String()
}

// EventKind is the `rk_event_kind` of a completion.
type EventKind int

const (
	EvActorStarting          EventKind = 1
	EvOnMigrate              EventKind = 2
	EvCreateState            EventKind = 3
	EvOnCreate               EventKind = 4
	EvCreateVars             EventKind = 5
	EvOnWake                 EventKind = 6
	EvOnBeforeActorStart     EventKind = 7
	EvRun                    EventKind = 8
	EvAction                 EventKind = 9
	EvOnBeforeActionResponse EventKind = 10
	EvOnRequest              EventKind = 11
	EvOnQueueSend            EventKind = 12
	EvOnWebSocket            EventKind = 13
	EvOnBeforeConnect        EventKind = 14
	EvCreateConnState        EventKind = 15
	EvOnConnect              EventKind = 16
	EvOnDisconnectFinal      EventKind = 17
	EvOnBeforeSubscribe      EventKind = 18
	EvSerializeState         EventKind = 19
	EvWorkflowHistory        EventKind = 20
	EvWorkflowReplay         EventKind = 21
	EvOnSleep                EventKind = 22
	EvOnDestroy              EventKind = 23
	EvActorAborted           EventKind = 24
	EvActorEnded             EventKind = 25
	EvOpComplete             EventKind = 26
	EvCancelled              EventKind = 27
	EvRegistry               EventKind = 28
	EvApplicationRequest     EventKind = 29
)

// Callback mask bits for ActorFactoryNew.
const (
	CallbackOnMigrate              uint64 = 1 << 0
	CallbackCreateState            uint64 = 1 << 1
	CallbackOnCreate               uint64 = 1 << 2
	CallbackCreateVars             uint64 = 1 << 3
	CallbackOnWake                 uint64 = 1 << 4
	CallbackOnBeforeActorStart     uint64 = 1 << 5
	CallbackRun                    uint64 = 1 << 6
	CallbackAction                 uint64 = 1 << 7
	CallbackOnBeforeActionResponse uint64 = 1 << 8
	CallbackOnRequest              uint64 = 1 << 9
	CallbackOnQueueSend            uint64 = 1 << 10
	CallbackOnWebSocket            uint64 = 1 << 11
	CallbackOnBeforeConnect        uint64 = 1 << 12
	CallbackCreateConnState        uint64 = 1 << 13
	CallbackOnConnect              uint64 = 1 << 14
	CallbackOnDisconnect           uint64 = 1 << 15
	CallbackOnBeforeSubscribe      uint64 = 1 << 16
	CallbackSerializeState         uint64 = 1 << 17
	CallbackWorkflowHistory        uint64 = 1 << 18
	CallbackWorkflowReplay         uint64 = 1 << 19
	CallbackOnSleep                uint64 = 1 << 20
	CallbackOnDestroy              uint64 = 1 << 21
)

// OpKind is the shape of an op completion's result.
type OpKind int

const (
	OpUnit               OpKind = 0
	OpBool               OpKind = 1
	OpInt                OpKind = 2
	OpBytes              OpKind = 3
	OpOptionalBytes      OpKind = 4
	OpSQLResult          OpKind = 6
	OpSQLResults         OpKind = 7
	OpJSON               OpKind = 8
	OpHandle             OpKind = 9
	OpWSMessage          OpKind = 11
	OpServerlessResponse OpKind = 13
)

// RegistryEvent is the kind of a registry completion.
type RegistryEvent int

const (
	RegistryServeEnded     RegistryEvent = 0
	RegistryListenerEnded  RegistryEvent = 1
	RegistryReady          RegistryEvent = 2
	RegistryShutdownDone   RegistryEvent = 3
	RegistryHealth         RegistryEvent = 4
	RegistryShutdownBudget RegistryEvent = 5
)

// ActorEndReason says why an actor generation ended.
type ActorEndReason int

const (
	ActorEndSleep   ActorEndReason = 0
	ActorEndDestroy ActorEndReason = 1
	ActorEndError   ActorEndReason = 2
	ActorEndPanic   ActorEndReason = 3
)

// SQLKind is the type of a SQL value.
type SQLKind int

const (
	SQLNull    SQLKind = 0
	SQLInteger SQLKind = 1
	SQLFloat   SQLKind = 2
	SQLText    SQLKind = 3
	SQLBlob    SQLKind = 4
)

// SerializeReason says why state is being serialized.
type SerializeReason int

const (
	SerializeSave      SerializeReason = 0
	SerializeInspector SerializeReason = 1
)

// Completion is one event pulled from the queue, with its payload already
// copied into Go memory.
type Completion struct {
	Kind       EventKind
	Status     Status
	UserData   uint64
	Actor      uint64
	Invocation uint64
	Reply      uint64
	Cancel     uint64
	// Err is set when Status is not StatusOK.
	Err *Error
	// Payload is one of the event structs below, or nil.
	Payload any
}

type ActorStarting struct {
	IsNew    bool
	HasInput bool
	Input    []byte
	ActorID  string
	Name     string
	KeyJSON  string
	Region   string
}

type Migrate struct {
	IsNew bool
}

type Create struct {
	HasInput bool
	Input    []byte
}

type Run struct {
	HasWake      bool
	WakeAt       int64
	WakeRevision uint64
}

type Action struct {
	Name              string
	Args              []byte
	Conn              uint64
	HasScheduledFire  bool
	ScheduledFireJSON string
}

type ActionResponse struct {
	Name   string
	Args   []byte
	Output []byte
}

type Header struct {
	Name  string
	Value string
}

type HTTPRequest struct {
	Method  string
	URI     string
	Headers []Header
	Body    []byte
}

type HTTPResponse struct {
	Status  int
	Headers []Header
	Body    []byte
}

type Request struct {
	Request HTTPRequest
}

type QueueSend struct {
	Name       string
	Body       []byte
	Conn       uint64
	Wait       bool
	HasTimeout bool
	TimeoutMs  uint64
	Request    HTTPRequest
}

type WebSocketEvent struct {
	Conn       uint64
	WS         uint64
	HasRequest bool
	Request    HTTPRequest
}

type ConnEvent struct {
	Conn       uint64
	Params     []byte
	HasRequest bool
	Request    HTTPRequest
}

type Subscribe struct {
	Conn      uint64
	EventName string
}

type SerializeState struct {
	Reason SerializeReason
}

type WorkflowReplay struct {
	HasEntryID bool
	EntryID    string
}

type ActorEnded struct {
	Reason ActorEndReason
}

type Registry struct {
	Event       RegistryEvent
	HasInt      bool
	Int         int64
	HasResponse bool
	Response    HTTPResponse
}

type SQLValue struct {
	Kind  SQLKind
	Int   int64
	Float float64
	// Text (UTF-8) or blob bytes, by Kind.
	Bytes []byte
}

type SQLResult struct {
	Columns []string
	// Row-major cells, RowCount * len(Columns) entries.
	Cells              []SQLValue
	RowCount           int
	Changes            int64
	HasLastInsertRowID bool
	LastInsertRowID    int64
}

type WSMessage struct {
	Data        []byte
	Binary      bool
	Closed      bool
	CloseCode   int
	CloseReason string
	// HasMessageIndex is set on hibernatable sockets, where MessageIndex is
	// the gateway's index for this message.
	HasMessageIndex bool
	MessageIndex    uint16
}

type OpResult struct {
	Kind     OpKind
	Flag     bool
	Int      int64
	HasBytes bool
	Bytes    []byte
	JSON     string
	Handle   uint64
	SQL      []SQLResult
	WS       WSMessage
	// Response is the head of an OpServerlessResponse; Handle is its body.
	Response HTTPResponse
}

// ActorConfig mirrors `rk_actor_config`. Timeouts and limits below zero take
// core's defaults; TracingSampler below zero defers to the process sampler.
type ActorConfig struct {
	Name                         *string
	Icon                         *string
	HasDatabase                  bool
	RemoteSQLite                 bool
	HasState                     bool
	CanHibernateWebSocket        bool
	StateSaveIntervalMs          int64
	CreateStateTimeoutMs         int64
	OnCreateTimeoutMs            int64
	CreateVarsTimeoutMs          int64
	CreateConnStateTimeoutMs     int64
	OnBeforeConnectTimeoutMs     int64
	OnConnectTimeoutMs           int64
	OnMigrateTimeoutMs           int64
	OnWakeTimeoutMs              int64
	OnBeforeActorStartTimeoutMs  int64
	ActionTimeoutMs              int64
	OnRequestTimeoutMs           int64
	SleepTimeoutMs               int64
	NoSleep                      bool
	SleepGracePeriodMs           int64
	ConnectionLivenessTimeoutMs  int64
	ConnectionLivenessIntervalMs int64
	MaxQueueSize                 int64
	MaxSchedules                 int64
	MaxQueueMessageSize          int64
	MaxIncomingMessageSize       int64
	MaxOutgoingMessageSize       int64
	WebSocketInboxCapacity       int64
	Actions                      []string
	TracingSampler               float64
}

// DefaultActorConfig returns a config whose every tunable takes core's
// default.
func DefaultActorConfig() ActorConfig {
	return ActorConfig{
		StateSaveIntervalMs:          -1,
		CreateStateTimeoutMs:         -1,
		OnCreateTimeoutMs:            -1,
		CreateVarsTimeoutMs:          -1,
		CreateConnStateTimeoutMs:     -1,
		OnBeforeConnectTimeoutMs:     -1,
		OnConnectTimeoutMs:           -1,
		OnMigrateTimeoutMs:           -1,
		OnWakeTimeoutMs:              -1,
		OnBeforeActorStartTimeoutMs:  -1,
		ActionTimeoutMs:              -1,
		OnRequestTimeoutMs:           -1,
		SleepTimeoutMs:               -1,
		SleepGracePeriodMs:           -1,
		ConnectionLivenessTimeoutMs:  -1,
		ConnectionLivenessIntervalMs: -1,
		MaxQueueSize:                 -1,
		MaxSchedules:                 -1,
		MaxQueueMessageSize:          -1,
		MaxIncomingMessageSize:       -1,
		MaxOutgoingMessageSize:       -1,
		TracingSampler:               -1,
	}
}

// EngineSpawn mirrors `rk_engine_spawn`.
type EngineSpawn int

const (
	EngineSpawnAuto   EngineSpawn = 0
	EngineSpawnNever  EngineSpawn = 1
	EngineSpawnAlways EngineSpawn = 2
)

// Tristate mirrors `rk_tristate`.
type Tristate int

const (
	TristateDefault Tristate = 0
	TristateOff     Tristate = 1
	TristateOn      Tristate = 2
)

// ServeConfig mirrors `rk_serve_config`. A nil *ServeConfig resolves from the
// environment.
type ServeConfig struct {
	Version                      uint32
	Endpoint                     string
	Token                        *string
	Namespace                    string
	PoolName                     string
	EngineBinaryPath             *string
	StartServices                bool
	ServicesBinaryPath           *string
	EngineHost                   *string
	EnginePort                   *uint16
	EngineSpawn                  EngineSpawn
	EngineAutoDownload           bool
	HandleInspectorHTTPInRuntime Tristate
	ServerlessBasePath           *string
	ServerlessPackageVersion     string
	ServerlessClientEndpoint     *string
	ServerlessClientNamespace    *string
	ServerlessClientToken        *string
	ServerlessValidateEndpoint   bool
	ServerlessMaxStartPayload    uint
	ServerlessCacheEnvoy         bool
}

// ListenerConfig mirrors `rk_listener_config`.
type ListenerConfig struct {
	Host      *string
	Port      uint16
	PublicDir *string
}

// StateDeltaKind mirrors `rk_state_delta_kind`.
type StateDeltaKind int

const (
	StateDeltaActorState             StateDeltaKind = 0
	StateDeltaConnHibernation        StateDeltaKind = 1
	StateDeltaConnHibernationRemoved StateDeltaKind = 2
)

type StateDelta struct {
	Kind   StateDeltaKind
	ConnID string
	Bytes  []byte
}

type SQLStatement struct {
	SQL    string
	Params []SQLValue
}

// TracingFormat mirrors `rk_tracing_format`.
type TracingFormat uint32

const (
	TracingFormatText TracingFormat = 0
	TracingFormatJSON TracingFormat = 1
	// TracingFormatHost queues records for Runtime.LogRecv instead of stderr.
	TracingFormatHost TracingFormat = 2
)

// Options configures the process runtime. Zero values take the defaults.
type Options struct {
	// Tokio worker threads; zero lets Tokio pick.
	WorkerThreads int
	// Tokio blocking threads; zero lets Tokio pick.
	MaxBlockingThreads int
	// Completion queue capacity; the library raises anything under 16.
	QueueCapacity int
	// Completions one pump takes per wait.
	Batch int
}

// ActorHost receives every completion addressed to one actor generation.
// Deliver must not block: the pump calls it inline.
type ActorHost interface {
	Deliver(c *Completion)
}

// ActorHostFactory builds the host for a starting actor generation from its
// RK_EV_ACTOR_STARTING completion.
type ActorHostFactory func(c *Completion) ActorHost
