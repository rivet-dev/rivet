//go:build rivetkit_dev

package ffi

// Development linkage inside the monorepo: the shared library that
// `cargo build -p rivetkit-ffi` (or `just ffi-build`) leaves in target/debug,
// found at run time through an rpath so no install step is needed.

/*
#cgo LDFLAGS: -L${SRCDIR}/../../../target/debug -lrivetkit_ffi -Wl,-rpath,${SRCDIR}/../../../target/debug
*/
import "C"
