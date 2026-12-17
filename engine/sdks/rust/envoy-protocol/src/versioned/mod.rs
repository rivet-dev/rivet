use anyhow::Result;
use vbare::{Bytes, DecodeError, DecodeErrorKind, Encode, EncodeError, Sink, Versioned};

use crate::generated::{v8, v9, v10, v11, v12, v13, v14};

mod v10_v11;
mod v11_v12;
mod v12_v13;
mod v13_v14;
mod v8_v9;
mod v9_v10;

/// The oldest Envoy protocol version a v3 Engine accepts. v8 shipped with RivetKit 2.3.20.
pub const MIN_PROTOCOL_VERSION: u16 = 8;

/// Refuses a version below [`MIN_PROTOCOL_VERSION`], which a v3 Engine never decodes.
fn unsupported(version: u16) -> DecodeError {
	DecodeError::with_detail(
		DecodeErrorKind::UnsupportedVersion,
		0,
		format!(
			"unsupported envoy protocol version {version}, the oldest supported is {MIN_PROTOCOL_VERSION}"
		),
	)
}

/// Implements [`Versioned`] for an envelope `enum $name { V8(v8::$name), V9(v9::$name), V10(v10::$name), V11(v11::$name), V12(v12::$name), V13(v13::$name), V14(v14::$name) }` with the converters
/// between adjacent versions. Versions below v8 have converter slots that refuse, since nothing
/// below [`MIN_PROTOCOL_VERSION`] is ever decoded or encoded.
macro_rules! impl_versioned {
	(
		$name:ident,
		$up8:path,
		$down9:path,
		$up9:path,
		$down10:path,
		$up10:path,
		$down11:path,
		$up11:path,
		$down12:path,
		$up12:path,
		$down13:path,
		$up13:path,
		$down14:path
	) => {
		impl $name {
			fn refuse(self) -> Result<Self> {
				anyhow::bail!(
					"envoy protocol versions below {MIN_PROTOCOL_VERSION} are not supported"
				)
			}

			fn v8_to_v9(self) -> Result<Self> {
				match self {
					Self::V8(x) => Ok(Self::V9($up8(x)?)),
					Self::V9(_)
					| Self::V10(_)
					| Self::V11(_)
					| Self::V12(_)
					| Self::V13(_)
					| Self::V14(_) => {
						anyhow::bail!("expected envoy protocol v8")
					}
				}
			}

			fn v9_to_v10(self) -> Result<Self> {
				match self {
					Self::V9(x) => Ok(Self::V10($up9(x)?)),
					Self::V8(_)
					| Self::V10(_)
					| Self::V11(_)
					| Self::V12(_)
					| Self::V13(_)
					| Self::V14(_) => {
						anyhow::bail!("expected envoy protocol v9")
					}
				}
			}

			fn v10_to_v11(self) -> Result<Self> {
				match self {
					Self::V10(x) => Ok(Self::V11($up10(x)?)),
					Self::V8(_)
					| Self::V9(_)
					| Self::V11(_)
					| Self::V12(_)
					| Self::V13(_)
					| Self::V14(_) => {
						anyhow::bail!("expected envoy protocol v10")
					}
				}
			}

			fn v11_to_v12(self) -> Result<Self> {
				match self {
					Self::V11(x) => Ok(Self::V12($up11(x)?)),
					Self::V8(_)
					| Self::V9(_)
					| Self::V10(_)
					| Self::V12(_)
					| Self::V13(_)
					| Self::V14(_) => {
						anyhow::bail!("expected envoy protocol v11")
					}
				}
			}

			fn v12_to_v13(self) -> Result<Self> {
				match self {
					Self::V12(x) => Ok(Self::V13($up12(x)?)),
					Self::V8(_)
					| Self::V9(_)
					| Self::V10(_)
					| Self::V11(_)
					| Self::V13(_)
					| Self::V14(_) => {
						anyhow::bail!("expected envoy protocol v12")
					}
				}
			}

			fn v13_to_v14(self) -> Result<Self> {
				match self {
					Self::V13(x) => Ok(Self::V14($up13(x)?)),
					Self::V8(_)
					| Self::V9(_)
					| Self::V10(_)
					| Self::V11(_)
					| Self::V12(_)
					| Self::V14(_) => {
						anyhow::bail!("expected envoy protocol v13")
					}
				}
			}

			fn v14_to_v13(self) -> Result<Self> {
				match self {
					Self::V14(x) => Ok(Self::V13($down14(x)?)),
					Self::V8(_)
					| Self::V9(_)
					| Self::V10(_)
					| Self::V11(_)
					| Self::V12(_)
					| Self::V13(_) => {
						anyhow::bail!("expected envoy protocol v14")
					}
				}
			}

			fn v13_to_v12(self) -> Result<Self> {
				match self {
					Self::V13(x) => Ok(Self::V12($down13(x)?)),
					Self::V8(_)
					| Self::V9(_)
					| Self::V10(_)
					| Self::V11(_)
					| Self::V12(_)
					| Self::V14(_) => {
						anyhow::bail!("expected envoy protocol v13")
					}
				}
			}

			fn v12_to_v11(self) -> Result<Self> {
				match self {
					Self::V12(x) => Ok(Self::V11($down12(x)?)),
					Self::V8(_)
					| Self::V9(_)
					| Self::V10(_)
					| Self::V11(_)
					| Self::V13(_)
					| Self::V14(_) => {
						anyhow::bail!("expected envoy protocol v12")
					}
				}
			}

			fn v11_to_v10(self) -> Result<Self> {
				match self {
					Self::V11(x) => Ok(Self::V10($down11(x)?)),
					Self::V8(_)
					| Self::V9(_)
					| Self::V10(_)
					| Self::V12(_)
					| Self::V13(_)
					| Self::V14(_) => {
						anyhow::bail!("expected envoy protocol v11")
					}
				}
			}

			fn v10_to_v9(self) -> Result<Self> {
				match self {
					Self::V10(x) => Ok(Self::V9($down10(x)?)),
					Self::V8(_)
					| Self::V9(_)
					| Self::V11(_)
					| Self::V12(_)
					| Self::V13(_)
					| Self::V14(_) => {
						anyhow::bail!("expected envoy protocol v10")
					}
				}
			}

			fn v9_to_v8(self) -> Result<Self> {
				match self {
					Self::V9(x) => Ok(Self::V8($down9(x)?)),
					Self::V8(_)
					| Self::V10(_)
					| Self::V11(_)
					| Self::V12(_)
					| Self::V13(_)
					| Self::V14(_) => {
						anyhow::bail!("expected envoy protocol v9")
					}
				}
			}
		}

		impl Versioned for $name {
			type Latest = v14::$name;

			const LATEST: u16 = 14;

			const UPGRADES: &'static [vbare::Converter<Self>] = &[
				Self::refuse,
				Self::refuse,
				Self::refuse,
				Self::refuse,
				Self::refuse,
				Self::refuse,
				Self::refuse,
				Self::v8_to_v9,
				Self::v9_to_v10,
				Self::v10_to_v11,
				Self::v11_to_v12,
				Self::v12_to_v13,
				Self::v13_to_v14,
			];

			const DOWNGRADES: &'static [vbare::Converter<Self>] = &[
				Self::v14_to_v13,
				Self::v13_to_v12,
				Self::v12_to_v11,
				Self::v11_to_v10,
				Self::v10_to_v9,
				Self::v9_to_v8,
			];

			fn wrap_latest(latest: Self::Latest) -> Self {
				Self::V14(latest)
			}

			fn unwrap_latest(self) -> Result<Self::Latest> {
				match self {
					Self::V14(x) => Ok(x),
					Self::V8(_)
					| Self::V9(_)
					| Self::V10(_)
					| Self::V11(_)
					| Self::V12(_)
					| Self::V13(_) => {
						anyhow::bail!("expected envoy protocol v14")
					}
				}
			}

			fn decode_version(version: u16, body: Bytes) -> std::result::Result<Self, DecodeError> {
				match version {
					8 => Ok(Self::V8(<v8::$name as vbare::Body>::from_body(body)?)),
					9 => Ok(Self::V9(<v9::$name as vbare::Body>::from_body(body)?)),
					10 => Ok(Self::V10(<v10::$name as vbare::Body>::from_body(body)?)),
					11 => Ok(Self::V11(<v11::$name as vbare::Body>::from_body(body)?)),
					12 => Ok(Self::V12(<v12::$name as vbare::Body>::from_body(body)?)),
					13 => Ok(Self::V13(<v13::$name as vbare::Body>::from_body(body)?)),
					_ => Err(unsupported(version)),
				}
			}

			fn encode_version<S: Sink>(
				&self,
				version: u16,
				out: &mut S,
			) -> std::result::Result<(), EncodeError> {
				match (self, version) {
					(Self::V8(x), 8) => x.encode(out),
					(Self::V9(x), 9) => x.encode(out),
					(Self::V10(x), 10) => x.encode(out),
					(Self::V11(x), 11) => x.encode(out),
					(Self::V12(x), 12) => x.encode(out),
					(Self::V13(x), 13) => x.encode(out),
					(Self::V14(x), 14) => x.encode(out),
					(
						Self::V8(_)
						| Self::V9(_)
						| Self::V10(_)
						| Self::V11(_)
						| Self::V12(_)
						| Self::V13(_)
						| Self::V14(_),
						_,
					) => {
						return Err(EncodeError::UnsupportedVersion(version));
					}
				}
				Ok(())
			}
		}
	};
}

