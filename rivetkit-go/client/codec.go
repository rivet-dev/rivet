package client

import (
	"encoding/json"
	"errors"
	"fmt"
	"reflect"
	"strconv"

	"github.com/fxamacker/cbor/v2"

	"github.com/rivet-dev/rivetkit-go/v3/internal/abi"
)

// Encoding is the wire encoding for action arguments, results and
// connection messages. The default is CBOR; JSON is for debugging.
type Encoding int

const (
	EncodingCBOR Encoding = iota
	EncodingJSON
)

func (e Encoding) String() string {
	if e == EncodingJSON {
		return "json"
	}
	return "cbor"
}

// codec marshals the client protocol in one encoding. The messages are the
// same shape in both: the Rust and TypeScript clients encode a JSON-like value
// as JSON or CBOR, with `{"body": {"tag": ..., "val": ...}}` envelopes on the
// connection and `{"args": [...]}` / `{"output": ...}` bodies over HTTP.
type codec interface {
	encoding() Encoding
	marshal(v any) ([]byte, error)
	unmarshal(data []byte, v any) error
}

var (
	cborEnc cbor.EncMode
	cborDec cbor.DecMode
)

func init() {
	var err error
	cborEnc, err = cbor.EncOptions{NilContainers: cbor.NilContainerAsEmpty}.EncMode()
	if err != nil {
		panic(fmt.Sprintf("client: cbor encoder options: %v", err))
	}
	// Maps decoded into `any` become map[string]any, the JSON shape, so a
	// value a caller does not type further still marshals as JSON.
	cborDec, err = cbor.DecOptions{DefaultMapType: reflect.TypeOf(map[string]any(nil))}.DecMode()
	if err != nil {
		panic(fmt.Sprintf("client: cbor decoder options: %v", err))
	}
}

type cborCodec struct{}

func (cborCodec) encoding() Encoding                 { return EncodingCBOR }
func (cborCodec) marshal(v any) ([]byte, error)      { return cborEnc.Marshal(v) }
func (cborCodec) unmarshal(data []byte, v any) error { return cborDec.Unmarshal(data, v) }

type jsonCodec struct{}

func (jsonCodec) encoding() Encoding                 { return EncodingJSON }
func (jsonCodec) marshal(v any) ([]byte, error)      { return json.Marshal(v) }
func (jsonCodec) unmarshal(data []byte, v any) error { return json.Unmarshal(data, v) }

func codecFor(e Encoding) codec {
	if e == EncodingJSON {
		return jsonCodec{}
	}
	return cborCodec{}
}

// rawValue keeps an encoded value as bytes in either encoding, so an
// envelope can be decoded in two steps: the tag first, then the payload the
// tag names.
type rawValue []byte

func (r rawValue) MarshalJSON() ([]byte, error) {
	if r == nil {
		return []byte("null"), nil
	}
	return r, nil
}

func (r *rawValue) UnmarshalJSON(data []byte) error {
	*r = append((*r)[:0], data...)
	return nil
}

func (r rawValue) MarshalCBOR() ([]byte, error) {
	if r == nil {
		return []byte{0xf6}, nil
	}
	return r, nil
}

func (r *rawValue) UnmarshalCBOR(data []byte) error {
	*r = append((*r)[:0], data...)
	return nil
}

// wireU64 is a u64 that TypeScript may send as a `["$BigInt", "123"]` pair
// when it does not fit a JavaScript number.
type wireU64 uint64

func (w *wireU64) UnmarshalJSON(data []byte) error {
	var number json.Number
	if err := json.Unmarshal(data, &number); err == nil {
		n, err := strconv.ParseUint(number.String(), 10, 64)
		if err != nil {
			return fmt.Errorf("client: %s is not an unsigned integer", number)
		}
		*w = wireU64(n)
		return nil
	}
	var pair []string
	if err := json.Unmarshal(data, &pair); err != nil || len(pair) != 2 || pair[0] != "$BigInt" {
		return errors.New("client: invalid unsigned integer")
	}
	n, err := strconv.ParseUint(pair[1], 10, 64)
	if err != nil {
		return fmt.Errorf("client: parse bigint: %w", err)
	}
	*w = wireU64(n)
	return nil
}

func (w *wireU64) UnmarshalCBOR(data []byte) error {
	var n uint64
	if err := cborDec.Unmarshal(data, &n); err != nil {
		return err
	}
	*w = wireU64(n)
	return nil
}

// Connection protocol messages. Field names match the TypeScript protocol.

type envelope struct {
	Body envelopeBody `json:"body"`
}

type envelopeBody struct {
	Tag string   `json:"tag"`
	Val rawValue `json:"val"`
}

type actionRequest struct {
	ID   uint64 `json:"id"`
	Name string `json:"name"`
	Args []any  `json:"args"`
}

type subscriptionRequest struct {
	EventName string `json:"eventName"`
	Subscribe bool   `json:"subscribe"`
}

type initMessage struct {
	ActorID         string  `json:"actorId"`
	ConnectionID    string  `json:"connectionId"`
	ConnectionToken *string `json:"connectionToken"`
}

