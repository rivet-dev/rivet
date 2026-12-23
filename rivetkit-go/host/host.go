// Package host links the RivetKit runtime into a program. It is the only
// package of the module that a server binary must import for its side effect:
//
//	import _ "github.com/rivet-dev/rivetkit-go/v3/host"
//
// Importing it compiles the cgo layer and the native library, and makes
// rivetkit.Registry.Start, rivetkit.InitTracing and the other runtime entry
// points work. Actor packages import only rivetkit, which has no cgo, so a
// program that merely defines actors or calls them with the client stays
// pure Go until it imports this package.
package host

import (
	"github.com/rivet-dev/rivetkit-go/v3/internal/abi"
	"github.com/rivet-dev/rivetkit-go/v3/internal/ffi"
)

func init() {
	abi.DefaultRuntime = func() (abi.Runtime, error) {
		return ffi.Default()
	}
	abi.ConfigureRuntime = ffi.Configure
	abi.InitTracing = ffi.InitTracing
	abi.ServerlessModeFromEnv = ffi.RuntimeModeServerlessFromEnv
}
