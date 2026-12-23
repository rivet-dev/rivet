package ffi

/*
#include "rivetkit.h"
*/
import "C"

import "unsafe"

// Every function here is a thin wrapper over one `rk_*` entry point: Go
// types in, Go error out, nothing retained by C after the call.

// The tracing format values in internal/abi must match the C enum; a
// mismatch fails to compile here.
var (
	_ [0]struct{} = [uint32(TracingFormatText) - C.RK_TRACING_FORMAT_TEXT]struct{}{}
	_ [0]struct{} = [uint32(TracingFormatJSON) - C.RK_TRACING_FORMAT_JSON]struct{}{}
	_ [0]struct{} = [uint32(TracingFormatHost) - C.RK_TRACING_FORMAT_HOST]struct{}{}
)

// InitTracing installs the process-wide tracing subscriber; `filter` uses
// `RUST_LOG` syntax and empty means `info`. Only the first call installs
// anything.
func InitTracing(filter string, format TracingFormat) error {
	var p pins
	defer p.unpin()
	return check(C.rk_tracing_init(p.str(filter), uint32(format)), nil)
}

// LogRecv pulls the next host-mode log record; the op completes with an
// OpJSON record.
func (r *Runtime) LogRecv(tag uint64) error {
	var cerr *C.rk_error
	return check(C.rk_log_recv(r.rt, r.cq, C.uint64_t(tag), &cerr), cerr)
}

// RuntimeModeFromEnv reports whether `RIVETKIT_RUNTIME_MODE` selects
// serverless.
func RuntimeModeServerlessFromEnv() bool {
	return C.rk_runtime_mode_from_env() == C.RK_RUNTIME_MODE_SERVERLESS
}

func (r *Runtime) ActorFactoryNew(cfg ActorConfig, mask uint64) (uint64, error) {
	var p pins
	defer p.unpin()
	actions := make([]C.rk_str, len(cfg.Actions))
	for i, a := range cfg.Actions {
		actions[i] = p.str(a)
	}
	var actionsPtr *C.rk_str
	if len(actions) > 0 {
		actionsPtr = unsafe.SliceData(actions)
		p.p.Pin(actionsPtr)
	}
	hasName, name := p.optStr(cfg.Name)
	hasIcon, icon := p.optStr(cfg.Icon)
	config := C.rk_actor_config{
		has_name:                         hasName,
		name:                             name,
		has_icon:                         hasIcon,
		icon:                             icon,
		has_database:                     C.bool(cfg.HasDatabase),
		remote_sqlite:                    C.bool(cfg.RemoteSQLite),
		has_state:                        C.bool(cfg.HasState),
		can_hibernate_websocket:          C.bool(cfg.CanHibernateWebSocket),
		state_save_interval_ms:           C.int64_t(cfg.StateSaveIntervalMs),
		create_state_timeout_ms:          C.int64_t(cfg.CreateStateTimeoutMs),
		on_create_timeout_ms:             C.int64_t(cfg.OnCreateTimeoutMs),
		create_vars_timeout_ms:           C.int64_t(cfg.CreateVarsTimeoutMs),
		create_conn_state_timeout_ms:     C.int64_t(cfg.CreateConnStateTimeoutMs),
		on_before_connect_timeout_ms:     C.int64_t(cfg.OnBeforeConnectTimeoutMs),
		on_connect_timeout_ms:            C.int64_t(cfg.OnConnectTimeoutMs),
		on_migrate_timeout_ms:            C.int64_t(cfg.OnMigrateTimeoutMs),
		on_wake_timeout_ms:               C.int64_t(cfg.OnWakeTimeoutMs),
		on_before_actor_start_timeout_ms: C.int64_t(cfg.OnBeforeActorStartTimeoutMs),
		action_timeout_ms:                C.int64_t(cfg.ActionTimeoutMs),
		on_request_timeout_ms:            C.int64_t(cfg.OnRequestTimeoutMs),
		sleep_timeout_ms:                 C.int64_t(cfg.SleepTimeoutMs),
		no_sleep:                         C.bool(cfg.NoSleep),
		sleep_grace_period_ms:            C.int64_t(cfg.SleepGracePeriodMs),
		connection_liveness_timeout_ms:   C.int64_t(cfg.ConnectionLivenessTimeoutMs),
		connection_liveness_interval_ms:  C.int64_t(cfg.ConnectionLivenessIntervalMs),
		max_queue_size:                   C.int64_t(cfg.MaxQueueSize),
		max_schedules:                    C.int64_t(cfg.MaxSchedules),
		max_queue_message_size:           C.int64_t(cfg.MaxQueueMessageSize),
		max_incoming_message_size:        C.int64_t(cfg.MaxIncomingMessageSize),
		max_outgoing_message_size:        C.int64_t(cfg.MaxOutgoingMessageSize),
		websocket_inbox_capacity:         C.int64_t(cfg.WebSocketInboxCapacity),
		actions:                          actionsPtr,
		action_count:                     C.size_t(len(actions)),
		tracing_sampler:                  C.double(cfg.TracingSampler),
	}
	var out C.uint64_t
	var cerr *C.rk_error
	st := C.rk_actor_factory_new(r.rt, r.cq, &config, C.uint64_t(mask), &out, &cerr)
	return uint64(out), check(st, cerr)
}

