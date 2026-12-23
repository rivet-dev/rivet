// Code generated from internal/abi; the cgo layer keeps the ABI names it
// always used. Types and constants live in internal/abi so that packages
// above this one need no cgo.

package ffi

import "github.com/rivet-dev/rivetkit-go/v3/internal/abi"

type (
	Status           = abi.Status
	Error            = abi.Error
	EventKind        = abi.EventKind
	OpKind           = abi.OpKind
	RegistryEvent    = abi.RegistryEvent
	ActorEndReason   = abi.ActorEndReason
	SQLKind          = abi.SQLKind
	SerializeReason  = abi.SerializeReason
	Completion       = abi.Completion
	ActorStarting    = abi.ActorStarting
	Migrate          = abi.Migrate
	Create           = abi.Create
	Run              = abi.Run
	Action           = abi.Action
	ActionResponse   = abi.ActionResponse
	Header           = abi.Header
	HTTPRequest      = abi.HTTPRequest
	HTTPResponse     = abi.HTTPResponse
	Request          = abi.Request
	QueueSend        = abi.QueueSend
	WebSocketEvent   = abi.WebSocketEvent
	ConnEvent        = abi.ConnEvent
	Subscribe        = abi.Subscribe
	SerializeState   = abi.SerializeState
	WorkflowReplay   = abi.WorkflowReplay
	ActorEnded       = abi.ActorEnded
	Registry         = abi.Registry
	SQLValue         = abi.SQLValue
	SQLResult        = abi.SQLResult
	WSMessage        = abi.WSMessage
	OpResult         = abi.OpResult
	ActorConfig      = abi.ActorConfig
	EngineSpawn      = abi.EngineSpawn
	Tristate         = abi.Tristate
	ServeConfig      = abi.ServeConfig
	ListenerConfig   = abi.ListenerConfig
	StateDeltaKind   = abi.StateDeltaKind
	StateDelta       = abi.StateDelta
	SQLStatement     = abi.SQLStatement
	TracingFormat    = abi.TracingFormat
	Options          = abi.Options
	ActorHost        = abi.ActorHost
	ActorHostFactory = abi.ActorHostFactory
)

