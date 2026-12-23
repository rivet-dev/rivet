package ffi

/*
#include "rivetkit.h"
*/
import "C"

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"log/slog"
	"runtime"
	"sync"
	"sync/atomic"
	"unsafe"
)

func withDefaults(o Options) Options {
	if o.QueueCapacity == 0 {
		o.QueueCapacity = 4096
	}
	if o.Batch == 0 {
		o.Batch = 64
	}
	return o
}

type opShard struct {
	mu sync.Mutex
	m  map[uint64]chan *Completion
}

// Runtime is one `rk_runtime` with one completion queue and the single pump
// goroutine that drains it. One pump is deliberate: completions are routed in
// dequeue order, which keeps the events of one connection ordered, and every
// hook runs on its own goroutine so the pump never limits concurrency.
type Runtime struct {
	rt      *C.rk_runtime
	cq      C.uint64_t
	opts    Options
	nextTag atomic.Uint64
	ops     [16]opShard
	// Live actor generations keyed by actor handle.
	actors sync.Map
	// Actor host factories keyed by actor name.
	hosts  sync.Map
	pumps  sync.WaitGroup
	closed atomic.Bool
}

var (
	defaultMu   sync.Mutex
	defaultOpts Options
	defaultRT   *Runtime
)

// Configure sets the options the process runtime is created with. It fails
// once the runtime exists.
func Configure(o Options) error {
	defaultMu.Lock()
	defer defaultMu.Unlock()
	if defaultRT != nil {
		return errors.New("rivetkit: runtime already started; configure it before the first use")
	}
	defaultOpts = o
	return nil
}

// Default returns the process runtime, creating it on first use.
func Default() (*Runtime, error) {
	defaultMu.Lock()
	defer defaultMu.Unlock()
	if defaultRT != nil {
		return defaultRT, nil
	}
	rt, err := New(defaultOpts)
	if err != nil {
		return nil, err
	}
	defaultRT = rt
	return rt, nil
}

// New creates a runtime and starts its pump.
func New(o Options) (*Runtime, error) {
	o = withDefaults(o)
	// The archive comes from its own module, so refuse one built for another
	// header before anything is created on it.
	if linked := uint32(C.rk_abi_version()); linked != uint32(C.RK_ABI_VERSION) {
		return nil, fmt.Errorf("rivetkit: the linked librivetkit_ffi has ABI version %d but this module was built against version %d; use the github.com/rivet-dev/rivetkit-go-bindings release that matches this module", linked, uint32(C.RK_ABI_VERSION))
	}
	var rt *C.rk_runtime
	var cerr *C.rk_error
	st := C.rk_runtime_new(C.size_t(o.WorkerThreads), C.size_t(o.MaxBlockingThreads), &rt, &cerr)
	if err := check(st, cerr); err != nil {
		return nil, err
	}
	r := &Runtime{rt: rt, opts: o}
	for i := range r.ops {
		r.ops[i].m = make(map[uint64]chan *Completion)
	}
	var cq C.uint64_t
	st = C.rk_cq_new(rt, C.size_t(o.QueueCapacity), &cq, &cerr)
	if err := check(st, cerr); err != nil {
		C.rk_runtime_free(rt)
		return nil, err
	}
	r.cq = cq
	r.pumps.Add(1)
	go r.pump()
	return r, nil
}

// Close stops the pump and frees the queue and the runtime. It fails while
// handles are still live, so a leak is reported instead of hidden.
func (r *Runtime) Close() error {
	if !r.closed.CompareAndSwap(false, true) {
		return nil
	}
	var cerr *C.rk_error
	if err := check(C.rk_cq_close(r.rt, r.cq, &cerr), cerr); err != nil {
		return err
	}
	r.pumps.Wait()
	if err := check(C.rk_cq_free(r.rt, r.cq, &cerr), cerr); err != nil {
		return err
	}
	if live := C.rk_runtime_live_handles(r.rt); live != 0 {
		return fmt.Errorf("rivetkit: %d handles still live at close", int(live))
	}
	return check(C.rk_runtime_free(r.rt), nil)
}

// LiveHandles reports how many handles the library still holds.
func (r *Runtime) LiveHandles() int {
	return int(C.rk_runtime_live_handles(r.rt))
}

// RegisterHost installs the host factory for actors named `name`.
func (r *Runtime) RegisterHost(name string, factory ActorHostFactory) {
	r.hosts.Store(name, factory)
}

// UnregisterHost removes the factory for `name`.
func (r *Runtime) UnregisterHost(name string) {
	r.hosts.Delete(name)
}