func (r *Runtime) ActorFactoryRelease(factory uint64) error {
	var cerr *C.rk_error
	return check(C.rk_actor_factory_release(r.rt, C.uint64_t(factory), &cerr), cerr)
}

func (r *Runtime) RegistryNew() (uint64, error) {
	var out C.uint64_t
	var cerr *C.rk_error
	st := C.rk_registry_new(r.rt, r.cq, &out, &cerr)
	return uint64(out), check(st, cerr)
}

func (r *Runtime) RegistryRegister(registry uint64, name string, factory uint64) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_registry_register(r.rt, C.uint64_t(registry), p.str(name), C.uint64_t(factory), &cerr), cerr)
}

func serveConfig(p *pins, cfg *ServeConfig) *C.rk_serve_config {
	if cfg == nil {
		return nil
	}
	hasToken, token := p.optStr(cfg.Token)
	hasEngineBinary, engineBinary := p.optStr(cfg.EngineBinaryPath)
	hasServicesBinary, servicesBinary := p.optStr(cfg.ServicesBinaryPath)
	hasEngineHost, engineHost := p.optStr(cfg.EngineHost)
	hasBasePath, basePath := p.optStr(cfg.ServerlessBasePath)
	hasClientEndpoint, clientEndpoint := p.optStr(cfg.ServerlessClientEndpoint)
	hasClientNamespace, clientNamespace := p.optStr(cfg.ServerlessClientNamespace)
	hasClientToken, clientToken := p.optStr(cfg.ServerlessClientToken)
	var enginePort C.uint16_t
	if cfg.EnginePort != nil {
		enginePort = C.uint16_t(*cfg.EnginePort)
	}
	out := &C.rk_serve_config{
		version:                            C.uint32_t(cfg.Version),
		endpoint:                           p.str(cfg.Endpoint),
		has_token:                          hasToken,
		token:                              token,
		namespace_:                         p.str(cfg.Namespace),
		pool_name:                          p.str(cfg.PoolName),
		has_engine_binary_path:             hasEngineBinary,
		engine_binary_path:                 engineBinary,
		start_services:                     C.bool(cfg.StartServices),
		has_services_binary_path:           hasServicesBinary,
		services_binary_path:               servicesBinary,
		has_engine_host:                    hasEngineHost,
		engine_host:                        engineHost,
		has_engine_port:                    C.bool(cfg.EnginePort != nil),
		engine_port:                        enginePort,
		engine_spawn:                       uint32(cfg.EngineSpawn),
		engine_auto_download:               C.bool(cfg.EngineAutoDownload),
		handle_inspector_http_in_runtime:   uint32(cfg.HandleInspectorHTTPInRuntime),
		has_serverless_base_path:           hasBasePath,
		serverless_base_path:               basePath,
		serverless_package_version:         p.str(cfg.ServerlessPackageVersion),
		has_serverless_client_endpoint:     hasClientEndpoint,
		serverless_client_endpoint:         clientEndpoint,
		has_serverless_client_namespace:    hasClientNamespace,
		serverless_client_namespace:        clientNamespace,
		has_serverless_client_token:        hasClientToken,
		serverless_client_token:            clientToken,
		serverless_validate_endpoint:       C.bool(cfg.ServerlessValidateEndpoint),
		serverless_max_start_payload_bytes: C.size_t(cfg.ServerlessMaxStartPayload),
		serverless_cache_envoy:             C.bool(cfg.ServerlessCacheEnvoy),
	}
	p.p.Pin(out)
	return out
}

