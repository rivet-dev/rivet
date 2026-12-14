//! Destination policy for outbound HTTP requests to user-configured URLs.
//!
//! URLs such as a node pool's scale-up endpoint are supplied by users, and the engine dials them
//! from inside its own trusted network. This crate is the trust boundary for those requests: it
//! decides which destinations are reachable. It does no I/O; the screened client in `rivet-env`'s
//! production backend enforces the decision on every URL and every address it resolves.

mod policy;

pub use policy::{AddressClass, BlockReason, Policy, block_reason};
