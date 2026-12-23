//! C ABI over `rivetkit-core` for language bindings.
//!
//! The host owns one `rk_runtime` and pulls every actor event from a
//! completion queue with `rk_cq_wait`; each event names a reply handle the
//! host answers with one `rk_reply_*` call. Core keeps the lifecycle order,
//! timeouts and defaults through `rivetkit_core::RuntimeCallbacks`, so this
//! crate only marshals data across the boundary. Every other handle is a
//! generational `u64` that turns into `RK_STATUS_INVALID_ARG` once released.
//!
//! All entry points are `extern "C"`, never unwind, and report failures
//! through the returned `rk_status` plus an optional `rk_error` out
//! parameter.
//!
//! # Safety
//!
//! Every entry point that takes a pointer or a view is `unsafe` under one
//! shared contract: `runtime` is a live pointer from `rk_runtime_new`, out
//! parameters are writable slots, `rk_str`/`rk_bytes` views and pointer plus
//! count pairs are readable for the duration of the call, and nothing the
//! host passes is read after the call returns unless the function says so.
//! Handles are checked, not trusted: a released or mismatched handle is an
//! `RK_STATUS_INVALID_ARG`, never undefined behaviour.

// The pointer contract above applies to every entry point; repeating it per
// function would bury the per-function documentation.
#![allow(
	clippy::missing_safety_doc,
	reason = "all entry points share the pointer contract documented at the crate root"
)]

mod actor_ctx;
mod callbacks;
mod cancel;
mod conn;
mod cq;
mod handles;
mod http_stream;
mod payloads;
mod registry;
mod reply;
mod runtime;
mod schedule;
mod sql;
mod types;
mod websocket;

pub use actor_ctx::*;
pub use callbacks::*;
pub use cancel::*;
pub use conn::*;
pub use cq::*;
pub use http_stream::*;
pub use payloads::*;
pub use registry::*;
pub use reply::*;
pub use runtime::*;
pub use schedule::*;
pub use sql::*;
pub use types::*;
pub use websocket::*;

/// Bumped whenever a `#[repr(C)]` layout, enum value or entry point
/// signature changes. Bindings compare it against the header they were
/// built against before touching anything else.
pub const RK_ABI_VERSION: u32 = 4;

#[unsafe(no_mangle)]
pub extern "C" fn rk_abi_version() -> u32 {
	RK_ABI_VERSION
}
