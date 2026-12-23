package client

import (
	"context"
	"fmt"
	"reflect"

	"github.com/rivet-dev/rivetkit-go/v3/internal/abi"
	"github.com/rivet-dev/rivetkit-go/v3/rivetkit"
)

// RawTarget is anything an action can be called on by name: a Handle, a
// Conn, or their typed forms.
type RawTarget interface {
	// Action calls `name` with the given argument list and returns the
	// result in its wire encoding.
	Action(ctx context.Context, name string, args []any) (RawResult, error)
}

// Target is a RawTarget for the actor type A: an ActorHandle[A], a
// Connection[A], or a test harness actor. Call accepts only targets whose
// type matches the method it is given.
type Target[A any] interface {
	RawTarget
	// Def is the definition the target was made from.
	Def() rivetkit.Def[A]
}

// Subscriber is anything events can be subscribed on: a Conn or a
// Connection.
type Subscriber interface {
	// Subscribe registers `fn` for every delivery of the named event.
	Subscribe(ctx context.Context, name string, fn func(RawEvent)) (*Subscription, error)
}

// Call invokes an action on target. The action is the actor's own method,
// given as a method expression, which fixes the argument and result types and
// names the action on the wire:
//
//	count, err := client.Call(ctx, counter, (*helloworld.Counter).Increment, helloworld.IncrementArgs{Amount: 1})
//
// A method of another actor type does not compile against the target. The
// argument is encoded the way the actor decodes it: a `struct{}` sends no
// arguments, a rivetkit.Positional struct sends one per field, a slice sends
// its elements, and anything else is the single argument.
func Call[A, In, Out any](ctx context.Context, target Target[A], method func(A, *rivetkit.Context, In) (Out, error), in In) (Out, error) {
	var out Out
	name, err := abi.MethodWireName(method)
	if err != nil {
		return out, err
	}
	list, err := abi.ArgList(in)
	if err != nil {
		return out, fmt.Errorf("client: encode %s arguments: %w", name, err)
	}
	return callList[Out](ctx, target, name, list)
}

// CallRaw invokes an action by its wire name, for actors defined in another
// language or addressed through an untyped Handle. The arguments are sent as
// given, one array element each, and the result is decoded into Out.
func CallRaw[Out any](ctx context.Context, target RawTarget, action string, args ...any) (Out, error) {
	if args == nil {
		args = []any{}
	}
	return callList[Out](ctx, target, action, args)
}

func callList[Out any](ctx context.Context, target RawTarget, name string, args []any) (Out, error) {
	var out Out
	result, err := target.Action(ctx, name, args)
	if err != nil {
		return out, err
	}
	if shape, _ := abi.ShapeOf(reflect.TypeFor[Out]()); shape == abi.ShapeUnit {
		return out, nil
	}
	if err := result.Decode(&out); err != nil {
		return out, fmt.Errorf("client: decode %s result: %w", name, err)
	}
	return out, nil
}

// On subscribes to an event by its payload type:
//
//	sub, err := client.On(ctx, conn, func(e helloworld.NewCountEvent) { ... })
//
// The event name comes from the payload's EventName method, so nothing is
// spelled twice. Callbacks run in order on one goroutine per connection, so
// a callback may call back into the client.
func On[E rivetkit.Event](ctx context.Context, conn Subscriber, fn func(E)) (*Subscription, error) {
	var zero E
	return OnRaw(ctx, conn, zero.EventName(), fn)
}

// OnRaw subscribes to an event by its wire name with a payload type of the
// caller's choosing, for events of actors defined in another language.
func OnRaw[T any](ctx context.Context, conn Subscriber, event string, fn func(T)) (*Subscription, error) {
	return conn.Subscribe(ctx, event, func(raw RawEvent) {
		var value T
		if err := raw.Decode(&value); err != nil {
			return
		}
		fn(value)
	})
}
