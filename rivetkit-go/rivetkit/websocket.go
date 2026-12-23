package rivetkit

import (
	"context"
	"errors"
	"sync"
)

// ErrWebSocketClosed is returned by ReadMessage once the socket is closed.
var ErrWebSocketClosed = errors.New("rivetkit: websocket closed")

// MessageKind is the kind of a websocket frame.
type MessageKind int

const (
	TextMessage MessageKind = iota
	BinaryMessage
)

// WebSocket is a raw websocket connection handed to OnWebSocket. It
// outlives the hook: read from it in a goroutine and close it when done.
type WebSocket struct {
	core   *actorCore
	handle uint64
	once   sync.Once
	closed bool
	code   int
	reason string
	// index is the gateway's message index of the last frame ReadMessage
	// returned, when the socket is hibernatable.
	index    uint16
	hasIndex bool
}

func newWebSocket(core *actorCore, handle uint64) *WebSocket {
	return &WebSocket{core: core, handle: handle}
}

// ReadMessage blocks until the next frame arrives or the socket closes.
// After the close it returns ErrWebSocketClosed; CloseStatus has the code.
func (w *WebSocket) ReadMessage(ctx context.Context) (MessageKind, []byte, error) {
	if w.closed {
		return 0, nil, ErrWebSocketClosed
	}
	result, err := w.core.rt.Op(ctx, func(tag uint64) error {
		return w.core.rt.WSRecv(w.handle, tag)
	})
	if err != nil {
		return 0, nil, err
	}
	if result.WS.Closed {
		w.closed = true
		w.code = result.WS.CloseCode
		w.reason = result.WS.CloseReason
		w.release()
		return 0, nil, ErrWebSocketClosed
	}
	w.hasIndex = result.WS.HasMessageIndex
	w.index = result.WS.MessageIndex
	if result.WS.Binary {
		return BinaryMessage, result.WS.Data, nil
	}
	return TextMessage, result.WS.Data, nil
}

// MessageIndex is the gateway's index of the frame the last ReadMessage
// returned. It is only present on hibernatable sockets, where a handler
// that persists its own progress uses it to know how far it has caught up
// after a wake.
func (w *WebSocket) MessageIndex() (index uint16, ok bool) {
	return w.index, w.hasIndex
}

// CloseStatus is the close code and reason once ReadMessage reported the
// close.
func (w *WebSocket) CloseStatus() (code int, reason string) {
	return w.code, w.reason
}

// WriteMessage sends one frame. Text frames must be valid UTF-8.
func (w *WebSocket) WriteMessage(kind MessageKind, data []byte) error {
	return w.core.rt.WSSend(w.handle, data, kind == BinaryMessage)
}

// Close sends a close frame; code of zero omits the code.
func (w *WebSocket) Close(ctx context.Context, code int, reason string) error {
	var codePtr *int
	if code != 0 {
		codePtr = &code
	}
	var reasonPtr *string
	if reason != "" {
		reasonPtr = &reason
	}
	_, err := w.core.rt.Op(ctx, func(tag uint64) error {
		return w.core.rt.WSClose(w.handle, codePtr, reasonPtr, tag)
	})
	return err
}

// release returns the handle to the runtime once.
func (w *WebSocket) release() {
	w.once.Do(func() {
		_ = w.core.rt.WSRelease(w.handle)
	})
}
