package abi

import (
	"errors"
	"fmt"
	"reflect"
	"runtime"
	"strings"
	"unicode"
	"unicode/utf8"
)

// Positional marks an argument struct whose fields are the action's argument
// list, in declaration order, the way a Rust tuple struct is. Embed it:
//
//	type MoveArgs struct {
//		rivetkit.Positional
//		X, Y int64
//	}
type Positional struct{}

var positionalType = reflect.TypeOf(Positional{})

// Shape is how an action's Go argument or result type maps onto the wire,
// which is always an array of arguments. It mirrors the Rust crate's
// `encode_positional` and `decode_positional`.
type Shape int

const (
	// ShapeUnit is `struct{}`: no arguments, the array is empty.
	ShapeUnit Shape = iota
	// ShapePositional is a struct embedding Positional: one array element per
	// field, exact length.
	ShapePositional
	// ShapeSpread is a slice or array (other than bytes): its elements are the
	// arguments.
	ShapeSpread
	// ShapeSingle is anything else: one array element holding the value.
	ShapeSingle
)

// ShapeOf classifies t. For ShapePositional it also returns the indexes of
// the fields that take arguments, skipping the marker and unexported fields.
func ShapeOf(t reflect.Type) (Shape, []int) {
	for t.Kind() == reflect.Pointer {
		t = t.Elem()
	}
	switch t.Kind() {
	case reflect.Struct:
		if t.NumField() == 0 {
			return ShapeUnit, nil
		}
		var fields []int
		positional := false
		for i := 0; i < t.NumField(); i++ {
			f := t.Field(i)
			if f.Anonymous && f.Type == positionalType {
				positional = true
				continue
			}
			if !f.IsExported() {
				continue
			}
			fields = append(fields, i)
		}
		if positional {
			return ShapePositional, fields
		}
		return ShapeSingle, nil
	case reflect.Slice, reflect.Array:
		if t.Elem().Kind() == reflect.Uint8 {
			return ShapeSingle, nil
		}
		return ShapeSpread, nil
	}
	return ShapeSingle, nil
}

// ArgList turns an action argument value into the list of wire arguments,
// following ShapeOf.
func ArgList(in any) ([]any, error) {
	if in == nil {
		return []any{}, nil
	}
	v := reflect.ValueOf(in)
	shape, fields := ShapeOf(v.Type())
	for v.Kind() == reflect.Pointer {
		if v.IsNil() {
			return nil, errors.New("rivetkit: nil pointer passed as action arguments")
		}
		v = v.Elem()
	}
	switch shape {
	case ShapeUnit:
		return []any{}, nil
	case ShapePositional:
		out := make([]any, 0, len(fields))
		for _, i := range fields {
			out = append(out, v.Field(i).Interface())
		}
		return out, nil
	case ShapeSpread:
		out := make([]any, v.Len())
		for i := range out {
			out[i] = v.Index(i).Interface()
		}
		return out, nil
	}
	return []any{in}, nil
}

// ErrMethodValue is returned for a bound method value such as `c.Increment`,
// which compiles to a wrapper whose symbol does not name the method.
var ErrMethodValue = errors.New("a method value was passed; pass the method expression, for example (*Counter).Increment")

// MethodWireName derives an action or hook's wire name from a method
// expression such as `(*Counter).Increment`: the method's own name with its
// first letter lowercased. Anything that is not a method expression is an
// error, so a closure or a bound method value cannot be registered by
// accident.
func MethodWireName(fn any) (string, error) {
	v := reflect.ValueOf(fn)
	if v.Kind() != reflect.Func || v.IsNil() {
		return "", fmt.Errorf("rivetkit: %T is not a function", fn)
	}
	rf := runtime.FuncForPC(v.Pointer())
	if rf == nil {
		return "", errors.New("rivetkit: function has no symbol; pass a method expression such as (*Counter).Increment")
	}
	symbol := rf.Name()
	if strings.HasSuffix(symbol, "-fm") {
		return "", fmt.Errorf("rivetkit: %s: %w", symbol, ErrMethodValue)
	}
	// Symbols look like `pkg/path.(*Type).Method`, `pkg/path.Type.Method`, or
	// `pkg/path.(*Type[...]).Method` for generic receivers. Drop the package
	// path first, then split the receiver from the method.
	name := symbol
	if i := strings.LastIndex(name, "/"); i >= 0 {
		name = name[i+1:]
	}
	parts := strings.Split(name, ".")
	if len(parts) < 3 {
		return "", fmt.Errorf("rivetkit: %s is not a method; pass a method expression such as (*Counter).Increment", symbol)
	}
	method := parts[len(parts)-1]
	receiver := parts[len(parts)-2]
	if method == "" || !isIdentifier(method) || strings.HasPrefix(method, "func") && isDigits(strings.TrimPrefix(method, "func")) {
		return "", fmt.Errorf("rivetkit: %s is not a method; pass a method expression such as (*Counter).Increment", symbol)
	}
	if receiver == "" || strings.HasPrefix(receiver, "func") && isDigits(strings.TrimPrefix(receiver, "func")) {
		return "", fmt.Errorf("rivetkit: %s is not a method; pass a method expression such as (*Counter).Increment", symbol)
	}
	return WireName(method), nil
}

// WireName lowercases the first letter of a Go method name: Increment is
// `increment`, GetHTTPStats is `getHTTPStats`.
func WireName(method string) string {
	r, size := utf8.DecodeRuneInString(method)
	if r == utf8.RuneError {
		return method
	}
	return string(unicode.ToLower(r)) + method[size:]
}

func isIdentifier(s string) bool {
	for i, r := range s {
		if r == '_' || unicode.IsLetter(r) || (i > 0 && unicode.IsDigit(r)) {
			continue
		}
		return false
	}
	return s != ""
}

func isDigits(s string) bool {
	if s == "" {
		return false
	}
	for _, r := range s {
		if !unicode.IsDigit(r) {
			return false
		}
	}
	return true
}