// RegistryServe starts serving; the completion tagged `tag` arrives when
// serving ends.
func (r *Runtime) RegistryServe(registry uint64, cfg *ServeConfig, tag uint64) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_registry_serve(r.rt, C.uint64_t(registry), serveConfig(&p, cfg), C.uint64_t(tag), &cerr), cerr)
}

func listenerConfig(p *pins, cfg ListenerConfig) *C.rk_listener_config {
	hasHost, host := p.optStr(cfg.Host)
	hasDir, dir := p.optStr(cfg.PublicDir)
	out := &C.rk_listener_config{
		has_host:       hasHost,
		host:           host,
		port:           C.uint16_t(cfg.Port),
		has_public_dir: hasDir,
		public_dir:     dir,
	}
	p.p.Pin(out)
	return out
}

// RegistryServeListener runs the serverless HTTP listener; the registry op
// completes with the listener-ended event.
func (r *Runtime) RegistryServeListener(registry uint64, listener ListenerConfig, cfg *ServeConfig, tag uint64) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_registry_serve_listener(r.rt, C.uint64_t(registry), listenerConfig(&p, listener), serveConfig(&p, cfg), C.uint64_t(tag), &cerr), cerr)
}

// RegistryServerlessRequest handles one serverless request; the op
// completes with OpServerlessResponse.
func (r *Runtime) RegistryServerlessRequest(registry uint64, cfg *ServeConfig, method, url string, headers []Header, body []byte, cancel uint64, tag uint64) error {
	var p pins
	defer p.unpin()
	hdrs, count := p.headers(headers)
	var cerr *C.rk_error
	return check(C.rk_registry_serverless_request(r.rt, C.uint64_t(registry), serveConfig(&p, cfg), p.str(method), p.str(url), hdrs, count, p.bytes(body), C.uint64_t(cancel), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) BodyRead(body uint64, tag uint64) error {
	var cerr *C.rk_error
	return check(C.rk_body_read(r.rt, C.uint64_t(body), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) BodyRelease(body uint64) error {
	var cerr *C.rk_error
	return check(C.rk_body_release(r.rt, C.uint64_t(body), &cerr), cerr)
}

func (r *Runtime) RegistryWaitReady(registry uint64, tag uint64) error {
	var cerr *C.rk_error
	return check(C.rk_registry_wait_ready(r.rt, C.uint64_t(registry), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) RegistryShutdown(registry uint64, tag uint64) error {
	var cerr *C.rk_error
	return check(C.rk_registry_shutdown(r.rt, C.uint64_t(registry), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) RegistryHealth(registry uint64, tag uint64) error {
	var cerr *C.rk_error
	return check(C.rk_registry_health(r.rt, C.uint64_t(registry), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) RegistryMetadata(registry uint64) (int, []byte, error) {
	var status C.uint16_t
	var body *C.rk_buffer
	var cerr *C.rk_error
	st := C.rk_registry_metadata(r.rt, C.uint64_t(registry), &status, &body, &cerr)
	if err := check(st, cerr); err != nil {
		return 0, nil, err
	}
	return int(status), takeBuffer(body), nil
}

func (r *Runtime) RegistryMetrics(registry uint64) ([]byte, error) {
	var body *C.rk_buffer
	var cerr *C.rk_error
	st := C.rk_registry_metrics(r.rt, C.uint64_t(registry), &body, &cerr)
	if err := check(st, cerr); err != nil {
		return nil, err
	}
	return takeBuffer(body), nil
}

func (r *Runtime) RegistryActiveActorCount(registry uint64) (int, error) {
	var out C.size_t
	var cerr *C.rk_error
	st := C.rk_registry_active_actor_count(r.rt, C.uint64_t(registry), &out, &cerr)
	return int(out), check(st, cerr)
}

func (r *Runtime) RegistryRelease(registry uint64) error {
	var cerr *C.rk_error
	return check(C.rk_registry_release(r.rt, C.uint64_t(registry), &cerr), cerr)
}

func (r *Runtime) ReplyUnit(reply uint64) error {
	var cerr *C.rk_error
	return check(C.rk_reply_unit(r.rt, C.uint64_t(reply), &cerr), cerr)
}

func (r *Runtime) ReplyBool(reply uint64, value bool) error {
	var cerr *C.rk_error
	return check(C.rk_reply_bool(r.rt, C.uint64_t(reply), C.bool(value), &cerr), cerr)
}

func (r *Runtime) ReplyBytes(reply uint64, data []byte) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_reply_bytes(r.rt, C.uint64_t(reply), p.bytes(data), &cerr), cerr)
}

func (r *Runtime) ReplyOptionalBytes(reply uint64, data []byte, present bool) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_reply_optional_bytes(r.rt, C.uint64_t(reply), C.bool(present), p.bytes(data), &cerr), cerr)
}

func (r *Runtime) ReplyHTTP(reply uint64, status int, headers []Header, body []byte) error {
	var p pins
	defer p.unpin()
	hdrs, count := p.headers(headers)
	var cerr *C.rk_error
	return check(C.rk_reply_http(r.rt, C.uint64_t(reply), C.uint16_t(status), hdrs, count, p.bytes(body), &cerr), cerr)
}

// ReplyHTTPStream answers a request with its status and headers and returns
// the stream handle the body is written through.
func (r *Runtime) ReplyHTTPStream(reply uint64, status int, headers []Header) (uint64, error) {
	var p pins
	defer p.unpin()
	hdrs, count := p.headers(headers)
	var stream C.uint64_t
	var cerr *C.rk_error
	if err := check(C.rk_reply_http_stream(r.rt, C.uint64_t(reply), C.uint16_t(status), hdrs, count, &stream, &cerr), cerr); err != nil {
		return 0, err
	}
	return uint64(stream), nil
}

func (r *Runtime) HTTPStreamWrite(stream uint64, data []byte, tag uint64) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_http_stream_write(r.rt, C.uint64_t(stream), p.bytes(data), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) HTTPStreamEnd(stream uint64, tag uint64) error {
	var cerr *C.rk_error
	return check(C.rk_http_stream_end(r.rt, C.uint64_t(stream), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) HTTPStreamError(stream uint64, message string, tag uint64) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_http_stream_error(r.rt, C.uint64_t(stream), p.str(message), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) HTTPStreamClosedWatch(stream uint64, tag uint64) error {
	var cerr *C.rk_error
	return check(C.rk_http_stream_closed_watch(r.rt, C.uint64_t(stream), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) HTTPStreamRelease(stream uint64) error {
	var cerr *C.rk_error
	return check(C.rk_http_stream_release(r.rt, C.uint64_t(stream), &cerr), cerr)
}

func (r *Runtime) ReplyQueueSend(reply uint64, completed bool, response []byte, hasResponse bool) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_reply_queue_send(r.rt, C.uint64_t(reply), C.bool(completed), C.bool(hasResponse), p.bytes(response), &cerr), cerr)
}

func (r *Runtime) ReplyState(reply uint64, deltas []StateDelta) error {
	var p pins
	defer p.unpin()
	var ptr *C.rk_state_delta
	if len(deltas) > 0 {
		views := make([]C.rk_state_delta, len(deltas))
		for i, d := range deltas {
			views[i] = C.rk_state_delta{kind: uint32(d.Kind), conn_id: p.str(d.ConnID), bytes: p.bytes(d.Bytes)}
		}
		ptr = unsafe.SliceData(views)
		p.p.Pin(ptr)
	}
	var cerr *C.rk_error
	return check(C.rk_reply_state(r.rt, C.uint64_t(reply), ptr, C.size_t(len(deltas)), &cerr), cerr)
}

// ReplyError fails a callback. An empty group sends an unstructured error.
func (r *Runtime) ReplyError(reply uint64, group, code, message, metadataJSON string) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_reply_error(r.rt, C.uint64_t(reply), p.str(group), p.str(code), p.str(message), p.str(metadataJSON), &cerr), cerr)
}

func (r *Runtime) bufferGetter(call func(out **C.rk_buffer, cerr **C.rk_error) uint32) ([]byte, error) {
	var out *C.rk_buffer
	var cerr *C.rk_error
	if err := check(call(&out, &cerr), cerr); err != nil {
		return nil, err
	}
	return takeBuffer(out), nil
}

func (r *Runtime) ActorID(ctx uint64) (string, error) {
	b, err := r.bufferGetter(func(out **C.rk_buffer, cerr **C.rk_error) uint32 {
		return C.rk_actor_ctx_actor_id(r.rt, C.uint64_t(ctx), out, cerr)
	})
	return string(b), err
}

func (r *Runtime) ActorName(ctx uint64) (string, error) {
	b, err := r.bufferGetter(func(out **C.rk_buffer, cerr **C.rk_error) uint32 {
		return C.rk_actor_ctx_name(r.rt, C.uint64_t(ctx), out, cerr)
	})
	return string(b), err
}

func (r *Runtime) ActorKeyJSON(ctx uint64) (string, error) {
	b, err := r.bufferGetter(func(out **C.rk_buffer, cerr **C.rk_error) uint32 {
		return C.rk_actor_ctx_key_json(r.rt, C.uint64_t(ctx), out, cerr)
	})
	return string(b), err
}

func (r *Runtime) ActorRegion(ctx uint64) (string, error) {
	b, err := r.bufferGetter(func(out **C.rk_buffer, cerr **C.rk_error) uint32 {
		return C.rk_actor_ctx_region(r.rt, C.uint64_t(ctx), out, cerr)
	})
	return string(b), err
}

func (r *Runtime) ActorClientConfigJSON(ctx uint64) (string, error) {
	b, err := r.bufferGetter(func(out **C.rk_buffer, cerr **C.rk_error) uint32 {
		return C.rk_actor_ctx_client_config_json(r.rt, C.uint64_t(ctx), out, cerr)
	})
	return string(b), err
}

func (r *Runtime) ActorSleep(ctx uint64) error {
	var cerr *C.rk_error
	return check(C.rk_actor_ctx_sleep(r.rt, C.uint64_t(ctx), &cerr), cerr)
}

func (r *Runtime) ActorDestroy(ctx uint64) error {
	var cerr *C.rk_error
	return check(C.rk_actor_ctx_destroy(r.rt, C.uint64_t(ctx), &cerr), cerr)
}

func (r *Runtime) ActorStopWithError(ctx uint64, message string) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_actor_ctx_stop_with_error(r.rt, C.uint64_t(ctx), p.str(message), &cerr), cerr)
}

func (r *Runtime) ActorAborted(ctx uint64) (bool, error) {
	var out C.bool
	var cerr *C.rk_error
	st := C.rk_actor_ctx_aborted(r.rt, C.uint64_t(ctx), &out, &cerr)
	return bool(out), check(st, cerr)
}

func (r *Runtime) KeepAwakeBegin(ctx uint64) (uint64, error) {
	var out C.uint64_t
	var cerr *C.rk_error
	st := C.rk_actor_ctx_keep_awake_begin(r.rt, C.uint64_t(ctx), &out, &cerr)
	return uint64(out), check(st, cerr)
}

func (r *Runtime) TaskBegin(ctx uint64) (uint64, error) {
	var out C.uint64_t
	var cerr *C.rk_error
	st := C.rk_actor_ctx_task_begin(r.rt, C.uint64_t(ctx), &out, &cerr)
	return uint64(out), check(st, cerr)
}

func (r *Runtime) WaitUntilBegin(ctx uint64) (uint64, error) {
	var out C.uint64_t
	var cerr *C.rk_error
	st := C.rk_actor_ctx_wait_until_begin(r.rt, C.uint64_t(ctx), &out, &cerr)
	return uint64(out), check(st, cerr)
}

func (r *Runtime) RegionEnd(region uint64) error {
	var cerr *C.rk_error
	return check(C.rk_region_end(r.rt, C.uint64_t(region), &cerr), cerr)
}

func (r *Runtime) Broadcast(ctx uint64, name string, args []byte) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_actor_ctx_broadcast(r.rt, C.uint64_t(ctx), p.str(name), p.bytes(args), &cerr), cerr)
}

// SetAlarm sets the actor alarm; a negative timestamp clears it.
func (r *Runtime) SetAlarm(ctx uint64, timestampMs int64) error {
	var cerr *C.rk_error
	return check(C.rk_actor_ctx_set_alarm(r.rt, C.uint64_t(ctx), C.int64_t(timestampMs), &cerr), cerr)
}

func (r *Runtime) ConnsJSON(ctx uint64) (string, error) {
	b, err := r.bufferGetter(func(out **C.rk_buffer, cerr **C.rk_error) uint32 {
		return C.rk_actor_ctx_conns_json(r.rt, C.uint64_t(ctx), out, cerr)
	})
	return string(b), err
}

func (r *Runtime) ConnLookup(ctx uint64, id string) (uint64, error) {
	var p pins
	defer p.unpin()
	var out C.uint64_t
	var cerr *C.rk_error
	st := C.rk_actor_ctx_conn(r.rt, C.uint64_t(ctx), p.str(id), &out, &cerr)
	return uint64(out), check(st, cerr)
}

func (r *Runtime) DisconnectConn(ctx uint64, id string, tag uint64) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_actor_ctx_disconnect_conn(r.rt, C.uint64_t(ctx), p.str(id), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) ActorRelease(ctx uint64) error {
	var cerr *C.rk_error
	return check(C.rk_actor_ctx_release(r.rt, C.uint64_t(ctx), &cerr), cerr)
}

func (r *Runtime) CancelIsCancelled(token uint64) (bool, error) {
	var out C.bool
	var cerr *C.rk_error
	st := C.rk_cancel_token_is_cancelled(r.rt, C.uint64_t(token), &out, &cerr)
	return bool(out), check(st, cerr)
}

// CancelNew creates a host-owned cancel token whose watches complete on the
// runtime's queue.
func (r *Runtime) CancelNew() (uint64, error) {
	var token C.uint64_t
	var cerr *C.rk_error
	if err := check(C.rk_cancel_token_new(r.rt, C.uint64_t(r.cq), &token, &cerr), cerr); err != nil {
		return 0, err
	}
	return uint64(token), nil
}

func (r *Runtime) CancelCancel(token uint64) error {
	var cerr *C.rk_error
	return check(C.rk_cancel_token_cancel(r.rt, C.uint64_t(token), &cerr), cerr)
}

func (r *Runtime) CancelWatch(token uint64, tag uint64) error {
	var cerr *C.rk_error
	return check(C.rk_cancel_token_watch(r.rt, C.uint64_t(token), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) CancelRelease(token uint64) error {
	var cerr *C.rk_error
	return check(C.rk_cancel_token_release(r.rt, C.uint64_t(token), &cerr), cerr)
}

func (r *Runtime) ConnID(conn uint64) (string, error) {
	b, err := r.bufferGetter(func(out **C.rk_buffer, cerr **C.rk_error) uint32 {
		return C.rk_conn_id(r.rt, C.uint64_t(conn), out, cerr)
	})
	return string(b), err
}

func (r *Runtime) ConnParams(conn uint64) ([]byte, error) {
	return r.bufferGetter(func(out **C.rk_buffer, cerr **C.rk_error) uint32 {
		return C.rk_conn_params(r.rt, C.uint64_t(conn), out, cerr)
	})
}

func (r *Runtime) ConnState(conn uint64) ([]byte, error) {
	return r.bufferGetter(func(out **C.rk_buffer, cerr **C.rk_error) uint32 {
		return C.rk_conn_state(r.rt, C.uint64_t(conn), out, cerr)
	})
}

func (r *Runtime) ConnSetState(conn uint64, state []byte) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_conn_set_state(r.rt, C.uint64_t(conn), p.bytes(state), &cerr), cerr)
}

func (r *Runtime) ConnIsHibernatable(conn uint64) (bool, error) {
	var out C.bool
	var cerr *C.rk_error
	st := C.rk_conn_is_hibernatable(r.rt, C.uint64_t(conn), &out, &cerr)
	return bool(out), check(st, cerr)
}

func (r *Runtime) ConnSend(conn uint64, name string, args []byte) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_conn_send(r.rt, C.uint64_t(conn), p.str(name), p.bytes(args), &cerr), cerr)
}