// MARK: ToEnvoy

pub enum ToEnvoy {
	V8(v8::ToEnvoy),
	V9(v9::ToEnvoy),
	V10(v10::ToEnvoy),
	V11(v11::ToEnvoy),
	V12(v12::ToEnvoy),
	V13(v13::ToEnvoy),
	V14(v14::ToEnvoy),
}

impl_versioned!(
	ToEnvoy,
	v8_v9::convert_to_envoy_v8_to_v9,
	v8_v9::convert_to_envoy_v9_to_v8,
	v9_v10::convert_to_envoy_v9_to_v10,
	v9_v10::convert_to_envoy_v10_to_v9,
	v10_v11::convert_to_envoy_v10_to_v11,
	v10_v11::convert_to_envoy_v11_to_v10,
	v11_v12::convert_to_envoy_v11_to_v12,
	v11_v12::convert_to_envoy_v12_to_v11,
	v12_v13::convert_to_envoy_v12_to_v13,
	v12_v13::convert_to_envoy_v13_to_v12,
	v13_v14::convert_to_envoy_v13_to_v14,
	v13_v14::convert_to_envoy_v14_to_v13
);

// MARK: ToRivet

pub enum ToRivet {
	V8(v8::ToRivet),
	V9(v9::ToRivet),
	V10(v10::ToRivet),
	V11(v11::ToRivet),
	V12(v12::ToRivet),
	V13(v13::ToRivet),
	V14(v14::ToRivet),
}