const (
	StatusOK                         = abi.StatusOK
	StatusError                      = abi.StatusError
	StatusInvalidArg                 = abi.StatusInvalidArg
	StatusInvalidState               = abi.StatusInvalidState
	StatusNotFound                   = abi.StatusNotFound
	StatusOverloaded                 = abi.StatusOverloaded
	StatusStaleReply                 = abi.StatusStaleReply
	StatusClosed                     = abi.StatusClosed
	StatusPoisoned                   = abi.StatusPoisoned
	StatusPanic                      = abi.StatusPanic
	EvActorStarting                  = abi.EvActorStarting
	EvOnMigrate                      = abi.EvOnMigrate
	EvCreateState                    = abi.EvCreateState
	EvOnCreate                       = abi.EvOnCreate
	EvCreateVars                     = abi.EvCreateVars
	EvOnWake                         = abi.EvOnWake
	EvOnBeforeActorStart             = abi.EvOnBeforeActorStart
	EvRun                            = abi.EvRun
	EvAction                         = abi.EvAction
	EvOnBeforeActionResponse         = abi.EvOnBeforeActionResponse
	EvOnRequest                      = abi.EvOnRequest
	EvOnQueueSend                    = abi.EvOnQueueSend
	EvOnWebSocket                    = abi.EvOnWebSocket
	EvOnBeforeConnect                = abi.EvOnBeforeConnect
	EvCreateConnState                = abi.EvCreateConnState
	EvOnConnect                      = abi.EvOnConnect
	EvOnDisconnectFinal              = abi.EvOnDisconnectFinal
	EvOnBeforeSubscribe              = abi.EvOnBeforeSubscribe
	EvSerializeState                 = abi.EvSerializeState
	EvWorkflowHistory                = abi.EvWorkflowHistory
	EvWorkflowReplay                 = abi.EvWorkflowReplay
	EvOnSleep                        = abi.EvOnSleep
	EvOnDestroy                      = abi.EvOnDestroy
	EvActorAborted                   = abi.EvActorAborted
	EvActorEnded                     = abi.EvActorEnded
	EvOpComplete                     = abi.EvOpComplete
	EvCancelled                      = abi.EvCancelled
	EvRegistry                       = abi.EvRegistry
	EvApplicationRequest             = abi.EvApplicationRequest
	CallbackOnMigrate                = abi.CallbackOnMigrate
	CallbackCreateState              = abi.CallbackCreateState
	CallbackOnCreate                 = abi.CallbackOnCreate
	CallbackCreateVars               = abi.CallbackCreateVars
	CallbackOnWake                   = abi.CallbackOnWake
	CallbackOnBeforeActorStart       = abi.CallbackOnBeforeActorStart
	CallbackRun                      = abi.CallbackRun
	CallbackAction                   = abi.CallbackAction
	CallbackOnBeforeActionResponse   = abi.CallbackOnBeforeActionResponse
	CallbackOnRequest                = abi.CallbackOnRequest
	CallbackOnQueueSend              = abi.CallbackOnQueueSend
	CallbackOnWebSocket              = abi.CallbackOnWebSocket
	CallbackOnBeforeConnect          = abi.CallbackOnBeforeConnect
	CallbackCreateConnState          = abi.CallbackCreateConnState
	CallbackOnConnect                = abi.CallbackOnConnect
	CallbackOnDisconnect             = abi.CallbackOnDisconnect
	CallbackOnBeforeSubscribe        = abi.CallbackOnBeforeSubscribe
	CallbackSerializeState           = abi.CallbackSerializeState
	CallbackWorkflowHistory          = abi.CallbackWorkflowHistory
	CallbackWorkflowReplay           = abi.CallbackWorkflowReplay
	CallbackOnSleep                  = abi.CallbackOnSleep
	CallbackOnDestroy                = abi.CallbackOnDestroy
	OpUnit                           = abi.OpUnit
	OpBool                           = abi.OpBool
	OpInt                            = abi.OpInt
	OpBytes                          = abi.OpBytes
	OpOptionalBytes                  = abi.OpOptionalBytes
	OpSQLResult                      = abi.OpSQLResult
	OpSQLResults                     = abi.OpSQLResults
	OpJSON                           = abi.OpJSON
	OpHandle                         = abi.OpHandle
	OpWSMessage                      = abi.OpWSMessage
	OpServerlessResponse             = abi.OpServerlessResponse
	RegistryServeEnded               = abi.RegistryServeEnded
	RegistryListenerEnded            = abi.RegistryListenerEnded
	RegistryReady                    = abi.RegistryReady
	RegistryShutdownDone             = abi.RegistryShutdownDone
	RegistryHealth                   = abi.RegistryHealth
	RegistryShutdownBudget           = abi.RegistryShutdownBudget
	ActorEndSleep                    = abi.ActorEndSleep
	ActorEndDestroy                  = abi.ActorEndDestroy
	ActorEndError                    = abi.ActorEndError
	ActorEndPanic                    = abi.ActorEndPanic
	SQLNull                          = abi.SQLNull
	SQLInteger                       = abi.SQLInteger
	SQLFloat                         = abi.SQLFloat
	SQLText                          = abi.SQLText
	SQLBlob                          = abi.SQLBlob
	SerializeSave                    = abi.SerializeSave
	SerializeInspector               = abi.SerializeInspector
	EngineSpawnAuto                  = abi.EngineSpawnAuto
	EngineSpawnNever                 = abi.EngineSpawnNever
	EngineSpawnAlways                = abi.EngineSpawnAlways
	TristateDefault                  = abi.TristateDefault
	TristateOff                      = abi.TristateOff
	TristateOn                       = abi.TristateOn
	StateDeltaActorState             = abi.StateDeltaActorState
	StateDeltaConnHibernation        = abi.StateDeltaConnHibernation
	StateDeltaConnHibernationRemoved = abi.StateDeltaConnHibernationRemoved
	TracingFormatText                = abi.TracingFormatText
	TracingFormatJSON                = abi.TracingFormatJSON
	TracingFormatHost                = abi.TracingFormatHost
)

// DefaultActorConfig returns a config whose every tunable takes core's default.
func DefaultActorConfig() ActorConfig { return abi.DefaultActorConfig() }

// The cgo runtime implements the interface the pure Go packages program against.
var _ abi.Runtime = (*Runtime)(nil)
