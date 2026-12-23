package abi

import (
	"context"
	"errors"
)

// Runtime is one `rk_runtime` with its completion queue and pump, as the pure
// Go packages see it. The cgo layer in internal/ffi implements it; the host
// package installs that implementation through the hooks below.
type Runtime interface {
	Close() error
	LiveHandles() int
	RegisterHost(name string, factory ActorHostFactory)
	UnregisterHost(name string)
	Tag() uint64
	Wait(ctx context.Context, submit func(tag uint64) error) (*Completion, error)
	WaitWith(ctx context.Context, tag uint64, submit func(tag uint64) error) (*Completion, error)
	Op(ctx context.Context, submit func(tag uint64) error) (*OpResult, error)
	RegistryOp(ctx context.Context, submit func(tag uint64) error) (*Registry, error)
	LogRecv(tag uint64) error

	ActorFactoryNew(cfg ActorConfig, mask uint64) (uint64, error)
	ActorFactoryRelease(factory uint64) error
	RegistryNew() (uint64, error)
	RegistryRegister(registry uint64, name string, factory uint64) error
	RegistryServe(registry uint64, cfg *ServeConfig, tag uint64) error
	RegistryServeListener(registry uint64, listener ListenerConfig, cfg *ServeConfig, tag uint64) error
	RegistryServerlessRequest(registry uint64, cfg *ServeConfig, method, url string, headers []Header, body []byte, cancel uint64, tag uint64) error
	BodyRead(body uint64, tag uint64) error
	BodyRelease(body uint64) error
	RegistryWaitReady(registry uint64, tag uint64) error
	RegistryShutdown(registry uint64, tag uint64) error
	RegistryHealth(registry uint64, tag uint64) error
	RegistryMetadata(registry uint64) (int, []byte, error)
	RegistryMetrics(registry uint64) ([]byte, error)
	RegistryActiveActorCount(registry uint64) (int, error)
	RegistryRelease(registry uint64) error

	ReplyUnit(reply uint64) error
	ReplyBool(reply uint64, value bool) error
	ReplyBytes(reply uint64, data []byte) error
	ReplyOptionalBytes(reply uint64, data []byte, present bool) error
	ReplyHTTP(reply uint64, status int, headers []Header, body []byte) error
	ReplyHTTPStream(reply uint64, status int, headers []Header) (uint64, error)
	HTTPStreamWrite(stream uint64, data []byte, tag uint64) error
	HTTPStreamEnd(stream uint64, tag uint64) error
	HTTPStreamError(stream uint64, message string, tag uint64) error
	HTTPStreamClosedWatch(stream uint64, tag uint64) error
	HTTPStreamRelease(stream uint64) error
	ReplyQueueSend(reply uint64, completed bool, response []byte, hasResponse bool) error
	ReplyState(reply uint64, deltas []StateDelta) error
	ReplyError(reply uint64, group, code, message, metadataJSON string) error

	ActorID(ctx uint64) (string, error)
	ActorName(ctx uint64) (string, error)
	ActorKeyJSON(ctx uint64) (string, error)
	ActorRegion(ctx uint64) (string, error)
	ActorClientConfigJSON(ctx uint64) (string, error)
	ActorSleep(ctx uint64) error
	ActorDestroy(ctx uint64) error
	ActorStopWithError(ctx uint64, message string) error
	ActorAborted(ctx uint64) (bool, error)
	KeepAwakeBegin(ctx uint64) (uint64, error)
	TaskBegin(ctx uint64) (uint64, error)
	WaitUntilBegin(ctx uint64) (uint64, error)
	RegionEnd(region uint64) error
	Broadcast(ctx uint64, name string, args []byte) error
	SetAlarm(ctx uint64, timestampMs int64) error
	ConnsJSON(ctx uint64) (string, error)
	ConnLookup(ctx uint64, id string) (uint64, error)
	DisconnectConn(ctx uint64, id string, tag uint64) error
	ActorRelease(ctx uint64) error

	CancelIsCancelled(token uint64) (bool, error)
	CancelNew() (uint64, error)
	CancelCancel(token uint64) error
	CancelWatch(token uint64, tag uint64) error
	CancelRelease(token uint64) error

	ConnID(conn uint64) (string, error)
	ConnParams(conn uint64) ([]byte, error)
	ConnIsHibernatable(conn uint64) (bool, error)
	ConnSend(conn uint64, name string, args []byte) error
	ConnDisconnect(conn uint64, reason *string, tag uint64) error
	ConnRelease(conn uint64) error

	SQLExec(ctx uint64, sql string, tag uint64) error
	SQLQuery(ctx uint64, sql string, params []SQLValue, tag uint64) error
	SQLExecute(ctx uint64, sql string, params []SQLValue, tag uint64) error
	SQLRun(ctx uint64, sql string, params []SQLValue, tag uint64) error
	SQLExecuteBatch(ctx uint64, statements []SQLStatement, tag uint64) error
	SQLBeginTransaction(ctx uint64, timeoutMs uint64, name string, tag uint64) error
	SQLTxExec(tx uint64, sql string, tag uint64) error
	SQLTxExecute(tx uint64, sql string, params []SQLValue, tag uint64) error
	SQLTxCommit(tx uint64, tag uint64) error
	SQLTxRollback(tx uint64, tag uint64) error
	SQLTxRelease(tx uint64) error

	ScheduleAfter(ctx uint64, delayMs uint64, action string, args []byte, tag uint64) error
	ScheduleAt(ctx uint64, timestampMs int64, action string, args []byte, tag uint64) error
	ScheduleCancel(ctx uint64, eventID string, tag uint64) error
	ScheduleGet(ctx uint64, eventID string, tag uint64) error
	ScheduleList(ctx uint64, tag uint64) error
	CronSet(ctx uint64, name, expression string, timezone *string, action string, args []byte, maxHistory *int64, tag uint64) error
	CronEvery(ctx uint64, name string, intervalMs int64, action string, args []byte, maxHistory *int64, tag uint64) error
	CronGet(ctx uint64, name string, tag uint64) error
	CronList(ctx uint64, tag uint64) error
	CronDelete(ctx uint64, name string, tag uint64) error
	CronHistory(ctx uint64, name string, limit *int64, tag uint64) error

	WSRecv(ws uint64, tag uint64) error
	WSSend(ws uint64, data []byte, binary bool) error
	WSClose(ws uint64, code *int, reason *string, tag uint64) error
	WSRelease(ws uint64) error
}

// ErrNoHost is returned when a program uses the runtime without linking it.
// Only the host package, which imports cgo, installs an implementation, so
// actor packages and clients stay pure Go.
var ErrNoHost = errors.New("rivetkit: no runtime is linked into this program; import github.com/rivet-dev/rivetkit-go/v3/host in the main package that serves actors")

// Hooks the host package installs from its init function. They stay nil in
// a program that never imports it.
var (
	DefaultRuntime        func() (Runtime, error)
	ConfigureRuntime      func(Options) error
	InitTracing           func(filter string, format TracingFormat) error
	ServerlessModeFromEnv func() bool
)

// Default returns the process runtime, creating it on first use.
func Default() (Runtime, error) {
	if DefaultRuntime == nil {
		return nil, ErrNoHost
	}
	return DefaultRuntime()
}

// Configure sets the options the process runtime is created with.
func Configure(o Options) error {
	if ConfigureRuntime == nil {
		return ErrNoHost
	}
	return ConfigureRuntime(o)
}
