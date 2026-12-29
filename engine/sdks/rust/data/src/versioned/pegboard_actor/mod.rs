//! Version envelopes for the actor state machine's state, timers, events and commands, and the
//! index, envoy, namespace and pool records stored beside them.
//!
//! Two layouts share the version 3 header because 3.0.3 edited released v3 in place. v3 is the
//! released layout, v4 the edited one, and v5 the same layout under its own header. Every piece
//! that exists only for those releases lives in [`legacy_v3`], which walks through the problem,
//! how writers and readers handle it, and when it can be deleted. v6 adds namespace and actor
//! forks and the backfill that moves ungrouped actors into their namespace's group. v7 records
//! when an actor became connectable and when it went to sleep. v8 tracks alarm acks and start
//! failure streaks on the state, with the timers and envoy events that drive them, and adds the
//! namespace's lost actor index. v9 records the actor's search for a node and the pool scale-up
//! it waits on, with the timer, event, outcome and notice that drive it, and the pool's scale-up
//! endpoint in its configuration. v10 records when an envoy began stopping and when its
//! connection drained. v11 records when an operator evicted an envoy.

pub mod legacy_v3;
mod pegboard_actor_v10_to_pegboard_actor_v11;
mod pegboard_actor_v10_to_pegboard_actor_v9;
mod pegboard_actor_v11_to_pegboard_actor_v10;
mod pegboard_actor_v1_to_pegboard_actor_v2;
mod pegboard_actor_v2_to_pegboard_actor_v1;
mod pegboard_actor_v2_to_pegboard_actor_v3;
mod pegboard_actor_v3_to_pegboard_actor_v2;
mod pegboard_actor_v3_to_pegboard_actor_v4;
mod pegboard_actor_v4_to_pegboard_actor_v3;
mod pegboard_actor_v4_to_pegboard_actor_v5;
mod pegboard_actor_v5_to_pegboard_actor_v4;
mod pegboard_actor_v5_to_pegboard_actor_v6;
mod pegboard_actor_v6_to_pegboard_actor_v5;
mod pegboard_actor_v6_to_pegboard_actor_v7;
mod pegboard_actor_v7_to_pegboard_actor_v6;
mod pegboard_actor_v7_to_pegboard_actor_v8;
mod pegboard_actor_v8_to_pegboard_actor_v7;
mod pegboard_actor_v8_to_pegboard_actor_v9;
mod pegboard_actor_v9_to_pegboard_actor_v10;
mod pegboard_actor_v9_to_pegboard_actor_v8;

use super::unchanged;
use crate::generated::{
	pegboard_actor_v1 as v1, pegboard_actor_v2 as v2, pegboard_actor_v3 as v3,
	pegboard_actor_v4 as v4, pegboard_actor_v5 as v5, pegboard_actor_v6 as v6,
	pegboard_actor_v7 as v7, pegboard_actor_v8 as v8, pegboard_actor_v9 as v9,
	pegboard_actor_v10 as v10, pegboard_actor_v11 as v11,
};
use legacy_v3::{LegacyV3Layout, legacy_decode_v3_header, legacy_seal};
use pegboard_actor_v1_to_pegboard_actor_v2 as up;
use pegboard_actor_v2_to_pegboard_actor_v1 as down;
use pegboard_actor_v2_to_pegboard_actor_v3 as up23;
use pegboard_actor_v3_to_pegboard_actor_v2 as down32;
use pegboard_actor_v3_to_pegboard_actor_v4 as up34;
use pegboard_actor_v4_to_pegboard_actor_v3 as down43;
use pegboard_actor_v4_to_pegboard_actor_v5 as up45;
use pegboard_actor_v5_to_pegboard_actor_v4 as down54;

/// Upgrades a version 5 value through its `From` into version 6: generated for a type that is the
/// same at both versions, written in `pegboard_actor_v5_to_pegboard_actor_v6` for one that is not.
fn upgrade_v5_v6<V5, V6: From<V5>>(value: V5) -> anyhow::Result<V6> {
	Ok(value.into())
}

/// Downgrades a version 6 value through its [`super::Downgrade`], which refuses a value version 5
/// cannot carry.
fn downgrade_v6_v5<V6: super::Downgrade>(value: V6) -> anyhow::Result<V6::Older> {
	value.downgrade()
}

/// Upgrades a version 6 value through its `From` into version 7: generated for a type that is the
/// same at both versions, written in `pegboard_actor_v6_to_pegboard_actor_v7` for one that is not.
fn upgrade_v6_v7<V6, V7: From<V6>>(value: V6) -> anyhow::Result<V7> {
	Ok(value.into())
}

/// Downgrades a version 7 value through its [`super::Downgrade`].
fn downgrade_v7_v6<V7: super::Downgrade>(value: V7) -> anyhow::Result<V7::Older> {
	value.downgrade()
}

/// Upgrades a version 7 value through its `From` into version 8: generated for a type that is the
/// same at both versions, written in `pegboard_actor_v7_to_pegboard_actor_v8` for one that is not.
fn upgrade_v7_v8<V7, V8: From<V7>>(value: V7) -> anyhow::Result<V8> {
	Ok(value.into())
}

/// Downgrades a version 8 value through its [`super::Downgrade`], which refuses a timer or envoy
/// event version 7 cannot carry.
fn downgrade_v8_v7<V8: super::Downgrade>(value: V8) -> anyhow::Result<V8::Older> {
	value.downgrade()
}

/// Upgrades a version 8 value through its `From` into version 9: generated for a type that is the
/// same at both versions, written in `pegboard_actor_v8_to_pegboard_actor_v9` for one that is not.
fn upgrade_v8_v9<V8, V9: From<V8>>(value: V8) -> anyhow::Result<V9> {
	Ok(value.into())
}

/// Downgrades a version 9 value through its [`super::Downgrade`], which refuses a scale-up timer,
/// event or notice version 8 cannot carry.
fn downgrade_v9_v8<V9: super::Downgrade>(value: V9) -> anyhow::Result<V9::Older> {
	value.downgrade()
}

/// Upgrades a version 9 value through its `From` into version 10: generated for a type that is the
/// same at both versions, written in `pegboard_actor_v9_to_pegboard_actor_v10` for one that is not.
fn upgrade_v9_v10<V9, V10: From<V9>>(value: V9) -> anyhow::Result<V10> {
	Ok(value.into())
}

/// Downgrades a version 10 value through its [`super::Downgrade`], which refuses a drained envoy
/// record version 9 cannot carry.
fn downgrade_v10_v9<V10: super::Downgrade>(value: V10) -> anyhow::Result<V10::Older> {
	value.downgrade()
}

/// Upgrades a version 10 value through its `From` into version 11: generated for a type that is the
/// same at both versions, written in `pegboard_actor_v10_to_pegboard_actor_v11` for one that is not.
fn upgrade_v10_v11<V10, V11: From<V10>>(value: V10) -> anyhow::Result<V11> {
	Ok(value.into())
}

/// Downgrades a version 11 value through its [`super::Downgrade`], which refuses an evicted envoy
/// record version 10 cannot carry.
fn downgrade_v11_v10<V11: super::Downgrade>(value: V11) -> anyhow::Result<V11::Older> {
	value.downgrade()
}

/// The envoy version read back from records written at a version that does not carry one.
/// Clients default to version 1 when none is configured, so such an envoy ranks with those.
pub const ENVOY_VERSION_BEFORE_VERSIONS: u32 = 1;

/// The first `pegboard.actor` version whose envoy records and active index state carry the
/// envoy's version.
pub const ENVOY_VERSION_ACTOR_VERSION: u16 = 2;

/// The first `pegboard.actor` version whose envoy records carry when the envoy began stopping
/// and when its connection drained. A drained record is written only at this version or later.
pub const ENVOY_DRAINED_ACTOR_VERSION: u16 = 10;

/// The first `pegboard.actor` version whose envoy records carry when an operator evicted the
/// envoy. An eviction is accepted only once every storage worker reads this version.
pub const ENVOY_EVICTED_ACTOR_VERSION: u16 = 11;

/// The first `pegboard.actor` version that can store V2 delegation: a forcing create, a key owned
/// or found in V2, and an actor delegated to V2.
pub const V2_DELEGATION_ACTOR_VERSION: u16 = 4;