// Tag returns a fresh op tag.
func (r *Runtime) Tag() uint64 {
	return r.nextTag.Add(1)
}

// Wait submits an operation and waits for its completion. `submit` receives
// the tag to pass as `user_data`. When ctx ends first the completion is
// dropped when it arrives and ctx.Err() is returned.
func (r *Runtime) Wait(ctx context.Context, submit func(tag uint64) error) (*Completion, error) {
	return r.WaitWith(ctx, r.Tag(), submit)
}

// WaitWith is Wait with a caller-chosen tag, for operations whose completion
// shares its tag with a stream of later events (subscriptions, status
// watches): the watcher for the stream is installed under the same tag
// before the operation is submitted.
func (r *Runtime) WaitWith(ctx context.Context, tag uint64, submit func(tag uint64) error) (*Completion, error) {
	ch := make(chan *Completion, 1)
	shard := &r.ops[tag%uint64(len(r.ops))]
	shard.mu.Lock()
	shard.m[tag] = ch
	shard.mu.Unlock()
	if err := submit(tag); err != nil {
		shard.mu.Lock()
		delete(shard.m, tag)
		shard.mu.Unlock()
		return nil, err
	}
	select {
	case c := <-ch:
		return c, nil
	case <-ctx.Done():
		shard.mu.Lock()
		delete(shard.m, tag)
		shard.mu.Unlock()
		// The completion may have been delivered between the select and
		// the delete; keep it rather than lose a result that is already here.
		select {
		case c := <-ch:
			return c, nil
		default:
			return nil, ctx.Err()
		}
	}
}

// Op is Wait for operations that complete with an `rk_op_result`.
func (r *Runtime) Op(ctx context.Context, submit func(tag uint64) error) (*OpResult, error) {
	c, err := r.Wait(ctx, submit)
	if err != nil {
		return nil, err
	}
	if c.Status != StatusOK {
		return nil, c.Err
	}
	result, ok := c.Payload.(*OpResult)
	if !ok {
		return nil, &Error{Status: StatusError, Message: fmt.Sprintf("completion %d carried no op result", c.Kind)}
	}
	return result, nil
}

// RegistryOp is Wait for registry operations.
func (r *Runtime) RegistryOp(ctx context.Context, submit func(tag uint64) error) (*Registry, error) {
	c, err := r.Wait(ctx, submit)
	if err != nil {
		return nil, err
	}
	if c.Status != StatusOK {
		return nil, c.Err
	}
	result, ok := c.Payload.(*Registry)
	if !ok {
		return nil, &Error{Status: StatusError, Message: fmt.Sprintf("completion %d carried no registry event", c.Kind)}
	}
	return result, nil
}

func (r *Runtime) completeOp(c *Completion) {
	shard := &r.ops[c.UserData%uint64(len(r.ops))]
	shard.mu.Lock()
	ch, ok := shard.m[c.UserData]
	if ok {
		delete(shard.m, c.UserData)
	}
	shard.mu.Unlock()
	if ok {
		ch <- c
	} else {
		slog.Debug("rivetkit: dropping completion nobody waits for", "kind", int(c.Kind), "tag", c.UserData)
	}
}

func (r *Runtime) pump() {
	defer r.pumps.Done()
	batch := r.opts.Batch
	out := make([]C.rk_completion, batch)
	for {
		var count C.size_t
		var batchID C.uint64_t
		var cerr *C.rk_error
		st := C.rk_cq_wait(r.rt, r.cq, &out[0], C.size_t(batch), 0, &count, &batchID, &cerr)
		if st == C.RK_STATUS_CLOSED {
			return
		}
		if err := check(st, cerr); err != nil {
			slog.Error("rivetkit: completion queue wait failed", "error", err)
			if st == C.RK_STATUS_POISONED {
				return
			}
			continue
		}
		if count == 0 {
			continue
		}
		decoded := make([]*Completion, int(count))
		for i := range decoded {
			decoded[i] = decodeCompletion(&out[i])
		}
		if err := check(C.rk_cq_release(r.rt, r.cq, batchID, &cerr), cerr); err != nil {
			slog.Error("rivetkit: completion batch release failed", "error", err)
		}
		for _, c := range decoded {
			r.route(c)
		}
	}
}

