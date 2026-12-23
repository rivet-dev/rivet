// Package rivetkit is the Go API for building Rivet Actors on the RivetKit
// runtime. It mirrors the Rust `rivetkit` crate: an actor is a Go value a
// constructor builds per generation, its actions are methods listed in its
// definition, its durable data lives in the actor's SQLite database, and its
// events are payload types that name themselves.
//
// The runtime itself is `rivetkit-core`, reached through its C ABI; every
// lifecycle decision (ordering, timeouts, sleep, shutdown) is made there.
// This package has no cgo. A program that serves actors links the runtime by
// importing github.com/rivet-dev/rivetkit-go/v3/host for its side effect.
package rivetkit

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"sync"

	"github.com/fxamacker/cbor/v2"

	"github.com/rivet-dev/rivetkit-go/v3/internal/abi"
)

// Options tunes the process runtime. Configure must run before any actor is
// served or any client is created.
type Options struct {
	// Tokio worker threads; zero lets Tokio choose.
	WorkerThreads int
	// Tokio blocking threads; zero lets Tokio choose.
	MaxBlockingThreads int
	// Completion queue capacity; zero means 4096.
	QueueCapacity int
}

// Configure applies Options to the process runtime. It fails once the
// runtime has started.
func Configure(o Options) error {
	return abi.Configure(abi.Options{
		WorkerThreads:      o.WorkerThreads,
		MaxBlockingThreads: o.MaxBlockingThreads,
		QueueCapacity:      o.QueueCapacity,
	})
}

var (
	tracingMu     sync.Mutex
	tracingFormat *abi.TracingFormat
)

// initTracing installs the runtime subscriber once; a second call with a
// different destination is an error because the first one is permanent.
func initTracing(filter string, format abi.TracingFormat) error {
	tracingMu.Lock()
	defer tracingMu.Unlock()
	if tracingFormat != nil {
		if *tracingFormat != format {
			return errors.New("rivetkit: tracing is already initialised with a different destination")
		}
		return nil
	}
	if abi.InitTracing == nil {
		return abi.ErrNoHost
	}
	if err := abi.InitTracing(filter, format); err != nil {
		return err
	}
	tracingFormat = &format
	return nil
}

// InitTracing installs the runtime's log subscriber on stderr. `filter`
// uses `RUST_LOG` directive syntax and empty means `info`. Calling it more
// than once with the same destination is harmless.
func InitTracing(filter string, json bool) error {
	format := abi.TracingFormatText
	if json {
		format = abi.TracingFormatJSON
	}
	return initTracing(filter, format)
}

// InitTracingSlog routes the runtime's logs to logger instead of stderr, so
// Rust and Go logs share one output. Each record becomes one log call with
// the Rust target as the `target` attribute and the record's structured
// fields as attributes. Records are dropped, and counted on the
// `rivetkit_ffi_log_shed_total` metric, if the logger falls far behind.
func InitTracingSlog(filter string, logger *slog.Logger) error {
	if logger == nil {
		logger = slog.Default()
	}
	if err := initTracing(filter, abi.TracingFormatHost); err != nil {
		return err
	}
	rt, err := abi.Default()
	if err != nil {
		return err
	}
	go forwardLogs(rt, logger)
	return nil
}

type logRecord struct {
	Level   string                     `json:"level"`
	Target  string                     `json:"target"`
	Message string                     `json:"message"`
	Fields  map[string]json.RawMessage `json:"fields"`
}

// forwardLogs pulls records one at a time for the life of the runtime.
func forwardLogs(rt abi.Runtime, logger *slog.Logger) {
	ctx := context.Background()
	for {
		result, err := rt.Op(ctx, func(tag uint64) error { return rt.LogRecv(tag) })
		if err != nil || result.Kind != abi.OpJSON {
			return
		}
		var record logRecord
		if err := json.Unmarshal([]byte(result.JSON), &record); err != nil {
			continue
		}
		attrs := make([]slog.Attr, 0, len(record.Fields)+1)
		attrs = append(attrs, slog.String("target", record.Target))
		for name, raw := range record.Fields {
			var value any
			if err := json.Unmarshal(raw, &value); err != nil {
				value = string(raw)
			}
			attrs = append(attrs, slog.Any(name, value))
		}
		logger.LogAttrs(ctx, slogLevel(record.Level), record.Message, attrs...)
	}
}

// slogLevel maps tracing levels onto slog's; TRACE sits below Debug.
func slogLevel(level string) slog.Level {
	switch level {
	case "TRACE":
		return slog.LevelDebug - 4
	case "DEBUG":
		return slog.LevelDebug
	case "WARN":
		return slog.LevelWarn
	case "ERROR":
		return slog.LevelError
	default:
		return slog.LevelInfo
	}
}

// Error is the structured error that crosses every boundary: between an
// actor and its clients, and from the runtime to Go code. Group and Code are
// stable identifiers, Message is for humans, Metadata is JSON or empty.
//
// Return one from an action to send a structured error to the caller. Only
// the "user" group reaches clients with its message and metadata intact:
// every other group is reserved for the runtime, and the runtime masks its
// message. Any error that is not an Error is sanitized into an internal
// error.
type Error = abi.Error

// UserErrorGroup is the group of errors an actor defines for its clients.
const UserErrorGroup = "user"

// NewUserError builds an error in the "user" group, which clients receive
// with its code, message and metadata intact.
func NewUserError(code, message string) *Error {
	return NewError(UserErrorGroup, code, message)
}

// NewError builds a structured error in any group. Use NewUserError for
// errors clients should see; other groups are masked by the runtime.
func NewError(group, code, message string) *Error {
	return &Error{Status: abi.StatusError, Group: group, Code: code, Message: message}
}

// NewErrorWithMetadata builds a structured error carrying JSON metadata.
func NewErrorWithMetadata(group, code, message, metadataJSON string) *Error {
	return &Error{Status: abi.StatusError, Group: group, Code: code, Message: message, Metadata: metadataJSON}
}

// IsError reports whether err is a structured Error with the given group and
// code.
func IsError(err error, group, code string) bool {
	var e *Error
	if !errors.As(err, &e) {
		return false
	}
	return e.Group == group && e.Code == code
}

var (
	encMode cbor.EncMode
	decMode cbor.DecMode
)

func init() {
	var err error
	// A nil slice or map encodes as an empty container, like a Rust Vec or
	// HashMap, so Go zero values round-trip with other languages.
	encMode, err = cbor.EncOptions{NilContainers: cbor.NilContainerAsEmpty}.EncMode()
	if err != nil {
		panic(fmt.Sprintf("rivetkit: cbor encoder options: %v", err))
	}
	decMode, err = cbor.DecOptions{}.DecMode()
	if err != nil {
		panic(fmt.Sprintf("rivetkit: cbor decoder options: %v", err))
	}
}

// Encode marshals a value with the runtime's CBOR encoder.
func Encode(v any) ([]byte, error) {
	return encMode.Marshal(v)
}

// Decode unmarshals CBOR produced by Encode or by another RivetKit runtime.
func Decode(data []byte, v any) error {
	return decMode.Unmarshal(data, v)
}