type errorMessage struct {
	Group    string   `json:"group"`
	Code     string   `json:"code"`
	Message  string   `json:"message"`
	Metadata rawValue `json:"metadata"`
	ActionID *wireU64 `json:"actionId"`
}

type actionResponse struct {
	ID     wireU64  `json:"id"`
	Output rawValue `json:"output"`
}

type eventMessage struct {
	Name string   `json:"name"`
	Args rawValue `json:"args"`
}

func encodeEnvelope(c codec, tag string, val any) ([]byte, error) {
	payload, err := c.marshal(val)
	if err != nil {
		return nil, err
	}
	return c.marshal(envelope{Body: envelopeBody{Tag: tag, Val: payload}})
}

func decodeEnvelope(c codec, data []byte) (envelopeBody, error) {
	var env envelope
	if err := c.unmarshal(data, &env); err != nil {
		return envelopeBody{}, fmt.Errorf("client: decode connection message: %w", err)
	}
	if env.Body.Tag == "" {
		return envelopeBody{}, errors.New("client: connection message has no tag")
	}
	return env.Body, nil
}

// HTTP bodies.

func encodeActionRequest(c codec, args []any) ([]byte, error) {
	if args == nil {
		args = []any{}
	}
	return c.marshal(struct {
		Args []any `json:"args"`
	}{Args: args})
}

func decodeActionResponse(c codec, data []byte) (rawValue, error) {
	var body struct {
		Output rawValue `json:"output"`
	}
	if err := c.unmarshal(data, &body); err != nil {
		return nil, fmt.Errorf("client: decode action response: %w", err)
	}
	if body.Output == nil {
		return nil, errors.New("client: action response missing output")
	}
	return body.Output, nil
}

// decodeHTTPError reads a structured error body. Routing errors from the
// gateway are JSON whatever the client encoding, so JSON is tried after the
// configured codec.
func decodeHTTPError(c codec, data []byte) (*Error, bool) {
	var body struct {
		Group    string   `json:"group"`
		Code     string   `json:"code"`
		Message  string   `json:"message"`
		Metadata rawValue `json:"metadata"`
	}
	tried := []codec{c}
	if c.encoding() != EncodingJSON {
		tried = append(tried, jsonCodec{})
	}
	for _, codec := range tried {
		if err := codec.unmarshal(data, &body); err != nil || body.Code == "" {
			continue
		}
		return &Error{
			Status:   abi.StatusError,
			Group:    body.Group,
			Code:     body.Code,
			Message:  body.Message,
			Metadata: metadataJSON(codec, body.Metadata),
		}, true
	}
	return nil, false
}

// metadataJSON renders error metadata as the JSON text rivetkit.Error
// carries, whatever encoding it arrived in.
func metadataJSON(c codec, raw rawValue) string {
	if len(raw) == 0 {
		return ""
	}
	if c.encoding() == EncodingJSON {
		if string(raw) == "null" {
			return ""
		}
		return string(raw)
	}
	var value any
	if err := c.unmarshal(raw, &value); err != nil || value == nil {
		return ""
	}
	text, err := json.Marshal(value)
	if err != nil {
		return ""
	}
	return string(text)
}

// RawResult is an action result still in its wire encoding.
type RawResult struct {
	codec codec
	data  []byte
}

// Decode unmarshals the result into v.
func (r RawResult) Decode(v any) error {
	if r.codec == nil {
		return errors.New("client: empty result")
	}
	return r.codec.unmarshal(r.data, v)
}

// RawEvent is an event delivery still in its wire encoding: the event name
// and its argument list.
type RawEvent struct {
	// Name is the event's wire name.
	Name  string
	codec codec
	args  []rawValue
}

// Len is the number of arguments the event carried; one for events emitted
// by Go and Rust actors.
func (e RawEvent) Len() int { return len(e.args) }

// Decode unmarshals the first argument into v, the payload for events from
// Go and Rust actors.
func (e RawEvent) Decode(v any) error {
	return e.DecodeArg(0, v)
}

// DecodeArg unmarshals the argument at index i into v.
func (e RawEvent) DecodeArg(i int, v any) error {
	if i < 0 || i >= len(e.args) {
		return fmt.Errorf("client: event %s has %d arguments, no index %d", e.Name, len(e.args), i)
	}
	return e.codec.unmarshal(e.args[i], v)
}

// eventArgs splits the encoded argument array of an event. A payload that is
// not an array is one argument, as the other clients read it.
func eventArgs(c codec, raw rawValue) []rawValue {
	var args []rawValue
	if err := c.unmarshal(raw, &args); err == nil {
		return args
	}
	return []rawValue{raw}
}

// errorFromMessage turns a connection error message into a rivetkit.Error.
func errorFromMessage(c codec, msg errorMessage) *Error {
	return &Error{
		Status:   abi.StatusError,
		Group:    msg.Group,
		Code:     msg.Code,
		Message:  msg.Message,
		Metadata: metadataJSON(c, msg.Metadata),
	}
}