/// Eleven versions of an actor envelope. The header 3 decode branch, the v4 passthrough in the
/// v3 upgrade and the `seal` override exist only for [`legacy_v3`] and go with it.
macro_rules! impl_versioned_v1_to_v11 {
	(
		$name:ident,
		$family:ident,
		$v1:ty,
		$v2:ty,
		$v3:ty,
		$v4:ty,
		$v5:ty,
		$v6:ty,
		$v7:ty,
		$v8:ty,
		$v9:ty,
		$v10:ty,
		$v11:ty,
		$up12:path,
		$down21:path,
		$up23:path,
		$down32:path,
		$up34:path,
		$down43:path,
		$up45:path,
		$down54:path,
		$up56:path,
		$down65:path,
		$up67:path,
		$down76:path,
		$up78:path,
		$down87:path,
		$up89:path,
		$down98:path,
		$up910:path,
		$down109:path,
		$up1011:path,
		$down1110:path
	) => {
		impl_versioned_family!($name, $family);

		pub enum $name {
			V1($v1),
			V2($v2),
			V3($v3),
			V4($v4),
			V5($v5),
			V6($v6),
			V7($v7),
			V8($v8),
			V9($v9),
			V10($v10),
			V11($v11),
		}

		impl ::vbare::Versioned for $name {
			type Latest = $v11;
			const LATEST: u16 = 11;
			const UPGRADES: &'static [::vbare::Converter<Self>] = &[
				|value| match value {
					Self::V1(v) => Ok(Self::V2($up12(v)?)),
					_ => ::anyhow::bail!("expected version 1"),
				},
				|value| match value {
					Self::V2(v) => Ok(Self::V3($up23(v)?)),
					_ => ::anyhow::bail!("expected version 2"),
				},
				// Legacy: a header 3 payload in the edited layout decodes straight to v4.
				|value| match value {
					Self::V3(v) => Ok(Self::V4($up34(v)?)),
					Self::V4(v) => Ok(Self::V4(v)),
					_ => ::anyhow::bail!("expected version 3"),
				},
				|value| match value {
					Self::V4(v) => Ok(Self::V5($up45(v)?)),
					_ => ::anyhow::bail!("expected version 4"),
				},
				|value| match value {
					Self::V5(v) => Ok(Self::V6($up56(v)?)),
					_ => ::anyhow::bail!("expected version 5"),
				},
				|value| match value {
					Self::V6(v) => Ok(Self::V7($up67(v)?)),
					_ => ::anyhow::bail!("expected version 6"),
				},
				|value| match value {
					Self::V7(v) => Ok(Self::V8($up78(v)?)),
					_ => ::anyhow::bail!("expected version 7"),
				},
				|value| match value {
					Self::V8(v) => Ok(Self::V9($up89(v)?)),
					_ => ::anyhow::bail!("expected version 8"),
				},
				|value| match value {
					Self::V9(v) => Ok(Self::V10($up910(v)?)),
					_ => ::anyhow::bail!("expected version 9"),
				},
				|value| match value {
					Self::V10(v) => Ok(Self::V11($up1011(v)?)),
					_ => ::anyhow::bail!("expected version 10"),
				},
			];
			const DOWNGRADES: &'static [::vbare::Converter<Self>] = &[
				|value| match value {
					Self::V11(v) => Ok(Self::V10($down1110(v)?)),
					_ => ::anyhow::bail!("expected version 11"),
				},
				|value| match value {
					Self::V10(v) => Ok(Self::V9($down109(v)?)),
					_ => ::anyhow::bail!("expected version 10"),
				},
				|value| match value {
					Self::V9(v) => Ok(Self::V8($down98(v)?)),
					_ => ::anyhow::bail!("expected version 9"),
				},
				|value| match value {
					Self::V8(v) => Ok(Self::V7($down87(v)?)),
					_ => ::anyhow::bail!("expected version 8"),
				},
				|value| match value {
					Self::V7(v) => Ok(Self::V6($down76(v)?)),
					_ => ::anyhow::bail!("expected version 7"),
				},
				|value| match value {
					Self::V6(v) => Ok(Self::V5($down65(v)?)),
					_ => ::anyhow::bail!("expected version 6"),
				},
				|value| match value {
					Self::V5(v) => Ok(Self::V4($down54(v)?)),
					_ => ::anyhow::bail!("expected version 5"),
				},
				|value| match value {
					Self::V4(v) => Ok(Self::V3($down43(v)?)),
					_ => ::anyhow::bail!("expected version 4"),
				},
				|value| match value {
					Self::V3(v) => Ok(Self::V2($down32(v)?)),
					_ => ::anyhow::bail!("expected version 3"),
				},
				|value| match value {
					Self::V2(v) => Ok(Self::V1($down21(v)?)),
					_ => ::anyhow::bail!("expected version 2"),
				},
			];
			fn wrap_latest(value: Self::Latest) -> Self {
				Self::V11(value)
			}
			fn unwrap_latest(self) -> ::anyhow::Result<Self::Latest> {
				match self {
					Self::V11(value) => Ok(value),
					_ => ::anyhow::bail!("expected latest version"),
				}
			}
			fn decode_version(
				version: u16,
				body: ::vbare::Bytes,
			) -> ::std::result::Result<Self, ::vbare::DecodeError> {
				match version {
					1 => Ok(Self::V1(<$v1 as ::vbare::Body>::from_body(body)?)),
					2 => Ok(Self::V2(<$v2 as ::vbare::Body>::from_body(body)?)),
					// Legacy: two layouts share the version 3 header.
					3 => Ok(
						match legacy_decode_v3_header::<$v3, $v4>(stringify!($name), body, $up34)? {
							LegacyV3Layout::Released(v) => Self::V3(v),
							LegacyV3Layout::Edited(v) => Self::V4(v),
						},
					),
					4 => Ok(Self::V4(<$v4 as ::vbare::Body>::from_body(body)?)),
					5 => Ok(Self::V5(<$v5 as ::vbare::Body>::from_body(body)?)),
					6 => Ok(Self::V6(<$v6 as ::vbare::Body>::from_body(body)?)),
					7 => Ok(Self::V7(<$v7 as ::vbare::Body>::from_body(body)?)),
					8 => Ok(Self::V8(<$v8 as ::vbare::Body>::from_body(body)?)),
					9 => Ok(Self::V9(<$v9 as ::vbare::Body>::from_body(body)?)),
					10 => Ok(Self::V10(<$v10 as ::vbare::Body>::from_body(body)?)),
					_ => Err($crate::versioned::unsupported_version(version, 11)),
				}
			}
			fn encode_version<S: ::vbare::Sink>(
				&self,
				version: u16,
				out: &mut S,
			) -> ::std::result::Result<(), ::vbare::EncodeError> {
				match (self, version) {
					(Self::V1(v), 1) => ::vbare::Body::put_body(v, out),
					(Self::V2(v), 2) => ::vbare::Body::put_body(v, out),
					(Self::V3(v), 3) => ::vbare::Body::put_body(v, out),
					(Self::V4(v), 4) => ::vbare::Body::put_body(v, out),
					(Self::V5(v), 5) => ::vbare::Body::put_body(v, out),
					(Self::V6(v), 6) => ::vbare::Body::put_body(v, out),
					(Self::V7(v), 7) => ::vbare::Body::put_body(v, out),
					(Self::V8(v), 8) => ::vbare::Body::put_body(v, out),
					(Self::V9(v), 9) => ::vbare::Body::put_body(v, out),
					(Self::V10(v), 10) => ::vbare::Body::put_body(v, out),
					(Self::V11(v), 11) => ::vbare::Body::put_body(v, out),
					_ => return Err(::vbare::EncodeError::UnsupportedVersion(version)),
				}
				Ok(())
			}
			// Legacy: writes version 4 under the version 3 header.
			fn seal<S: ::vbare::Sink>(
				value: &Self::Latest,
				version: u16,
				out: &mut S,
			) -> ::std::result::Result<(), ::vbare::EncodeError> {
				legacy_seal::<Self, S>(value, version, out)
			}
		}
	};
}

/// [`impl_versioned_v1_to_v11`] for an envelope version 2 introduced. Version 1 neither decodes
/// nor encodes it, so its upgrade slot refuses.
macro_rules! impl_versioned_v2_to_v11 {
	(
		$name:ident,
		$family:ident,
		$v2:ty,
		$v3:ty,
		$v4:ty,
		$v5:ty,
		$v6:ty,
		$v7:ty,
		$v8:ty,
		$v9:ty,
		$v10:ty,
		$v11:ty,
		$up23:path,
		$down32:path,
		$up34:path,
		$down43:path,
		$up45:path,
		$down54:path,
		$up56:path,
		$down65:path,
		$up67:path,
		$down76:path,
		$up78:path,
		$down87:path,
		$up89:path,
		$down98:path,
		$up910:path,
		$down109:path,
		$up1011:path,
		$down1110:path
	) => {
		impl_versioned_family!($name, $family);

		pub enum $name {
			V2($v2),
			V3($v3),
			V4($v4),
			V5($v5),
			V6($v6),
			V7($v7),
			V8($v8),
			V9($v9),
			V10($v10),
			V11($v11),
		}

		impl ::vbare::Versioned for $name {
			type Latest = $v11;
			const LATEST: u16 = 11;
			const UPGRADES: &'static [::vbare::Converter<Self>] = &[
				|_| ::anyhow::bail!("version 1 has no {}", stringify!($name)),
				|value| match value {
					Self::V2(v) => Ok(Self::V3($up23(v)?)),
					_ => ::anyhow::bail!("expected version 2"),
				},
				// Legacy: a header 3 payload in the edited layout decodes straight to v4.
				|value| match value {
					Self::V3(v) => Ok(Self::V4($up34(v)?)),
					Self::V4(v) => Ok(Self::V4(v)),
					_ => ::anyhow::bail!("expected version 3"),
				},
				|value| match value {
					Self::V4(v) => Ok(Self::V5($up45(v)?)),
					_ => ::anyhow::bail!("expected version 4"),
				},
				|value| match value {
					Self::V5(v) => Ok(Self::V6($up56(v)?)),
					_ => ::anyhow::bail!("expected version 5"),
				},
				|value| match value {
					Self::V6(v) => Ok(Self::V7($up67(v)?)),
					_ => ::anyhow::bail!("expected version 6"),
				},
				|value| match value {
					Self::V7(v) => Ok(Self::V8($up78(v)?)),
					_ => ::anyhow::bail!("expected version 7"),
				},
				|value| match value {
					Self::V8(v) => Ok(Self::V9($up89(v)?)),
					_ => ::anyhow::bail!("expected version 8"),
				},
				|value| match value {
					Self::V9(v) => Ok(Self::V10($up910(v)?)),
					_ => ::anyhow::bail!("expected version 9"),
				},
				|value| match value {
					Self::V10(v) => Ok(Self::V11($up1011(v)?)),
					_ => ::anyhow::bail!("expected version 10"),
				},
			];
			const DOWNGRADES: &'static [::vbare::Converter<Self>] = &[
				|value| match value {
					Self::V11(v) => Ok(Self::V10($down1110(v)?)),
					_ => ::anyhow::bail!("expected version 11"),
				},
				|value| match value {
					Self::V10(v) => Ok(Self::V9($down109(v)?)),
					_ => ::anyhow::bail!("expected version 10"),
				},
				|value| match value {
					Self::V9(v) => Ok(Self::V8($down98(v)?)),
					_ => ::anyhow::bail!("expected version 9"),
				},
				|value| match value {
					Self::V8(v) => Ok(Self::V7($down87(v)?)),
					_ => ::anyhow::bail!("expected version 8"),
				},
				|value| match value {
					Self::V7(v) => Ok(Self::V6($down76(v)?)),
					_ => ::anyhow::bail!("expected version 7"),
				},
				|value| match value {
					Self::V6(v) => Ok(Self::V5($down65(v)?)),
					_ => ::anyhow::bail!("expected version 6"),
				},
				|value| match value {
					Self::V5(v) => Ok(Self::V4($down54(v)?)),
					_ => ::anyhow::bail!("expected version 5"),
				},
				|value| match value {
					Self::V4(v) => Ok(Self::V3($down43(v)?)),
					_ => ::anyhow::bail!("expected version 4"),
				},
				|value| match value {
					Self::V3(v) => Ok(Self::V2($down32(v)?)),
					_ => ::anyhow::bail!("expected version 3"),
				},
				|_| ::anyhow::bail!("version 1 has no {}", stringify!($name)),
			];
			fn wrap_latest(value: Self::Latest) -> Self {
				Self::V11(value)
			}
			fn unwrap_latest(self) -> ::anyhow::Result<Self::Latest> {
				match self {
					Self::V11(value) => Ok(value),
					_ => ::anyhow::bail!("expected latest version"),
				}
			}
			fn decode_version(
				version: u16,
				body: ::vbare::Bytes,
			) -> ::std::result::Result<Self, ::vbare::DecodeError> {
				match version {
					2 => Ok(Self::V2(<$v2 as ::vbare::Body>::from_body(body)?)),
					// Legacy: two layouts share the version 3 header.
					3 => Ok(
						match legacy_decode_v3_header::<$v3, $v4>(stringify!($name), body, $up34)? {
							LegacyV3Layout::Released(v) => Self::V3(v),
							LegacyV3Layout::Edited(v) => Self::V4(v),
						},
					),
					4 => Ok(Self::V4(<$v4 as ::vbare::Body>::from_body(body)?)),
					5 => Ok(Self::V5(<$v5 as ::vbare::Body>::from_body(body)?)),
					6 => Ok(Self::V6(<$v6 as ::vbare::Body>::from_body(body)?)),
					7 => Ok(Self::V7(<$v7 as ::vbare::Body>::from_body(body)?)),
					8 => Ok(Self::V8(<$v8 as ::vbare::Body>::from_body(body)?)),
					9 => Ok(Self::V9(<$v9 as ::vbare::Body>::from_body(body)?)),
					10 => Ok(Self::V10(<$v10 as ::vbare::Body>::from_body(body)?)),
					_ => Err($crate::versioned::unsupported_version(version, 11)),
				}
			}
			fn encode_version<S: ::vbare::Sink>(
				&self,
				version: u16,
				out: &mut S,
			) -> ::std::result::Result<(), ::vbare::EncodeError> {
				match (self, version) {
					(Self::V2(v), 2) => ::vbare::Body::put_body(v, out),
					(Self::V3(v), 3) => ::vbare::Body::put_body(v, out),
					(Self::V4(v), 4) => ::vbare::Body::put_body(v, out),
					(Self::V5(v), 5) => ::vbare::Body::put_body(v, out),
					(Self::V6(v), 6) => ::vbare::Body::put_body(v, out),
					(Self::V7(v), 7) => ::vbare::Body::put_body(v, out),
					(Self::V8(v), 8) => ::vbare::Body::put_body(v, out),
					(Self::V9(v), 9) => ::vbare::Body::put_body(v, out),
					(Self::V10(v), 10) => ::vbare::Body::put_body(v, out),
					(Self::V11(v), 11) => ::vbare::Body::put_body(v, out),
					_ => return Err(::vbare::EncodeError::UnsupportedVersion(version)),
				}
				Ok(())
			}
			// Legacy: writes version 4 under the version 3 header.
			fn seal<S: ::vbare::Sink>(
				value: &Self::Latest,
				version: u16,
				out: &mut S,
			) -> ::std::result::Result<(), ::vbare::EncodeError> {
				legacy_seal::<Self, S>(value, version, out)
			}
		}
	};
}

