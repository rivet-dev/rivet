//go:build !rivetkit_dev && linux && arm64 && !musl

package ffi

// The prebuilt archive for linux-arm64 and the system libraries it needs; see cgo.go.
import _ "github.com/rivet-dev/rivetkit-go-bindings/linux-arm64/v3"
