//go:build !rivetkit_dev && darwin && amd64

package ffi

// The prebuilt archive for darwin-amd64 and the system libraries it needs; see cgo.go.
import _ "github.com/rivet-dev/rivetkit-go-bindings/darwin-amd64/v3"