/// A type that version 6 introduced. Versions 1 to 5 neither decode nor encode it, so their
/// converter slots refuse.
macro_rules! impl_versioned_v6_to_v11 {
	($(#[$meta:meta])* $name:ident, $v6:ty, $v7:ty, $v8:ty, $v9:ty, $v10:ty, $v11:ty) => {
		$(#[$meta])*
		pub enum $name {
			V6($v6),
			V7($v7),
			V8($v8),
			V9($v9),
			V10($v10),
			V11($v11),
		}

		impl_versioned_family!($name, PEGBOARD_ACTOR);

		impl ::vbare::Versioned for $name {
			type Latest = $v11;

			const LATEST: u16 = 11;

			const UPGRADES: &'static [::vbare::Converter<Self>] = &[
				|_| Err($crate::versioned::Inexpressible::lacks(1, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(2, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(3, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(4, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(5, stringify!($name))),
				|value| match value {
					Self::V6(v) => Ok(Self::V7(upgrade_v6_v7(v)?)),
					_ => ::anyhow::bail!("expected version 6"),
				},
				|value| match value {
					Self::V7(v) => Ok(Self::V8(upgrade_v7_v8(v)?)),
					_ => ::anyhow::bail!("expected version 7"),
				},
				|value| match value {
					Self::V8(v) => Ok(Self::V9(upgrade_v8_v9(v)?)),
					_ => ::anyhow::bail!("expected version 8"),
				},
				|value| match value {
					Self::V9(v) => Ok(Self::V10(upgrade_v9_v10(v)?)),
					_ => ::anyhow::bail!("expected version 9"),
				},
				|value| match value {
					Self::V10(v) => Ok(Self::V11(upgrade_v10_v11(v)?)),
					_ => ::anyhow::bail!("expected version 10"),
				},
			];

			const DOWNGRADES: &'static [::vbare::Converter<Self>] = &[
				|value| match value {
					Self::V11(v) => Ok(Self::V10(downgrade_v11_v10(v)?)),
					_ => ::anyhow::bail!("expected version 11"),
				},
				|value| match value {
					Self::V10(v) => Ok(Self::V9(downgrade_v10_v9(v)?)),
					_ => ::anyhow::bail!("expected version 10"),
				},
				|value| match value {
					Self::V9(v) => Ok(Self::V8(downgrade_v9_v8(v)?)),
					_ => ::anyhow::bail!("expected version 9"),
				},
				|value| match value {
					Self::V8(v) => Ok(Self::V7(downgrade_v8_v7(v)?)),
					_ => ::anyhow::bail!("expected version 8"),
				},
				|value| match value {
					Self::V7(v) => Ok(Self::V6(downgrade_v7_v6(v)?)),
					_ => ::anyhow::bail!("expected version 7"),
				},
				|_| Err($crate::versioned::Inexpressible::lacks(5, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(4, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(3, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(2, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(1, stringify!($name))),
			];

			fn wrap_latest(value: Self::Latest) -> Self {
				Self::V11(value)
			}

			fn unwrap_latest(self) -> ::anyhow::Result<Self::Latest> {
				match self {
					Self::V11(value) => Ok(value),
					Self::V6(_) | Self::V7(_) | Self::V8(_) | Self::V9(_) | Self::V10(_) => ::anyhow::bail!("expected latest version"),
				}
			}

			fn decode_version(
				version: u16,
				body: ::vbare::Bytes,
			) -> ::std::result::Result<Self, ::vbare::DecodeError> {
				match version {
					6 => Ok(Self::V6(<$v6 as ::vbare::Body>::from_body(body)?)),
					7 => Ok(Self::V7(<$v7 as ::vbare::Body>::from_body(body)?)),
					8 => Ok(Self::V8(<$v8 as ::vbare::Body>::from_body(body)?)),
					9 => Ok(Self::V9(<$v9 as ::vbare::Body>::from_body(body)?)),
					10 => Ok(Self::V10(<$v10 as ::vbare::Body>::from_body(body)?)),
					_ => Err($crate::versioned::unsupported_version(version, 11)),
				}
			}

			fn encode_version<S: ::vbare::Sink>(
				&self,
				version: u16,
				out: &mut S,
			) -> ::std::result::Result<(), ::vbare::EncodeError> {
				match (self, version) {
					(Self::V6(v), 6) => ::vbare::Body::put_body(v, out),
					(Self::V7(v), 7) => ::vbare::Body::put_body(v, out),
					(Self::V8(v), 8) => ::vbare::Body::put_body(v, out),
					(Self::V9(v), 9) => ::vbare::Body::put_body(v, out),
					(Self::V10(v), 10) => ::vbare::Body::put_body(v, out),
					(Self::V11(v), 11) => ::vbare::Body::put_body(v, out),
					_ => return Err(::vbare::EncodeError::UnsupportedVersion(version)),
				}
				Ok(())
			}
		}
	};
}

/// A type that version 8 introduced. Versions 1 to 7 neither decode nor encode it, so their
/// converter slots refuse.
macro_rules! impl_versioned_v8_to_v11 {
	($(#[$meta:meta])* $name:ident, $v8:ty, $v9:ty, $v10:ty, $v11:ty) => {
		$(#[$meta])*
		pub enum $name {
			V8($v8),
			V9($v9),
			V10($v10),
			V11($v11),
		}

		impl_versioned_family!($name, PEGBOARD_ACTOR);

		impl ::vbare::Versioned for $name {
			type Latest = $v11;

			const LATEST: u16 = 11;

			const UPGRADES: &'static [::vbare::Converter<Self>] = &[
				|_| Err($crate::versioned::Inexpressible::lacks(1, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(2, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(3, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(4, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(5, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(6, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(7, stringify!($name))),
				|value| match value {
					Self::V8(v) => Ok(Self::V9(upgrade_v8_v9(v)?)),
					Self::V9(_) | Self::V10(_) | Self::V11(_) => ::anyhow::bail!("expected version 8"),
				},
				|value| match value {
					Self::V9(v) => Ok(Self::V10(upgrade_v9_v10(v)?)),
					_ => ::anyhow::bail!("expected version 9"),
				},
				|value| match value {
					Self::V10(v) => Ok(Self::V11(upgrade_v10_v11(v)?)),
					_ => ::anyhow::bail!("expected version 10"),
				},
			];

			const DOWNGRADES: &'static [::vbare::Converter<Self>] = &[
				|value| match value {
					Self::V11(v) => Ok(Self::V10(downgrade_v11_v10(v)?)),
					_ => ::anyhow::bail!("expected version 11"),
				},
				|value| match value {
					Self::V10(v) => Ok(Self::V9(downgrade_v10_v9(v)?)),
					_ => ::anyhow::bail!("expected version 10"),
				},
				|value| match value {
					Self::V9(v) => Ok(Self::V8(downgrade_v9_v8(v)?)),
					Self::V8(_) | Self::V10(_) | Self::V11(_) => ::anyhow::bail!("expected version 9"),
				},
				|_| Err($crate::versioned::Inexpressible::lacks(7, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(6, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(5, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(4, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(3, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(2, stringify!($name))),
				|_| Err($crate::versioned::Inexpressible::lacks(1, stringify!($name))),
			];

			fn wrap_latest(value: Self::Latest) -> Self {
				Self::V11(value)
			}

			fn unwrap_latest(self) -> ::anyhow::Result<Self::Latest> {
				match self {
					Self::V11(value) => Ok(value),
					Self::V8(_) | Self::V9(_) | Self::V10(_) => ::anyhow::bail!("expected latest version"),
				}
			}

			fn decode_version(
				version: u16,
				body: ::vbare::Bytes,
			) -> ::std::result::Result<Self, ::vbare::DecodeError> {
				match version {
					8 => Ok(Self::V8(<$v8 as ::vbare::Body>::from_body(body)?)),
					9 => Ok(Self::V9(<$v9 as ::vbare::Body>::from_body(body)?)),
					10 => Ok(Self::V10(<$v10 as ::vbare::Body>::from_body(body)?)),
					_ => Err($crate::versioned::unsupported_version(version, 11)),
				}
			}

			fn encode_version<S: ::vbare::Sink>(
				&self,
				version: u16,
				out: &mut S,
			) -> ::std::result::Result<(), ::vbare::EncodeError> {
				match (self, version) {
					(Self::V8(v), 8) => ::vbare::Body::put_body(v, out),
					(Self::V9(v), 9) => ::vbare::Body::put_body(v, out),
					(Self::V10(v), 10) => ::vbare::Body::put_body(v, out),
					(Self::V11(v), 11) => ::vbare::Body::put_body(v, out),
					_ => return Err(::vbare::EncodeError::UnsupportedVersion(version)),
				}
				Ok(())
			}
		}
	};
}

impl_versioned_v1_to_v11!(
	ActorData,
	PEGBOARD_ACTOR,
	v1::ActorData,
	v2::ActorData,
	v3::ActorData,
	v4::ActorData,
	v5::ActorData,
	v6::ActorData,
	v7::ActorData,
	v8::ActorData,
	v9::ActorData,
	v10::ActorData,
	v11::ActorData,
	up::convert_actor_data_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_actor_data_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_actor_data_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_actor_data_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_actor_data_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_actor_data_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_actor_data_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_actor_data_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	ActorState,
	PEGBOARD_ACTOR,
	v1::ActorState,
	v2::ActorState,
	v3::ActorState,
	v4::ActorState,
	v5::ActorState,
	v6::ActorState,
	v7::ActorState,
	v8::ActorState,
	v9::ActorState,
	v10::ActorState,
	v11::ActorState,
	up::convert_actor_state_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_actor_state_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_actor_state_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_actor_state_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_actor_state_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_actor_state_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_actor_state_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_actor_state_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	ActorTimer,
	PEGBOARD_ACTOR,
	v1::ActorTimer,
	v2::ActorTimer,
	v3::ActorTimer,
	v4::ActorTimer,
	v5::ActorTimer,
	v6::ActorTimer,
	v7::ActorTimer,
	v8::ActorTimer,
	v9::ActorTimer,
	v10::ActorTimer,
	v11::ActorTimer,
	up::convert_actor_timer_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_actor_timer_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_actor_timer_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_actor_timer_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_actor_timer_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_actor_timer_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_actor_timer_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_actor_timer_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	ActorCreateRequest,
	PEGBOARD_ACTOR,
	v1::ActorCreateRequest,
	v2::ActorCreateRequest,
	v3::ActorCreateRequest,
	v4::ActorCreateRequest,
	v5::ActorCreateRequest,
	v6::ActorCreateRequest,
	v7::ActorCreateRequest,
	v8::ActorCreateRequest,
	v9::ActorCreateRequest,
	v10::ActorCreateRequest,
	v11::ActorCreateRequest,
	up::convert_actor_create_request_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_actor_create_request_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_actor_create_request_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_actor_create_request_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_actor_create_request_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_actor_create_request_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_actor_create_request_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_actor_create_request_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	ActorCreateResponse,
	PEGBOARD_ACTOR,
	v1::ActorCreateResponse,
	v2::ActorCreateResponse,
	v3::ActorCreateResponse,
	v4::ActorCreateResponse,
	v5::ActorCreateResponse,
	v6::ActorCreateResponse,
	v7::ActorCreateResponse,
	v8::ActorCreateResponse,
	v9::ActorCreateResponse,
	v10::ActorCreateResponse,
	v11::ActorCreateResponse,
	up::convert_actor_create_response_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_actor_create_response_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_actor_create_response_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_actor_create_response_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_actor_create_response_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_actor_create_response_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_actor_create_response_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_actor_create_response_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	ActorReadRequest,
	PEGBOARD_ACTOR,
	v1::ActorReadRequest,
	v2::ActorReadRequest,
	v3::ActorReadRequest,
	v4::ActorReadRequest,
	v5::ActorReadRequest,
	v6::ActorReadRequest,
	v7::ActorReadRequest,
	v8::ActorReadRequest,
	v9::ActorReadRequest,
	v10::ActorReadRequest,
	v11::ActorReadRequest,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged
);

impl_versioned_v1_to_v11!(
	ActorReadResponse,
	PEGBOARD_ACTOR,
	v1::ActorReadResponse,
	v2::ActorReadResponse,
	v3::ActorReadResponse,
	v4::ActorReadResponse,
	v5::ActorReadResponse,
	v6::ActorReadResponse,
	v7::ActorReadResponse,
	v8::ActorReadResponse,
	v9::ActorReadResponse,
	v10::ActorReadResponse,
	v11::ActorReadResponse,
	up::convert_actor_read_response_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_actor_read_response_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_actor_read_response_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_actor_read_response_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_actor_read_response_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_actor_read_response_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_actor_read_response_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_actor_read_response_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	ActorStartNotice,
	PEGBOARD_ACTOR,
	v1::ActorStartNotice,
	v2::ActorStartNotice,
	v3::ActorStartNotice,
	v4::ActorStartNotice,
	v5::ActorStartNotice,
	v6::ActorStartNotice,
	v7::ActorStartNotice,
	v8::ActorStartNotice,
	v9::ActorStartNotice,
	v10::ActorStartNotice,
	v11::ActorStartNotice,
	up::convert_actor_start_notice_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_actor_start_notice_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_actor_start_notice_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_actor_start_notice_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_actor_start_notice_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_actor_start_notice_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_actor_start_notice_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_actor_start_notice_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	ActorEvent,
	PEGBOARD_ACTOR,
	v1::ActorEvent,
	v2::ActorEvent,
	v3::ActorEvent,
	v4::ActorEvent,
	v5::ActorEvent,
	v6::ActorEvent,
	v7::ActorEvent,
	v8::ActorEvent,
	v9::ActorEvent,
	v10::ActorEvent,
	v11::ActorEvent,
	up::convert_actor_event_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_actor_event_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_actor_event_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_actor_event_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_actor_event_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_actor_event_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_actor_event_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_actor_event_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	ActorEventResponse,
	PEGBOARD_ACTOR,
	v1::ActorEventResponse,
	v2::ActorEventResponse,
	v3::ActorEventResponse,
	v4::ActorEventResponse,
	v5::ActorEventResponse,
	v6::ActorEventResponse,
	v7::ActorEventResponse,
	v8::ActorEventResponse,
	v9::ActorEventResponse,
	v10::ActorEventResponse,
	v11::ActorEventResponse,
	up::convert_actor_event_response_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_actor_event_response_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_actor_event_response_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_actor_event_response_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_actor_event_response_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_actor_event_response_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_actor_event_response_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_actor_event_response_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	IndexInsertActorRequest,
	PEGBOARD_ACTOR,
	v1::IndexInsertActorRequest,
	v2::IndexInsertActorRequest,
	v3::IndexInsertActorRequest,
	v4::IndexInsertActorRequest,
	v5::IndexInsertActorRequest,
	v6::IndexInsertActorRequest,
	v7::IndexInsertActorRequest,
	v8::IndexInsertActorRequest,
	v9::IndexInsertActorRequest,
	v10::IndexInsertActorRequest,
	v11::IndexInsertActorRequest,
	up::convert_index_insert_actor_request_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_index_insert_actor_request_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_index_insert_actor_request_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_index_insert_actor_request_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_index_insert_actor_request_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_index_insert_actor_request_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_index_insert_actor_request_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_index_insert_actor_request_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	IndexInsertActorResponse,
	PEGBOARD_ACTOR,
	v1::IndexInsertActorResponse,
	v2::IndexInsertActorResponse,
	v3::IndexInsertActorResponse,
	v4::IndexInsertActorResponse,
	v5::IndexInsertActorResponse,
	v6::IndexInsertActorResponse,
	v7::IndexInsertActorResponse,
	v8::IndexInsertActorResponse,
	v9::IndexInsertActorResponse,
	v10::IndexInsertActorResponse,
	v11::IndexInsertActorResponse,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged
);

impl_versioned_v1_to_v11!(
	IndexDeleteActorRequest,
	PEGBOARD_ACTOR,
	v1::IndexDeleteActorRequest,
	v2::IndexDeleteActorRequest,
	v3::IndexDeleteActorRequest,
	v4::IndexDeleteActorRequest,
	v5::IndexDeleteActorRequest,
	v6::IndexDeleteActorRequest,
	v7::IndexDeleteActorRequest,
	v8::IndexDeleteActorRequest,
	v9::IndexDeleteActorRequest,
	v10::IndexDeleteActorRequest,
	v11::IndexDeleteActorRequest,
	up::convert_index_delete_actor_request_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_index_delete_actor_request_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_index_delete_actor_request_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_index_delete_actor_request_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_index_delete_actor_request_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_index_delete_actor_request_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_index_delete_actor_request_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_index_delete_actor_request_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	IndexDeleteActorResponse,
	PEGBOARD_ACTOR,
	v1::IndexDeleteActorResponse,
	v2::IndexDeleteActorResponse,
	v3::IndexDeleteActorResponse,
	v4::IndexDeleteActorResponse,
	v5::IndexDeleteActorResponse,
	v6::IndexDeleteActorResponse,
	v7::IndexDeleteActorResponse,
	v8::IndexDeleteActorResponse,
	v9::IndexDeleteActorResponse,
	v10::IndexDeleteActorResponse,
	v11::IndexDeleteActorResponse,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged
);

impl_versioned_v1_to_v11!(
	IndexListActorsRequest,
	PEGBOARD_ACTOR,
	v1::IndexListActorsRequest,
	v2::IndexListActorsRequest,
	v3::IndexListActorsRequest,
	v4::IndexListActorsRequest,
	v5::IndexListActorsRequest,
	v6::IndexListActorsRequest,
	v7::IndexListActorsRequest,
	v8::IndexListActorsRequest,
	v9::IndexListActorsRequest,
	v10::IndexListActorsRequest,
	v11::IndexListActorsRequest,
	up::convert_index_list_actors_request_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_index_list_actors_request_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_index_list_actors_request_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_index_list_actors_request_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_index_list_actors_request_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_index_list_actors_request_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_index_list_actors_request_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_index_list_actors_request_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	IndexListActorsResponse,
	PEGBOARD_ACTOR,
	v1::IndexListActorsResponse,
	v2::IndexListActorsResponse,
	v3::IndexListActorsResponse,
	v4::IndexListActorsResponse,
	v5::IndexListActorsResponse,
	v6::IndexListActorsResponse,
	v7::IndexListActorsResponse,
	v8::IndexListActorsResponse,
	v9::IndexListActorsResponse,
	v10::IndexListActorsResponse,
	v11::IndexListActorsResponse,
	up::convert_index_list_actors_response_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_index_list_actors_response_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_index_list_actors_response_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_index_list_actors_response_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_index_list_actors_response_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_index_list_actors_response_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_index_list_actors_response_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_index_list_actors_response_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	DestroyedActorIndexEntry,
	PEGBOARD_ACTOR,
	v1::DestroyedActorIndexEntry,
	v2::DestroyedActorIndexEntry,
	v3::DestroyedActorIndexEntry,
	v4::DestroyedActorIndexEntry,
	v5::DestroyedActorIndexEntry,
	v6::DestroyedActorIndexEntry,
	v7::DestroyedActorIndexEntry,
	v8::DestroyedActorIndexEntry,
	v9::DestroyedActorIndexEntry,
	v10::DestroyedActorIndexEntry,
	v11::DestroyedActorIndexEntry,
	up::convert_destroyed_actor_index_entry_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_destroyed_actor_index_entry_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_destroyed_actor_index_entry_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_destroyed_actor_index_entry_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_destroyed_actor_index_entry_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_destroyed_actor_index_entry_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_destroyed_actor_index_entry_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_destroyed_actor_index_entry_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	IndexReadDestroyedActorRequest,
	PEGBOARD_ACTOR,
	v1::IndexReadDestroyedActorRequest,
	v2::IndexReadDestroyedActorRequest,
	v3::IndexReadDestroyedActorRequest,
	v4::IndexReadDestroyedActorRequest,
	v5::IndexReadDestroyedActorRequest,
	v6::IndexReadDestroyedActorRequest,
	v7::IndexReadDestroyedActorRequest,
	v8::IndexReadDestroyedActorRequest,
	v9::IndexReadDestroyedActorRequest,
	v10::IndexReadDestroyedActorRequest,
	v11::IndexReadDestroyedActorRequest,
	up::convert_index_read_destroyed_actor_request_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_index_read_destroyed_actor_request_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_index_read_destroyed_actor_request_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_index_read_destroyed_actor_request_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_index_read_destroyed_actor_request_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_index_read_destroyed_actor_request_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_index_read_destroyed_actor_request_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_index_read_destroyed_actor_request_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	IndexReadDestroyedActorResponse,
	PEGBOARD_ACTOR,
	v1::IndexReadDestroyedActorResponse,
	v2::IndexReadDestroyedActorResponse,
	v3::IndexReadDestroyedActorResponse,
	v4::IndexReadDestroyedActorResponse,
	v5::IndexReadDestroyedActorResponse,
	v6::IndexReadDestroyedActorResponse,
	v7::IndexReadDestroyedActorResponse,
	v8::IndexReadDestroyedActorResponse,
	v9::IndexReadDestroyedActorResponse,
	v10::IndexReadDestroyedActorResponse,
	v11::IndexReadDestroyedActorResponse,
	up::convert_index_read_destroyed_actor_response_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_index_read_destroyed_actor_response_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_index_read_destroyed_actor_response_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_index_read_destroyed_actor_response_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_index_read_destroyed_actor_response_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_index_read_destroyed_actor_response_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_index_read_destroyed_actor_response_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_index_read_destroyed_actor_response_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	IndexListEnvoysRequest,
	PEGBOARD_ACTOR,
	v1::IndexListEnvoysRequest,
	v2::IndexListEnvoysRequest,
	v3::IndexListEnvoysRequest,
	v4::IndexListEnvoysRequest,
	v5::IndexListEnvoysRequest,
	v6::IndexListEnvoysRequest,
	v7::IndexListEnvoysRequest,
	v8::IndexListEnvoysRequest,
	v9::IndexListEnvoysRequest,
	v10::IndexListEnvoysRequest,
	v11::IndexListEnvoysRequest,
	up::convert_index_list_envoys_request_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_index_list_envoys_request_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_index_list_envoys_request_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_index_list_envoys_request_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_index_list_envoys_request_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_index_list_envoys_request_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_index_list_envoys_request_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_index_list_envoys_request_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	IndexListEnvoysResponse,
	PEGBOARD_ACTOR,
	v1::IndexListEnvoysResponse,
	v2::IndexListEnvoysResponse,
	v3::IndexListEnvoysResponse,
	v4::IndexListEnvoysResponse,
	v5::IndexListEnvoysResponse,
	v6::IndexListEnvoysResponse,
	v7::IndexListEnvoysResponse,
	v8::IndexListEnvoysResponse,
	v9::IndexListEnvoysResponse,
	v10::IndexListEnvoysResponse,
	v11::IndexListEnvoysResponse,
	up::convert_index_list_envoys_response_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_index_list_envoys_response_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_index_list_envoys_response_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_index_list_envoys_response_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_index_list_envoys_response_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_index_list_envoys_response_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_index_list_envoys_response_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_index_list_envoys_response_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	EpoxyActorByKeyEntry,
	PEGBOARD_ACTOR,
	v1::EpoxyActorByKeyEntry,
	v2::EpoxyActorByKeyEntry,
	v3::EpoxyActorByKeyEntry,
	v4::EpoxyActorByKeyEntry,
	v5::EpoxyActorByKeyEntry,
	v6::EpoxyActorByKeyEntry,
	v7::EpoxyActorByKeyEntry,
	v8::EpoxyActorByKeyEntry,
	v9::EpoxyActorByKeyEntry,
	v10::EpoxyActorByKeyEntry,
	v11::EpoxyActorByKeyEntry,
	up::convert_epoxy_actor_by_key_entry_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_epoxy_actor_by_key_entry_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_epoxy_actor_by_key_entry_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_epoxy_actor_by_key_entry_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_epoxy_actor_by_key_entry_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_epoxy_actor_by_key_entry_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_epoxy_actor_by_key_entry_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_epoxy_actor_by_key_entry_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	KvValue,
	PEGBOARD_ACTOR,
	v1::KvValue,
	v2::KvValue,
	v3::KvValue,
	v4::KvValue,
	v5::KvValue,
	v6::KvValue,
	v7::KvValue,
	v8::KvValue,
	v9::KvValue,
	v10::KvValue,
	v11::KvValue,
	up::convert_kv_value_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_kv_value_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_kv_value_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_kv_value_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_kv_value_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_kv_value_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_kv_value_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_kv_value_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	EnvoyData,
	PEGBOARD_ACTOR,
	v1::EnvoyData,
	v2::EnvoyData,
	v3::EnvoyData,
	v4::EnvoyData,
	v5::EnvoyData,
	v6::EnvoyData,
	v7::EnvoyData,
	v8::EnvoyData,
	v9::EnvoyData,
	v10::EnvoyData,
	v11::EnvoyData,
	up::convert_envoy_data_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_envoy_data_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_envoy_data_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_envoy_data_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_envoy_data_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_envoy_data_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_envoy_data_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_envoy_data_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	EnvoyUpsertRequest,
	PEGBOARD_ACTOR,
	v1::EnvoyUpsertRequest,
	v2::EnvoyUpsertRequest,
	v3::EnvoyUpsertRequest,
	v4::EnvoyUpsertRequest,
	v5::EnvoyUpsertRequest,
	v6::EnvoyUpsertRequest,
	v7::EnvoyUpsertRequest,
	v8::EnvoyUpsertRequest,
	v9::EnvoyUpsertRequest,
	v10::EnvoyUpsertRequest,
	v11::EnvoyUpsertRequest,
	up::convert_envoy_upsert_request_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_envoy_upsert_request_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_envoy_upsert_request_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_envoy_upsert_request_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_envoy_upsert_request_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_envoy_upsert_request_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_envoy_upsert_request_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_envoy_upsert_request_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	EnvoyUpsertResponse,
	PEGBOARD_ACTOR,
	v1::EnvoyUpsertResponse,
	v2::EnvoyUpsertResponse,
	v3::EnvoyUpsertResponse,
	v4::EnvoyUpsertResponse,
	v5::EnvoyUpsertResponse,
	v6::EnvoyUpsertResponse,
	v7::EnvoyUpsertResponse,
	v8::EnvoyUpsertResponse,
	v9::EnvoyUpsertResponse,
	v10::EnvoyUpsertResponse,
	v11::EnvoyUpsertResponse,
	up::convert_envoy_upsert_response_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_envoy_upsert_response_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_envoy_upsert_response_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_envoy_upsert_response_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_envoy_upsert_response_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_envoy_upsert_response_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_envoy_upsert_response_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_envoy_upsert_response_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	EnvoyReadRequest,
	PEGBOARD_ACTOR,
	v1::EnvoyReadRequest,
	v2::EnvoyReadRequest,
	v3::EnvoyReadRequest,
	v4::EnvoyReadRequest,
	v5::EnvoyReadRequest,
	v6::EnvoyReadRequest,
	v7::EnvoyReadRequest,
	v8::EnvoyReadRequest,
	v9::EnvoyReadRequest,
	v10::EnvoyReadRequest,
	v11::EnvoyReadRequest,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged
);

impl_versioned_v1_to_v11!(
	EnvoyReadResponse,
	PEGBOARD_ACTOR,
	v1::EnvoyReadResponse,
	v2::EnvoyReadResponse,
	v3::EnvoyReadResponse,
	v4::EnvoyReadResponse,
	v5::EnvoyReadResponse,
	v6::EnvoyReadResponse,
	v7::EnvoyReadResponse,
	v8::EnvoyReadResponse,
	v9::EnvoyReadResponse,
	v10::EnvoyReadResponse,
	v11::EnvoyReadResponse,
	up::convert_envoy_read_response_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_envoy_read_response_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_envoy_read_response_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_envoy_read_response_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_envoy_read_response_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_envoy_read_response_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_envoy_read_response_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_envoy_read_response_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	IndexInsertEnvoyRequest,
	PEGBOARD_ACTOR,
	v1::IndexInsertEnvoyRequest,
	v2::IndexInsertEnvoyRequest,
	v3::IndexInsertEnvoyRequest,
	v4::IndexInsertEnvoyRequest,
	v5::IndexInsertEnvoyRequest,
	v6::IndexInsertEnvoyRequest,
	v7::IndexInsertEnvoyRequest,
	v8::IndexInsertEnvoyRequest,
	v9::IndexInsertEnvoyRequest,
	v10::IndexInsertEnvoyRequest,
	v11::IndexInsertEnvoyRequest,
	up::convert_index_insert_envoy_request_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_index_insert_envoy_request_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_index_insert_envoy_request_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_index_insert_envoy_request_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_index_insert_envoy_request_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_index_insert_envoy_request_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_index_insert_envoy_request_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_index_insert_envoy_request_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	IndexInsertEnvoyResponse,
	PEGBOARD_ACTOR,
	v1::IndexInsertEnvoyResponse,
	v2::IndexInsertEnvoyResponse,
	v3::IndexInsertEnvoyResponse,
	v4::IndexInsertEnvoyResponse,
	v5::IndexInsertEnvoyResponse,
	v6::IndexInsertEnvoyResponse,
	v7::IndexInsertEnvoyResponse,
	v8::IndexInsertEnvoyResponse,
	v9::IndexInsertEnvoyResponse,
	v10::IndexInsertEnvoyResponse,
	v11::IndexInsertEnvoyResponse,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged
);

impl_versioned_v1_to_v11!(
	IndexUpsertActiveEnvoyRequest,
	PEGBOARD_ACTOR,
	v1::IndexUpsertActiveEnvoyRequest,
	v2::IndexUpsertActiveEnvoyRequest,
	v3::IndexUpsertActiveEnvoyRequest,
	v4::IndexUpsertActiveEnvoyRequest,
	v5::IndexUpsertActiveEnvoyRequest,
	v6::IndexUpsertActiveEnvoyRequest,
	v7::IndexUpsertActiveEnvoyRequest,
	v8::IndexUpsertActiveEnvoyRequest,
	v9::IndexUpsertActiveEnvoyRequest,
	v10::IndexUpsertActiveEnvoyRequest,
	v11::IndexUpsertActiveEnvoyRequest,
	up::convert_index_upsert_active_envoy_request_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_index_upsert_active_envoy_request_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_index_upsert_active_envoy_request_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_index_upsert_active_envoy_request_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_index_upsert_active_envoy_request_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_index_upsert_active_envoy_request_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_index_upsert_active_envoy_request_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_index_upsert_active_envoy_request_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	IndexUpsertActiveEnvoyResponse,
	PEGBOARD_ACTOR,
	v1::IndexUpsertActiveEnvoyResponse,
	v2::IndexUpsertActiveEnvoyResponse,
	v3::IndexUpsertActiveEnvoyResponse,
	v4::IndexUpsertActiveEnvoyResponse,
	v5::IndexUpsertActiveEnvoyResponse,
	v6::IndexUpsertActiveEnvoyResponse,
	v7::IndexUpsertActiveEnvoyResponse,
	v8::IndexUpsertActiveEnvoyResponse,
	v9::IndexUpsertActiveEnvoyResponse,
	v10::IndexUpsertActiveEnvoyResponse,
	v11::IndexUpsertActiveEnvoyResponse,
	up::convert_index_upsert_active_envoy_response_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_index_upsert_active_envoy_response_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_index_upsert_active_envoy_response_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_index_upsert_active_envoy_response_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_index_upsert_active_envoy_response_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_index_upsert_active_envoy_response_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_index_upsert_active_envoy_response_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_index_upsert_active_envoy_response_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	IndexDeleteActiveEnvoyRequest,
	PEGBOARD_ACTOR,
	v1::IndexDeleteActiveEnvoyRequest,
	v2::IndexDeleteActiveEnvoyRequest,
	v3::IndexDeleteActiveEnvoyRequest,
	v4::IndexDeleteActiveEnvoyRequest,
	v5::IndexDeleteActiveEnvoyRequest,
	v6::IndexDeleteActiveEnvoyRequest,
	v7::IndexDeleteActiveEnvoyRequest,
	v8::IndexDeleteActiveEnvoyRequest,
	v9::IndexDeleteActiveEnvoyRequest,
	v10::IndexDeleteActiveEnvoyRequest,
	v11::IndexDeleteActiveEnvoyRequest,
	up::convert_index_delete_active_envoy_request_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_index_delete_active_envoy_request_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_index_delete_active_envoy_request_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_index_delete_active_envoy_request_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_index_delete_active_envoy_request_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_index_delete_active_envoy_request_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_index_delete_active_envoy_request_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_index_delete_active_envoy_request_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	IndexDeleteActiveEnvoyResponse,
	PEGBOARD_ACTOR,
	v1::IndexDeleteActiveEnvoyResponse,
	v2::IndexDeleteActiveEnvoyResponse,
	v3::IndexDeleteActiveEnvoyResponse,
	v4::IndexDeleteActiveEnvoyResponse,
	v5::IndexDeleteActiveEnvoyResponse,
	v6::IndexDeleteActiveEnvoyResponse,
	v7::IndexDeleteActiveEnvoyResponse,
	v8::IndexDeleteActiveEnvoyResponse,
	v9::IndexDeleteActiveEnvoyResponse,
	v10::IndexDeleteActiveEnvoyResponse,
	v11::IndexDeleteActiveEnvoyResponse,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged
);

impl_versioned_v1_to_v11!(
	IndexPutEnvoyPoolRequest,
	PEGBOARD_ACTOR,
	v1::IndexPutEnvoyPoolRequest,
	v2::IndexPutEnvoyPoolRequest,
	v3::IndexPutEnvoyPoolRequest,
	v4::IndexPutEnvoyPoolRequest,
	v5::IndexPutEnvoyPoolRequest,
	v6::IndexPutEnvoyPoolRequest,
	v7::IndexPutEnvoyPoolRequest,
	v8::IndexPutEnvoyPoolRequest,
	v9::IndexPutEnvoyPoolRequest,
	v10::IndexPutEnvoyPoolRequest,
	v11::IndexPutEnvoyPoolRequest,
	up::convert_index_put_envoy_pool_request_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_index_put_envoy_pool_request_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_index_put_envoy_pool_request_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_index_put_envoy_pool_request_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_index_put_envoy_pool_request_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_index_put_envoy_pool_request_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_index_put_envoy_pool_request_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_index_put_envoy_pool_request_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	IndexPutEnvoyPoolResponse,
	PEGBOARD_ACTOR,
	v1::IndexPutEnvoyPoolResponse,
	v2::IndexPutEnvoyPoolResponse,
	v3::IndexPutEnvoyPoolResponse,
	v4::IndexPutEnvoyPoolResponse,
	v5::IndexPutEnvoyPoolResponse,
	v6::IndexPutEnvoyPoolResponse,
	v7::IndexPutEnvoyPoolResponse,
	v8::IndexPutEnvoyPoolResponse,
	v9::IndexPutEnvoyPoolResponse,
	v10::IndexPutEnvoyPoolResponse,
	v11::IndexPutEnvoyPoolResponse,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged
);

impl_versioned_v1_to_v11!(
	IndexListEnvoyPoolsRequest,
	PEGBOARD_ACTOR,
	v1::IndexListEnvoyPoolsRequest,
	v2::IndexListEnvoyPoolsRequest,
	v3::IndexListEnvoyPoolsRequest,
	v4::IndexListEnvoyPoolsRequest,
	v5::IndexListEnvoyPoolsRequest,
	v6::IndexListEnvoyPoolsRequest,
	v7::IndexListEnvoyPoolsRequest,
	v8::IndexListEnvoyPoolsRequest,
	v9::IndexListEnvoyPoolsRequest,
	v10::IndexListEnvoyPoolsRequest,
	v11::IndexListEnvoyPoolsRequest,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged,
	unchanged
);

impl_versioned_v1_to_v11!(
	IndexListEnvoyPoolsResponse,
	PEGBOARD_ACTOR,
	v1::IndexListEnvoyPoolsResponse,
	v2::IndexListEnvoyPoolsResponse,
	v3::IndexListEnvoyPoolsResponse,
	v4::IndexListEnvoyPoolsResponse,
	v5::IndexListEnvoyPoolsResponse,
	v6::IndexListEnvoyPoolsResponse,
	v7::IndexListEnvoyPoolsResponse,
	v8::IndexListEnvoyPoolsResponse,
	v9::IndexListEnvoyPoolsResponse,
	v10::IndexListEnvoyPoolsResponse,
	v11::IndexListEnvoyPoolsResponse,
	up::convert_index_list_envoy_pools_response_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_index_list_envoy_pools_response_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_index_list_envoy_pools_response_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_index_list_envoy_pools_response_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_index_list_envoy_pools_response_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_index_list_envoy_pools_response_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_index_list_envoy_pools_response_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_index_list_envoy_pools_response_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	IndexListActiveEnvoysRequest,
	PEGBOARD_ACTOR,
	v1::IndexListActiveEnvoysRequest,
	v2::IndexListActiveEnvoysRequest,
	v3::IndexListActiveEnvoysRequest,
	v4::IndexListActiveEnvoysRequest,
	v5::IndexListActiveEnvoysRequest,
	v6::IndexListActiveEnvoysRequest,
	v7::IndexListActiveEnvoysRequest,
	v8::IndexListActiveEnvoysRequest,
	v9::IndexListActiveEnvoysRequest,
	v10::IndexListActiveEnvoysRequest,
	v11::IndexListActiveEnvoysRequest,
	up::convert_index_list_active_envoys_request_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_index_list_active_envoys_request_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_index_list_active_envoys_request_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_index_list_active_envoys_request_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_index_list_active_envoys_request_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_index_list_active_envoys_request_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_index_list_active_envoys_request_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_index_list_active_envoys_request_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	IndexListActiveEnvoysResponse,
	PEGBOARD_ACTOR,
	v1::IndexListActiveEnvoysResponse,
	v2::IndexListActiveEnvoysResponse,
	v3::IndexListActiveEnvoysResponse,
	v4::IndexListActiveEnvoysResponse,
	v5::IndexListActiveEnvoysResponse,
	v6::IndexListActiveEnvoysResponse,
	v7::IndexListActiveEnvoysResponse,
	v8::IndexListActiveEnvoysResponse,
	v9::IndexListActiveEnvoysResponse,
	v10::IndexListActiveEnvoysResponse,
	v11::IndexListActiveEnvoysResponse,
	up::convert_index_list_active_envoys_response_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_index_list_active_envoys_response_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_index_list_active_envoys_response_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_index_list_active_envoys_response_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_index_list_active_envoys_response_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_index_list_active_envoys_response_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_index_list_active_envoys_response_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_index_list_active_envoys_response_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	IndexListActiveEnvoyStatesRequest,
	PEGBOARD_ACTOR,
	v1::IndexListActiveEnvoyStatesRequest,
	v2::IndexListActiveEnvoyStatesRequest,
	v3::IndexListActiveEnvoyStatesRequest,
	v4::IndexListActiveEnvoyStatesRequest,
	v5::IndexListActiveEnvoyStatesRequest,
	v6::IndexListActiveEnvoyStatesRequest,
	v7::IndexListActiveEnvoyStatesRequest,
	v8::IndexListActiveEnvoyStatesRequest,
	v9::IndexListActiveEnvoyStatesRequest,
	v10::IndexListActiveEnvoyStatesRequest,
	v11::IndexListActiveEnvoyStatesRequest,
	up::convert_index_list_active_envoy_states_request_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_index_list_active_envoy_states_request_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_index_list_active_envoy_states_request_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_index_list_active_envoy_states_request_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_index_list_active_envoy_states_request_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_index_list_active_envoy_states_request_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_index_list_active_envoy_states_request_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_index_list_active_envoy_states_request_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	IndexListActiveEnvoyStatesResponse,
	PEGBOARD_ACTOR,
	v1::IndexListActiveEnvoyStatesResponse,
	v2::IndexListActiveEnvoyStatesResponse,
	v3::IndexListActiveEnvoyStatesResponse,
	v4::IndexListActiveEnvoyStatesResponse,
	v5::IndexListActiveEnvoyStatesResponse,
	v6::IndexListActiveEnvoyStatesResponse,
	v7::IndexListActiveEnvoyStatesResponse,
	v8::IndexListActiveEnvoyStatesResponse,
	v9::IndexListActiveEnvoyStatesResponse,
	v10::IndexListActiveEnvoyStatesResponse,
	v11::IndexListActiveEnvoyStatesResponse,
	up::convert_index_list_active_envoy_states_response_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_index_list_active_envoy_states_response_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_index_list_active_envoy_states_response_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_index_list_active_envoy_states_response_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_index_list_active_envoy_states_response_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_index_list_active_envoy_states_response_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_index_list_active_envoy_states_response_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_index_list_active_envoy_states_response_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	ActiveEnvoyIndexEntry,
	PEGBOARD_ACTOR,
	v1::ActiveEnvoyIndexEntry,
	v2::ActiveEnvoyIndexEntry,
	v3::ActiveEnvoyIndexEntry,
	v4::ActiveEnvoyIndexEntry,
	v5::ActiveEnvoyIndexEntry,
	v6::ActiveEnvoyIndexEntry,
	v7::ActiveEnvoyIndexEntry,
	v8::ActiveEnvoyIndexEntry,
	v9::ActiveEnvoyIndexEntry,
	v10::ActiveEnvoyIndexEntry,
	v11::ActiveEnvoyIndexEntry,
	up::convert_active_envoy_index_entry_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_active_envoy_index_entry_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_active_envoy_index_entry_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_active_envoy_index_entry_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_active_envoy_index_entry_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_active_envoy_index_entry_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_active_envoy_index_entry_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_active_envoy_index_entry_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	ActiveEnvoyState,
	PEGBOARD_ACTOR,
	v1::ActiveEnvoyState,
	v2::ActiveEnvoyState,
	v3::ActiveEnvoyState,
	v4::ActiveEnvoyState,
	v5::ActiveEnvoyState,
	v6::ActiveEnvoyState,
	v7::ActiveEnvoyState,
	v8::ActiveEnvoyState,
	v9::ActiveEnvoyState,
	v10::ActiveEnvoyState,
	v11::ActiveEnvoyState,
	up::convert_active_envoy_state_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_active_envoy_state_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_active_envoy_state_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_active_envoy_state_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_active_envoy_state_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_active_envoy_state_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_active_envoy_state_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_active_envoy_state_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

// Legacy: a namespace record row in the shared catalog volume. Namespaces now live in their own
// namespace volumes (`pegboard.namespace`). Read only for a namespace written before namespace
// volumes, or created while the fleet cannot read them yet, until it is moved.
impl_versioned_v1_to_v11!(
	LegacyNamespaceRecord,
	PEGBOARD_ACTOR,
	v1::NamespaceRecord,
	v2::NamespaceRecord,
	v3::NamespaceRecord,
	v4::NamespaceRecord,
	v5::NamespaceRecord,
	v6::NamespaceRecord,
	v7::NamespaceRecord,
	v8::NamespaceRecord,
	v9::NamespaceRecord,
	v10::NamespaceRecord,
	v11::NamespaceRecord,
	up::convert_namespace_record_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_namespace_record_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_namespace_record_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_namespace_record_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_namespace_record_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_namespace_record_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_namespace_record_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_namespace_record_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

// Legacy: creates a record row in the shared catalog. New binaries send it only while the
// fleet cannot read namespace volumes; old binaries send it at any time.
impl_versioned_v1_to_v11!(
	LegacyNamespaceCreateRequest,
	PEGBOARD_ACTOR,
	v1::NamespaceCreateRequest,
	v2::NamespaceCreateRequest,
	v3::NamespaceCreateRequest,
	v4::NamespaceCreateRequest,
	v5::NamespaceCreateRequest,
	v6::NamespaceCreateRequest,
	v7::NamespaceCreateRequest,
	v8::NamespaceCreateRequest,
	v9::NamespaceCreateRequest,
	v10::NamespaceCreateRequest,
	v11::NamespaceCreateRequest,
	up::convert_namespace_create_request_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_namespace_create_request_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_namespace_create_request_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_namespace_create_request_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_namespace_create_request_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_namespace_create_request_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_namespace_create_request_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_namespace_create_request_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

// Legacy: the answer to [`LegacyNamespaceCreateRequest`].
impl_versioned_v1_to_v11!(
	LegacyNamespaceCreateResponse,
	PEGBOARD_ACTOR,
	v1::NamespaceCreateResponse,
	v2::NamespaceCreateResponse,
	v3::NamespaceCreateResponse,
	v4::NamespaceCreateResponse,
	v5::NamespaceCreateResponse,
	v6::NamespaceCreateResponse,
	v7::NamespaceCreateResponse,
	v8::NamespaceCreateResponse,
	v9::NamespaceCreateResponse,
	v10::NamespaceCreateResponse,
	v11::NamespaceCreateResponse,
	up::convert_namespace_create_response_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_namespace_create_response_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_namespace_create_response_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_namespace_create_response_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_namespace_create_response_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_namespace_create_response_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_namespace_create_response_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_namespace_create_response_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

// Legacy: reads one record row of the shared catalog. Sent for a name whose namespace volume
// holds no state yet, and by old binaries.
impl_versioned_v1_to_v11!(
	LegacyNamespaceReadRequest,
	PEGBOARD_ACTOR,
	v1::NamespaceReadRequest,
	v2::NamespaceReadRequest,
	v3::NamespaceReadRequest,
	v4::NamespaceReadRequest,
	v5::NamespaceReadRequest,
	v6::NamespaceReadRequest,
	v7::NamespaceReadRequest,
	v8::NamespaceReadRequest,
	v9::NamespaceReadRequest,
	v10::NamespaceReadRequest,
	v11::NamespaceReadRequest,
	up::convert_namespace_read_request_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_namespace_read_request_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_namespace_read_request_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_namespace_read_request_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_namespace_read_request_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_namespace_read_request_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_namespace_read_request_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_namespace_read_request_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

// Legacy: the answer to [`LegacyNamespaceReadRequest`].
impl_versioned_v1_to_v11!(
	LegacyNamespaceReadResponse,
	PEGBOARD_ACTOR,
	v1::NamespaceReadResponse,
	v2::NamespaceReadResponse,
	v3::NamespaceReadResponse,
	v4::NamespaceReadResponse,
	v5::NamespaceReadResponse,
	v6::NamespaceReadResponse,
	v7::NamespaceReadResponse,
	v8::NamespaceReadResponse,
	v9::NamespaceReadResponse,
	v10::NamespaceReadResponse,
	v11::NamespaceReadResponse,
	up::convert_namespace_read_response_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_namespace_read_response_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_namespace_read_response_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_namespace_read_response_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_namespace_read_response_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_namespace_read_response_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_namespace_read_response_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_namespace_read_response_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

// Legacy: pages the shared catalog's record rows. Old binaries list namespaces with it; new
// binaries page the listing index, which merges these rows until none are left.
impl_versioned_v1_to_v11!(
	LegacyNamespaceListRequest,
	PEGBOARD_ACTOR,
	v1::NamespaceListRequest,
	v2::NamespaceListRequest,
	v3::NamespaceListRequest,
	v4::NamespaceListRequest,
	v5::NamespaceListRequest,
	v6::NamespaceListRequest,
	v7::NamespaceListRequest,
	v8::NamespaceListRequest,
	v9::NamespaceListRequest,
	v10::NamespaceListRequest,
	v11::NamespaceListRequest,
	up::convert_namespace_list_request_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_namespace_list_request_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_namespace_list_request_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_namespace_list_request_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_namespace_list_request_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_namespace_list_request_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_namespace_list_request_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_namespace_list_request_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

// Legacy: the answer to [`LegacyNamespaceListRequest`].
impl_versioned_v1_to_v11!(
	LegacyNamespaceListResponse,
	PEGBOARD_ACTOR,
	v1::NamespaceListResponse,
	v2::NamespaceListResponse,
	v3::NamespaceListResponse,
	v4::NamespaceListResponse,
	v5::NamespaceListResponse,
	v6::NamespaceListResponse,
	v7::NamespaceListResponse,
	v8::NamespaceListResponse,
	v9::NamespaceListResponse,
	v10::NamespaceListResponse,
	v11::NamespaceListResponse,
	up::convert_namespace_list_response_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_namespace_list_response_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_namespace_list_response_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_namespace_list_response_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_namespace_list_response_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_namespace_list_response_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_namespace_list_response_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_namespace_list_response_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	NodePoolConfig,
	PEGBOARD_ACTOR,
	v1::NodePoolConfig,
	v2::NodePoolConfig,
	v3::NodePoolConfig,
	v4::NodePoolConfig,
	v5::NodePoolConfig,
	v6::NodePoolConfig,
	v7::NodePoolConfig,
	v8::NodePoolConfig,
	v9::NodePoolConfig,
	v10::NodePoolConfig,
	v11::NodePoolConfig,
	up::convert_node_pool_config_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_node_pool_config_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_node_pool_config_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_node_pool_config_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_node_pool_config_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_node_pool_config_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_node_pool_config_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_node_pool_config_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	PoolRequest,
	PEGBOARD_ACTOR,
	v1::PoolRequest,
	v2::PoolRequest,
	v3::PoolRequest,
	v4::PoolRequest,
	v5::PoolRequest,
	v6::PoolRequest,
	v7::PoolRequest,
	v8::PoolRequest,
	v9::PoolRequest,
	v10::PoolRequest,
	v11::PoolRequest,
	up::convert_pool_request_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_pool_request_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_pool_request_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_pool_request_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_pool_request_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_pool_request_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_pool_request_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_pool_request_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	PoolResponse,
	PEGBOARD_ACTOR,
	v1::PoolResponse,
	v2::PoolResponse,
	v3::PoolResponse,
	v4::PoolResponse,
	v5::PoolResponse,
	v6::PoolResponse,
	v7::PoolResponse,
	v8::PoolResponse,
	v9::PoolResponse,
	v10::PoolResponse,
	v11::PoolResponse,
	up::convert_pool_response_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_pool_response_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_pool_response_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_pool_response_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_pool_response_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_pool_response_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_pool_response_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_pool_response_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	PoolLease,
	PEGBOARD_ACTOR,
	v1::PoolLease,
	v2::PoolLease,
	v3::PoolLease,
	v4::PoolLease,
	v5::PoolLease,
	v6::PoolLease,
	v7::PoolLease,
	v8::PoolLease,
	v9::PoolLease,
	v10::PoolLease,
	v11::PoolLease,
	up::convert_pool_lease_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_pool_lease_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_pool_lease_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_pool_lease_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_pool_lease_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_pool_lease_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_pool_lease_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_pool_lease_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	PoolListRequest,
	PEGBOARD_ACTOR,
	v1::PoolListRequest,
	v2::PoolListRequest,
	v3::PoolListRequest,
	v4::PoolListRequest,
	v5::PoolListRequest,
	v6::PoolListRequest,
	v7::PoolListRequest,
	v8::PoolListRequest,
	v9::PoolListRequest,
	v10::PoolListRequest,
	v11::PoolListRequest,
	up::convert_pool_list_request_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_pool_list_request_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_pool_list_request_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_pool_list_request_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_pool_list_request_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_pool_list_request_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_pool_list_request_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_pool_list_request_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v1_to_v11!(
	PoolListResponse,
	PEGBOARD_ACTOR,
	v1::PoolListResponse,
	v2::PoolListResponse,
	v3::PoolListResponse,
	v4::PoolListResponse,
	v5::PoolListResponse,
	v6::PoolListResponse,
	v7::PoolListResponse,
	v8::PoolListResponse,
	v9::PoolListResponse,
	v10::PoolListResponse,
	v11::PoolListResponse,
	up::convert_pool_list_response_pegboard_actor_v1_to_pegboard_actor_v2,
	down::convert_pool_list_response_pegboard_actor_v2_to_pegboard_actor_v1,
	up23::convert_pool_list_response_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_pool_list_response_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_pool_list_response_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_pool_list_response_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_pool_list_response_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_pool_list_response_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v2_to_v11!(
	MigrateFromV2Begin,
	PEGBOARD_ACTOR,
	v2::MigrateFromV2Begin,
	v3::MigrateFromV2Begin,
	v4::MigrateFromV2Begin,
	v5::MigrateFromV2Begin,
	v6::MigrateFromV2Begin,
	v7::MigrateFromV2Begin,
	v8::MigrateFromV2Begin,
	v9::MigrateFromV2Begin,
	v10::MigrateFromV2Begin,
	v11::MigrateFromV2Begin,
	up23::convert_migrate_from_v2_begin_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_migrate_from_v2_begin_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_migrate_from_v2_begin_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_migrate_from_v2_begin_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_migrate_from_v2_begin_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_migrate_from_v2_begin_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v2_to_v11!(
	ActorMigrateFromV2BeginResponse,
	PEGBOARD_ACTOR,
	v2::ActorMigrateFromV2BeginResponse,
	v3::ActorMigrateFromV2BeginResponse,
	v4::ActorMigrateFromV2BeginResponse,
	v5::ActorMigrateFromV2BeginResponse,
	v6::ActorMigrateFromV2BeginResponse,
	v7::ActorMigrateFromV2BeginResponse,
	v8::ActorMigrateFromV2BeginResponse,
	v9::ActorMigrateFromV2BeginResponse,
	v10::ActorMigrateFromV2BeginResponse,
	v11::ActorMigrateFromV2BeginResponse,
	up23::convert_actor_migrate_from_v2_begin_response_pegboard_actor_v2_to_pegboard_actor_v3,
	down32::convert_actor_migrate_from_v2_begin_response_pegboard_actor_v3_to_pegboard_actor_v2,
	up34::convert_actor_migrate_from_v2_begin_response_pegboard_actor_v3_to_pegboard_actor_v4,
	down43::convert_actor_migrate_from_v2_begin_response_pegboard_actor_v4_to_pegboard_actor_v3,
	up45::convert_actor_migrate_from_v2_begin_response_pegboard_actor_v4_to_pegboard_actor_v5,
	down54::convert_actor_migrate_from_v2_begin_response_pegboard_actor_v5_to_pegboard_actor_v4,
	upgrade_v5_v6,
	downgrade_v6_v5,
	upgrade_v6_v7,
	downgrade_v7_v6,
	upgrade_v7_v8,
	downgrade_v8_v7,
	upgrade_v8_v9,
	downgrade_v9_v8,
	upgrade_v9_v10,
	downgrade_v10_v9,
	upgrade_v10_v11,
	downgrade_v11_v10
);

impl_versioned_v6_to_v11!(
	/// Legacy: the backfill's read of an actor's scheduled alarm, which versions 1 to 5 never
	/// had.
	LegacyActorAlarmReadRequest,
	v6::LegacyActorAlarmReadRequest,
	v7::LegacyActorAlarmReadRequest,
	v8::LegacyActorAlarmReadRequest,
	v9::LegacyActorAlarmReadRequest,
	v10::LegacyActorAlarmReadRequest,
	v11::LegacyActorAlarmReadRequest
);

impl_versioned_v6_to_v11!(
	/// Legacy: see [`LegacyActorAlarmReadRequest`].
	LegacyActorAlarmReadResponse,
	v6::LegacyActorAlarmReadResponse,
	v7::LegacyActorAlarmReadResponse,
	v8::LegacyActorAlarmReadResponse,
	v9::LegacyActorAlarmReadResponse,
	v10::LegacyActorAlarmReadResponse,
	v11::LegacyActorAlarmReadResponse
);

impl_versioned_v8_to_v11!(
	/// One entry of a namespace's lost actor index, which versions 1 to 7 never had.
	IndexLostActorCursor,
	v8::IndexLostActorCursor, v9::IndexLostActorCursor,
	v10::IndexLostActorCursor,
	v11::IndexLostActorCursor
);

impl_versioned_v8_to_v11!(
	IndexInsertLostActorRequest,
	v8::IndexInsertLostActorRequest,
	v9::IndexInsertLostActorRequest,
	v10::IndexInsertLostActorRequest,
	v11::IndexInsertLostActorRequest
);

impl_versioned_v8_to_v11!(
	IndexInsertLostActorResponse,
	v8::IndexInsertLostActorResponse,
	v9::IndexInsertLostActorResponse,
	v10::IndexInsertLostActorResponse,
	v11::IndexInsertLostActorResponse
);

impl_versioned_v8_to_v11!(
	IndexDeleteLostActorRequest,
	v8::IndexDeleteLostActorRequest,
	v9::IndexDeleteLostActorRequest,
	v10::IndexDeleteLostActorRequest,
	v11::IndexDeleteLostActorRequest
);

impl_versioned_v8_to_v11!(
	IndexDeleteLostActorResponse,
	v8::IndexDeleteLostActorResponse,
	v9::IndexDeleteLostActorResponse,
	v10::IndexDeleteLostActorResponse,
	v11::IndexDeleteLostActorResponse
);

impl_versioned_v8_to_v11!(
	IndexListLostActorsRequest,
	v8::IndexListLostActorsRequest,
	v9::IndexListLostActorsRequest,
	v10::IndexListLostActorsRequest,
	v11::IndexListLostActorsRequest
);

impl_versioned_v8_to_v11!(
	IndexListLostActorsResponse,
	v8::IndexListLostActorsResponse,
	v9::IndexListLostActorsResponse,
	v10::IndexListLostActorsResponse,
	v11::IndexListLostActorsResponse
);