func (r *Runtime) ConnDisconnect(conn uint64, reason *string, tag uint64) error {
	var p pins
	defer p.unpin()
	hasReason, text := p.optStr(reason)
	var cerr *C.rk_error
	return check(C.rk_conn_disconnect(r.rt, C.uint64_t(conn), hasReason, text, C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) ConnRelease(conn uint64) error {
	var cerr *C.rk_error
	return check(C.rk_conn_release(r.rt, C.uint64_t(conn), &cerr), cerr)
}

func (r *Runtime) SQLExec(ctx uint64, sql string, tag uint64) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_sql_exec(r.rt, C.uint64_t(ctx), p.str(sql), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) SQLQuery(ctx uint64, sql string, params []SQLValue, tag uint64) error {
	var p pins
	defer p.unpin()
	ptr, count := p.sqlValues(params)
	var cerr *C.rk_error
	return check(C.rk_sql_query(r.rt, C.uint64_t(ctx), p.str(sql), ptr, count, C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) SQLExecute(ctx uint64, sql string, params []SQLValue, tag uint64) error {
	var p pins
	defer p.unpin()
	ptr, count := p.sqlValues(params)
	var cerr *C.rk_error
	return check(C.rk_sql_execute(r.rt, C.uint64_t(ctx), p.str(sql), ptr, count, C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) SQLRun(ctx uint64, sql string, params []SQLValue, tag uint64) error {
	var p pins
	defer p.unpin()
	ptr, count := p.sqlValues(params)
	var cerr *C.rk_error
	return check(C.rk_sql_run(r.rt, C.uint64_t(ctx), p.str(sql), ptr, count, C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) SQLExecuteBatch(ctx uint64, statements []SQLStatement, tag uint64) error {
	var p pins
	defer p.unpin()
	var ptr *C.rk_sql_statement
	if len(statements) > 0 {
		views := make([]C.rk_sql_statement, len(statements))
		for i, s := range statements {
			params, count := p.sqlValues(s.Params)
			views[i] = C.rk_sql_statement{sql: p.str(s.SQL), params: params, param_count: count}
		}
		ptr = unsafe.SliceData(views)
		p.p.Pin(ptr)
	}
	var cerr *C.rk_error
	return check(C.rk_sql_execute_batch(r.rt, C.uint64_t(ctx), ptr, C.size_t(len(statements)), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) SQLBeginTransaction(ctx uint64, timeoutMs uint64, name string, tag uint64) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_sql_begin_transaction(r.rt, C.uint64_t(ctx), C.uint64_t(timeoutMs), p.str(name), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) SQLTxExec(tx uint64, sql string, tag uint64) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_sql_tx_exec(r.rt, C.uint64_t(tx), p.str(sql), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) SQLTxExecute(tx uint64, sql string, params []SQLValue, tag uint64) error {
	var p pins
	defer p.unpin()
	ptr, count := p.sqlValues(params)
	var cerr *C.rk_error
	return check(C.rk_sql_tx_execute(r.rt, C.uint64_t(tx), p.str(sql), ptr, count, C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) SQLTxCommit(tx uint64, tag uint64) error {
	var cerr *C.rk_error
	return check(C.rk_sql_tx_commit(r.rt, C.uint64_t(tx), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) SQLTxRollback(tx uint64, tag uint64) error {
	var cerr *C.rk_error
	return check(C.rk_sql_tx_rollback(r.rt, C.uint64_t(tx), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) SQLTxRelease(tx uint64) error {
	var cerr *C.rk_error
	return check(C.rk_sql_tx_release(r.rt, C.uint64_t(tx), &cerr), cerr)
}

func (r *Runtime) ScheduleAfter(ctx uint64, delayMs uint64, action string, args []byte, tag uint64) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_schedule_after(r.rt, C.uint64_t(ctx), C.uint64_t(delayMs), p.str(action), p.bytes(args), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) ScheduleAt(ctx uint64, timestampMs int64, action string, args []byte, tag uint64) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_schedule_at(r.rt, C.uint64_t(ctx), C.int64_t(timestampMs), p.str(action), p.bytes(args), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) ScheduleCancel(ctx uint64, eventID string, tag uint64) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_schedule_cancel(r.rt, C.uint64_t(ctx), p.str(eventID), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) ScheduleGet(ctx uint64, eventID string, tag uint64) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_schedule_get(r.rt, C.uint64_t(ctx), p.str(eventID), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) ScheduleList(ctx uint64, tag uint64) error {
	var cerr *C.rk_error
	return check(C.rk_schedule_list(r.rt, C.uint64_t(ctx), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) CronSet(ctx uint64, name, expression string, timezone *string, action string, args []byte, maxHistory *int64, tag uint64) error {
	var p pins
	defer p.unpin()
	hasTZ, tz := p.optStr(timezone)
	var history C.int64_t
	if maxHistory != nil {
		history = C.int64_t(*maxHistory)
	}
	var cerr *C.rk_error
	return check(C.rk_cron_set(r.rt, C.uint64_t(ctx), p.str(name), p.str(expression), hasTZ, tz, p.str(action), p.bytes(args), C.bool(maxHistory != nil), history, C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) CronEvery(ctx uint64, name string, intervalMs int64, action string, args []byte, maxHistory *int64, tag uint64) error {
	var p pins
	defer p.unpin()
	var history C.int64_t
	if maxHistory != nil {
		history = C.int64_t(*maxHistory)
	}
	var cerr *C.rk_error
	return check(C.rk_cron_every(r.rt, C.uint64_t(ctx), p.str(name), C.int64_t(intervalMs), p.str(action), p.bytes(args), C.bool(maxHistory != nil), history, C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) CronGet(ctx uint64, name string, tag uint64) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_cron_get(r.rt, C.uint64_t(ctx), p.str(name), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) CronList(ctx uint64, tag uint64) error {
	var cerr *C.rk_error
	return check(C.rk_cron_list(r.rt, C.uint64_t(ctx), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) CronDelete(ctx uint64, name string, tag uint64) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_cron_delete(r.rt, C.uint64_t(ctx), p.str(name), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) CronHistory(ctx uint64, name string, limit *int64, tag uint64) error {
	var p pins
	defer p.unpin()
	var lim C.int64_t
	if limit != nil {
		lim = C.int64_t(*limit)
	}
	var cerr *C.rk_error
	return check(C.rk_cron_history(r.rt, C.uint64_t(ctx), p.str(name), C.bool(limit != nil), lim, C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) WSRecv(ws uint64, tag uint64) error {
	var cerr *C.rk_error
	return check(C.rk_ws_recv(r.rt, C.uint64_t(ws), C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) WSSend(ws uint64, data []byte, binary bool) error {
	var p pins
	defer p.unpin()
	var cerr *C.rk_error
	return check(C.rk_ws_send(r.rt, C.uint64_t(ws), p.bytes(data), C.bool(binary), &cerr), cerr)
}

func (r *Runtime) WSClose(ws uint64, code *int, reason *string, tag uint64) error {
	var p pins
	defer p.unpin()
	hasReason, text := p.optStr(reason)
	var closeCode C.uint16_t
	if code != nil {
		closeCode = C.uint16_t(*code)
	}
	var cerr *C.rk_error
	return check(C.rk_ws_close(r.rt, C.uint64_t(ws), C.bool(code != nil), closeCode, hasReason, text, C.uint64_t(tag), &cerr), cerr)
}

func (r *Runtime) WSRelease(ws uint64) error {
	var cerr *C.rk_error
	return check(C.rk_ws_release(r.rt, C.uint64_t(ws), &cerr), cerr)
}