impl_versioned!(
	ToRivet,
	v8_v9::convert_to_rivet_v8_to_v9,
	v8_v9::convert_to_rivet_v9_to_v8,
	v9_v10::convert_to_rivet_v9_to_v10,
	v9_v10::convert_to_rivet_v10_to_v9,
	v10_v11::convert_to_rivet_v10_to_v11,
	v10_v11::convert_to_rivet_v11_to_v10,
	v11_v12::convert_to_rivet_v11_to_v12,
	v11_v12::convert_to_rivet_v12_to_v11,
	v12_v13::convert_to_rivet_v12_to_v13,
	v12_v13::convert_to_rivet_v13_to_v12,
	v13_v14::convert_to_rivet_v13_to_v14,
	v13_v14::convert_to_rivet_v14_to_v13
);

// MARK: ToPegboard

/// Pegboard-envoy's answers to pegboard's engine-internal requests. The union first exists in
/// v14, so it has no older variants: decoding a payload below v14 and encoding one below v14 both
/// fail, and a reply to a request written below v14 takes the legacy acknowledgement instead.
pub enum ToPegboard {
	V14(v14::ToPegboard),
}

impl Versioned for ToPegboard {
	type Latest = v14::ToPegboard;

	const LATEST: u16 = 14;

	fn wrap_latest(latest: Self::Latest) -> Self {
		Self::V14(latest)
	}

	fn unwrap_latest(self) -> Result<Self::Latest> {
		match self {
			Self::V14(x) => Ok(x),
		}
	}

	fn decode_version(version: u16, _body: Bytes) -> std::result::Result<Self, DecodeError> {
		Err(DecodeError::with_detail(
			DecodeErrorKind::UnsupportedVersion,
			0,
			format!("envoy protocol v{version} has no ToPegboard, which v14 added"),
		))
	}

	fn encode_version<S: Sink>(
		&self,
		version: u16,
		out: &mut S,
	) -> std::result::Result<(), EncodeError> {
		match (self, version) {
			(Self::V14(x), 14) => x.encode(out),
			(Self::V14(_), _) => return Err(EncodeError::UnsupportedVersion(version)),
		}
		Ok(())
	}
}
// MARK: Tests
