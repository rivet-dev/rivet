// Package ffi is the cgo layer over librivetkit_ffi. It owns the process
// runtime, the completion queue pump and the routing of completions to the
// Go code that asked for them. Everything above it works with Go types only.
//
// Memory rules: a Go string or byte slice handed to C is pinned for the
// duration of the call and copied by the library; every byte the library
// hands back is copied into Go memory before its batch is released.
package ffi

// The header is a committed copy of the crate's generated header, kept in
// step by `just ffi-header`. How the library is linked depends on the build
// tag. The default blank-imports the per-platform module that carries the
// prebuilt static archive and its system libraries
// (github.com/rivet-dev/rivetkit-go-bindings/<platform>/v3, one link_*.go
// file per platform; `-tags musl` picks the musl archive, since Go has no
// tag for the libc and a glibc binary must never link it). `-tags
// rivetkit_dev` links the workspace's freshly built shared library instead
// (cgo_dev.go). New refuses an archive whose rk_abi_version differs from
// this header's RK_ABI_VERSION.

/*
#cgo CFLAGS: -I${SRCDIR}/include
#include <stdlib.h>
#include "rivetkit.h"
*/
import "C"