func (r *Runtime) route(c *Completion) {
	switch c.Kind {
	case EvOpComplete, EvRegistry:
		r.completeOp(c)
	case EvActorStarting:
		starting, _ := c.Payload.(*ActorStarting)
		var factory ActorHostFactory
		if starting != nil {
			if f, ok := r.hosts.Load(starting.Name); ok {
				factory = f.(ActorHostFactory)
			}
		}
		if factory == nil {
			name := ""
			if starting != nil {
				name = starting.Name
			}
			slog.Error("rivetkit: actor started for a name with no host", "name", name)
			_ = r.ReplyError(c.Reply, "actor", "not_registered", "no Go actor is registered under "+name, "")
			return
		}
		host := factory(c)
		r.actors.Store(c.Actor, host)
		host.Deliver(c)
	case EvActorEnded:
		host, ok := r.actors.LoadAndDelete(c.Actor)
		if ok {
			host.(ActorHost).Deliver(c)
		} else {
			_ = r.ActorRelease(c.Actor)
		}
	default:
		host, ok := r.actors.Load(c.Actor)
		if !ok {
			slog.Warn("rivetkit: completion for an unknown actor", "kind", int(c.Kind), "actor", c.Actor)
			r.discard(c)
			return
		}
		host.(ActorHost).Deliver(c)
	}
}

// discard answers and releases a completion no host will handle.
func (r *Runtime) discard(c *Completion) {
	if c.Reply != 0 {
		_ = r.ReplyError(c.Reply, "actor", "not_registered", "no Go actor handles this event", "")
	}
	if c.Invocation != 0 {
		_ = r.ActorRelease(c.Invocation)
	}
	if c.Cancel != 0 {
		_ = r.CancelRelease(c.Cancel)
	}
}

// pins keeps Go memory passed inside C-visible structs alive and unmoved for
// one call.
type pins struct {
	p runtime.Pinner
}

func (p *pins) unpin() {
	p.p.Unpin()
}

func (p *pins) str(s string) C.rk_str {
	if len(s) == 0 {
		return C.rk_str{}
	}
	ptr := unsafe.StringData(s)
	p.p.Pin(ptr)
	return C.rk_str{ptr: (*C.char)(unsafe.Pointer(ptr)), len: C.size_t(len(s))}
}

func (p *pins) optStr(s *string) (C.bool, C.rk_str) {
	if s == nil {
		return false, C.rk_str{}
	}
	return true, p.str(*s)
}

func (p *pins) bytes(b []byte) C.rk_bytes {
	if len(b) == 0 {
		return C.rk_bytes{}
	}
	ptr := unsafe.SliceData(b)
	p.p.Pin(ptr)
	return C.rk_bytes{ptr: (*C.uint8_t)(unsafe.Pointer(ptr)), len: C.size_t(len(b))}
}

func (p *pins) headers(headers []Header) (*C.rk_header, C.size_t) {
	if len(headers) == 0 {
		return nil, 0
	}
	views := make([]C.rk_header, len(headers))
	for i, h := range headers {
		views[i] = C.rk_header{name: p.str(h.Name), value: p.str(h.Value)}
	}
	ptr := unsafe.SliceData(views)
	p.p.Pin(ptr)
	return ptr, C.size_t(len(views))
}

func (p *pins) sqlValues(values []SQLValue) (*C.rk_sql_value, C.size_t) {
	if len(values) == 0 {
		return nil, 0
	}
	views := make([]C.rk_sql_value, len(values))
	for i, v := range values {
		views[i] = C.rk_sql_value{
			kind:    uint32(v.Kind),
			integer: C.int64_t(v.Int),
			real:    C.double(v.Float),
			bytes:   p.bytes(v.Bytes),
		}
	}
	ptr := unsafe.SliceData(views)
	p.p.Pin(ptr)
	return ptr, C.size_t(len(views))
}

func copyBytes(b C.rk_bytes) []byte {
	if b.len == 0 || b.ptr == nil {
		return nil
	}
	return bytes.Clone(unsafe.Slice((*byte)(unsafe.Pointer(b.ptr)), int(b.len)))
}

func copyStr(s C.rk_str) string {
	if s.len == 0 || s.ptr == nil {
		return ""
	}
	return string(unsafe.Slice((*byte)(unsafe.Pointer(s.ptr)), int(s.len)))
}

// check turns a status plus optional error into a Go error, freeing the C
// error.
func check(st uint32, cerr *C.rk_error) error {
	if st == C.RK_STATUS_OK {
		if cerr != nil {
			C.rk_error_free(cerr)
		}
		return nil
	}
	return takeError(Status(st), cerr)
}

func takeError(status Status, cerr *C.rk_error) *Error {
	e := &Error{Status: status}
	if cerr != nil {
		e.Group = copyStr(C.rk_error_group(cerr))
		e.Code = copyStr(C.rk_error_code(cerr))
		e.Message = copyStr(C.rk_error_message(cerr))
		e.Metadata = copyStr(C.rk_error_metadata_json(cerr))
		C.rk_error_free(cerr)
	}
	return e
}

