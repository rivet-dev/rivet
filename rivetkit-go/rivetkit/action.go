package rivetkit

import (
	"fmt"
	"reflect"

	"github.com/fxamacker/cbor/v2"

	"github.com/rivet-dev/rivetkit-go/v3/internal/abi"
)

// Binding is one action of an actor type A: its wire name and the method that
// handles it. Build one with Action.
type Binding[A any] struct {
	name   string
	handle func(actor A, ctx *Context, args []byte) ([]byte, error)
}

// Name is the action's wire name.
func (b Binding[A]) Name() string { return b.name }

// Action registers a method as an action:
//
//	rivetkit.Action((*Counter).Increment)
//
// Every action has the signature `func (a *A) M(ctx *rivetkit.Context, in In)
// (Out, error)`. The wire name is the method name with its first letter
// lowercased, so clients in every language call `increment`. Use `struct{}`
// for In when the action takes nothing and for Out when it returns nothing.
//
// Action panics when given anything other than a method expression, such as
// a closure or a bound method value, because only a method has the symbol the
// wire name comes from. Defs are package-level values, so that surfaces when
// the program starts.
func Action[A, In, Out any](m func(A, *Context, In) (Out, error)) Binding[A] {
	name, err := abi.MethodWireName(m)
	if err != nil {
		panic(err.Error())
	}
	return Binding[A]{
		name: name,
		handle: func(actor A, ctx *Context, args []byte) ([]byte, error) {
			var in In
			if err := decodeArgs(args, &in); err != nil {
				return nil, NewError("actor", "invalid_action_args", err.Error())
			}
			out, err := m(actor, ctx, in)
			if err != nil {
				return nil, err
			}
			return encodeResult(out)
		},
	}
}

// Actions collects bindings for ActorDef.Actions, inferring the actor type.
func Actions[A any](bindings ...Binding[A]) []Binding[A] {
	return bindings
}

// Event is an event payload. The payload type names its event:
//
//	type NewCountEvent struct {
//		Count int64 `json:"count"`
//	}
//
//	func (NewCountEvent) EventName() string { return "newCount" }
//
// Context.Emit and Conn.Send take the value, and a client subscribes with the
// type alone, so the name is written once.
type Event interface {
	EventName() string
}

// Events collects event payloads for ActorDef.Events; the zero value of each
// payload type is enough.
func Events(events ...Event) []Event {
	return events
}

// Positional marks an argument struct whose fields are the action's argument
// list, in declaration order, with the array length checked exactly. It is
// the Go form of a Rust tuple struct and matches a TypeScript action that
// takes several parameters:
//
//	type MoveArgs struct {
//		rivetkit.Positional
//		X, Y int64
//	}
type Positional = abi.Positional

// RawArgs is the argument list exactly as the caller sent it, for an action
// that decodes its own arguments.
type RawArgs []any

// decodeArgs reads the argument array core delivers into an action's In
// type, following the same rules as the Rust crate's decode_positional: a
// `struct{}` takes no arguments, a Positional struct takes one per field, a
// slice takes them all, and anything else takes exactly one.
func decodeArgs(data []byte, out any) error {
	var items []cbor.RawMessage
	if len(data) > 0 {
		if err := decMode.Unmarshal(data, &items); err != nil {
			return fmt.Errorf("rivetkit: action arguments are not an array: %w", err)
		}
	}
	target := reflect.ValueOf(out).Elem()
	shape, fields := abi.ShapeOf(target.Type())
	switch shape {
	case abi.ShapeUnit:
		if len(items) != 0 {
			return fmt.Errorf("rivetkit: action takes no arguments, got %d", len(items))
		}
		return nil
	case abi.ShapePositional:
		if len(items) != len(fields) {
			return fmt.Errorf("rivetkit: action takes %d arguments, got %d", len(fields), len(items))
		}
		for i, index := range fields {
			field := target.Field(index)
			if err := decMode.Unmarshal(items[i], field.Addr().Interface()); err != nil {
				return fmt.Errorf("rivetkit: argument %d (%s): %w", i, target.Type().Field(index).Name, err)
			}
		}
		return nil
	case abi.ShapeSpread:
		if len(items) == 0 {
			return nil
		}
		return decMode.Unmarshal(data, out)
	}
	if len(items) != 1 {
		return fmt.Errorf("rivetkit: action takes 1 argument, got %d", len(items))
	}
	return decMode.Unmarshal(items[0], out)
}

// encodeArgs is the inverse of decodeArgs, for arguments this process sends:
// scheduled actions and client calls that travel as CBOR.
func encodeArgs(in any) ([]byte, error) {
	list, err := abi.ArgList(in)
	if err != nil {
		return nil, err
	}
	return encMode.Marshal(list)
}

// encodeResult encodes an action's result. A `struct{}` result encodes as
// null, which is what a Rust `()` and a TypeScript `void` action return.
func encodeResult(out any) ([]byte, error) {
	if shape, _ := abi.ShapeOf(reflect.TypeOf(out)); shape == abi.ShapeUnit {
		return []byte{0xf6}, nil
	}
	return encMode.Marshal(out)
}
