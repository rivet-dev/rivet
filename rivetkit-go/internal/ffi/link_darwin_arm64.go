//go:build !rivetkit_dev && darwin && arm64

package ffi

// The prebuilt archive for darwin-arm64 and the system libraries it needs; see cgo.go.
import _ "github.com/rivet-dev/rivetkit-go-bindings/darwin-arm64/v3"