// borrowError reads an error the library still owns (a completion's error).
func borrowError(status Status, cerr *C.rk_error) *Error {
	e := &Error{Status: status}
	if cerr != nil {
		e.Group = copyStr(C.rk_error_group(cerr))
		e.Code = copyStr(C.rk_error_code(cerr))
		e.Message = copyStr(C.rk_error_message(cerr))
		e.Metadata = copyStr(C.rk_error_metadata_json(cerr))
	}
	return e
}

func takeBuffer(buf *C.rk_buffer) []byte {
	if buf == nil {
		return nil
	}
	out := copyBytes(C.rk_buffer_bytes(buf))
	C.rk_buffer_free(buf)
	return out
}

func copyHeaders(ptr *C.rk_header, count C.size_t) []Header {
	if count == 0 || ptr == nil {
		return nil
	}
	views := unsafe.Slice(ptr, int(count))
	out := make([]Header, len(views))
	for i, v := range views {
		out[i] = Header{Name: copyStr(v.name), Value: copyStr(v.value)}
	}
	return out
}

func copyHTTPRequest(r *C.rk_http_request) HTTPRequest {
	return HTTPRequest{
		Method:  copyStr(r.method),
		URI:     copyStr(r.uri),
		Headers: copyHeaders(r.headers, r.header_count),
		Body:    copyBytes(r.body),
	}
}

func copyHTTPResponse(r *C.rk_http_response) HTTPResponse {
	return HTTPResponse{
		Status:  int(r.status),
		Headers: copyHeaders(r.headers, r.header_count),
		Body:    copyBytes(r.body),
	}
}

func copySQLResult(r *C.rk_sql_result) SQLResult {
	out := SQLResult{
		RowCount:           int(r.row_count),
		Changes:            int64(r.changes),
		HasLastInsertRowID: bool(r.has_last_insert_row_id),
		LastInsertRowID:    int64(r.last_insert_row_id),
	}
	if r.column_count > 0 && r.columns != nil {
		columns := unsafe.Slice(r.columns, int(r.column_count))
		out.Columns = make([]string, len(columns))
		for i, c := range columns {
			out.Columns[i] = copyStr(c)
		}
	}
	cellCount := int(r.row_count) * int(r.column_count)
	if cellCount > 0 && r.cells != nil {
		cells := unsafe.Slice(r.cells, cellCount)
		out.Cells = make([]SQLValue, cellCount)
		for i, c := range cells {
			out.Cells[i] = SQLValue{
				Kind:  SQLKind(c.kind),
				Int:   int64(c.integer),
				Float: float64(c.real),
				Bytes: copyBytes(c.bytes),
			}
		}
	}
	return out
}

func copyWSMessage(m *C.rk_ws_message) WSMessage {
	return WSMessage{
		Data:            copyBytes(m.data),
		Binary:          bool(m.binary),
		Closed:          bool(m.closed),
		CloseCode:       int(m.close_code),
		CloseReason:     copyStr(m.close_reason),
		HasMessageIndex: bool(m.has_message_index),
		MessageIndex:    uint16(m.message_index),
	}
}

func copyOpResult(r *C.rk_op_result) *OpResult {
	out := &OpResult{
		Kind:     OpKind(r.kind),
		Flag:     bool(r.flag),
		Int:      int64(r.integer),
		HasBytes: bool(r.has_bytes),
		Bytes:    copyBytes(r.bytes),
		JSON:     copyStr(r.json),
		Handle:   uint64(r.handle),
	}
	if r.sql_count > 0 && r.sql != nil {
		results := unsafe.Slice(r.sql, int(r.sql_count))
		out.SQL = make([]SQLResult, len(results))
		for i := range results {
			out.SQL[i] = copySQLResult(&results[i])
		}
	}
	if out.Kind == OpWSMessage {
		out.WS = copyWSMessage(&r.ws_message)
	}
	if out.Kind == OpServerlessResponse {
		out.Response = copyHTTPResponse(&r.response)
	}
	return out
}

