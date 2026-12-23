//go:build !rivetkit_dev && linux && amd64 && musl

package ffi

// The prebuilt archive for linux-amd64-musl and the system libraries it needs; see cgo.go.
import _ "github.com/rivet-dev/rivetkit-go-bindings/linux-amd64-musl/v3"