func decodeCompletion(c *C.rk_completion) *Completion {
	out := &Completion{
		Kind:       EventKind(c.kind),
		Status:     Status(c.status),
		UserData:   uint64(c.user_data),
		Actor:      uint64(c.actor),
		Invocation: uint64(c.invocation),
		Reply:      uint64(c.reply),
		Cancel:     uint64(c.cancel),
	}
	if out.Status != StatusOK {
		out.Err = borrowError(out.Status, (*C.rk_error)(c.error))
	}
	if c.payload == nil {
		return out
	}
	p := c.payload
	switch out.Kind {
	case EvActorStarting:
		e := (*C.rk_ev_actor_starting)(p)
		out.Payload = &ActorStarting{
			IsNew:    bool(e.is_new),
			HasInput: bool(e.has_input),
			Input:    copyBytes(e.input),
			ActorID:  copyStr(e.actor_id),
			Name:     copyStr(e.name),
			KeyJSON:  copyStr(e.key_json),
			Region:   copyStr(e.region),
		}
	case EvOnMigrate:
		e := (*C.rk_ev_migrate)(p)
		out.Payload = &Migrate{IsNew: bool(e.is_new)}
	case EvOnCreate:
		e := (*C.rk_ev_create)(p)
		out.Payload = &Create{HasInput: bool(e.has_input), Input: copyBytes(e.input)}
	case EvRun:
		e := (*C.rk_ev_run)(p)
		out.Payload = &Run{HasWake: bool(e.has_wake), WakeAt: int64(e.wake_at), WakeRevision: uint64(e.wake_revision)}
	case EvAction:
		e := (*C.rk_ev_action)(p)
		out.Payload = &Action{
			Name:              copyStr(e.name),
			Args:              copyBytes(e.args),
			Conn:              uint64(e.conn),
			HasScheduledFire:  bool(e.has_scheduled_fire),
			ScheduledFireJSON: copyStr(e.scheduled_fire_json),
		}
	case EvOnBeforeActionResponse:
		e := (*C.rk_ev_action_response)(p)
		out.Payload = &ActionResponse{Name: copyStr(e.name), Args: copyBytes(e.args), Output: copyBytes(e.output)}
	case EvOnRequest:
		e := (*C.rk_ev_request)(p)
		out.Payload = &Request{Request: copyHTTPRequest(&e.request)}
	case EvOnQueueSend:
		e := (*C.rk_ev_queue_send)(p)
		out.Payload = &QueueSend{
			Name:       copyStr(e.name),
			Body:       copyBytes(e.body),
			Conn:       uint64(e.conn),
			Wait:       bool(e.wait),
			HasTimeout: bool(e.has_timeout),
			TimeoutMs:  uint64(e.timeout_ms),
			Request:    copyHTTPRequest(&e.request),
		}
	case EvOnWebSocket:
		e := (*C.rk_ev_websocket)(p)
		ws := &WebSocketEvent{Conn: uint64(e.conn), WS: uint64(e.ws), HasRequest: bool(e.has_request)}
		if ws.HasRequest {
			ws.Request = copyHTTPRequest(&e.request)
		}
		out.Payload = ws
	case EvOnBeforeConnect, EvCreateConnState, EvOnConnect, EvOnDisconnectFinal:
		e := (*C.rk_ev_conn)(p)
		conn := &ConnEvent{Conn: uint64(e.conn), Params: copyBytes(e.params), HasRequest: bool(e.has_request)}
		if conn.HasRequest {
			conn.Request = copyHTTPRequest(&e.request)
		}
		out.Payload = conn
	case EvOnBeforeSubscribe:
		e := (*C.rk_ev_subscribe)(p)
		out.Payload = &Subscribe{Conn: uint64(e.conn), EventName: copyStr(e.event_name)}
	case EvSerializeState:
		e := (*C.rk_ev_serialize_state)(p)
		out.Payload = &SerializeState{Reason: SerializeReason(e.reason)}
	case EvWorkflowReplay:
		e := (*C.rk_ev_workflow_replay)(p)
		out.Payload = &WorkflowReplay{HasEntryID: bool(e.has_entry_id), EntryID: copyStr(e.entry_id)}
	case EvActorEnded:
		e := (*C.rk_ev_actor_ended)(p)
		out.Payload = &ActorEnded{Reason: ActorEndReason(e.reason)}
	case EvOpComplete:
		out.Payload = copyOpResult((*C.rk_op_result)(p))
	case EvRegistry:
		e := (*C.rk_ev_registry)(p)
		reg := &Registry{Event: RegistryEvent(e.event), HasInt: bool(e.has_int), Int: int64(e.int_value), HasResponse: bool(e.has_response)}
		if reg.HasResponse {
			reg.Response = copyHTTPResponse(&e.response)
		}
		out.Payload = reg
	case EvCreateState, EvCreateVars, EvOnWake, EvOnBeforeActorStart, EvWorkflowHistory,
		EvOnSleep, EvOnDestroy, EvActorAborted, EvCancelled, EvApplicationRequest:
		// No payload.
	}
	return out
}
