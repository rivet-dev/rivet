//! Owned byte buffer for the N-API boundary.
//!
//! `napi::bindgen_prelude::Buffer` keeps a `napi_ref` to the JavaScript `Buffer` and deletes it
//! on `Drop` through napi-rs's single process-wide `CUSTOM_GC_TSFN`, which is bound to the main
//! thread's `napi_env`. Dropping a worker-thread `Buffer` on a Tokio thread therefore calls
//! `napi_delete_reference` on the main thread's isolate with a reference owned by the worker's
//! isolate, corrupting V8 `GlobalHandles` and segfaulting Node.js.
//!
//! This `Buffer` copies bytes synchronously on the JavaScript thread during `FromNapiValue` and
//! never creates a `napi_ref`. Outbound `ToNapiValue` delegates to `napi::bindgen_prelude::Buffer`
//! constructed from a `Vec<u8>`, which holds no `napi_ref`.

use std::ops::Deref;
use std::ptr;
use std::slice;

use napi::bindgen_prelude::{FromNapiValue, ToNapiValue, TypeName, ValidateNapiValue};
use napi::{ValueType, check_status, sys};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Buffer(Vec<u8>);

impl Buffer {
	#[allow(dead_code)]
	pub fn into_vec(self) -> Vec<u8> {
		self.0
	}
}

impl From<Vec<u8>> for Buffer {
	fn from(value: Vec<u8>) -> Self {
		Self(value)
	}
}

impl From<&[u8]> for Buffer {
	fn from(value: &[u8]) -> Self {
		Self(value.to_vec())
	}
}

impl From<Buffer> for Vec<u8> {
	fn from(value: Buffer) -> Self {
		value.0
	}
}

impl AsRef<[u8]> for Buffer {
	fn as_ref(&self) -> &[u8] {
		&self.0
	}
}

impl Deref for Buffer {
	type Target = [u8];

	fn deref(&self) -> &Self::Target {
		&self.0
	}
}

impl TypeName for Buffer {
	fn type_name() -> &'static str {
		"Vec<u8>"
	}

	fn value_type() -> ValueType {
		ValueType::Object
	}
}

impl ValidateNapiValue for Buffer {
	unsafe fn validate(
		env: sys::napi_env,
		napi_val: sys::napi_value,
	) -> napi::Result<sys::napi_value> {
		unsafe { napi::bindgen_prelude::Buffer::validate(env, napi_val) }
	}
}

impl FromNapiValue for Buffer {
	unsafe fn from_napi_value(env: sys::napi_env, napi_val: sys::napi_value) -> napi::Result<Self> {
		let mut data = ptr::null_mut();
		let mut len = 0;
		check_status!(
			unsafe { sys::napi_get_buffer_info(env, napi_val, &mut data, &mut len) },
			"Failed to get Buffer pointer and length"
		)?;
		let bytes = if len == 0 || data.is_null() {
			Vec::new()
		} else {
			unsafe { slice::from_raw_parts(data as *const u8, len) }.to_vec()
		};
		Ok(Self(bytes))
	}
}

impl ToNapiValue for Buffer {
	unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> napi::Result<sys::napi_value> {
		unsafe {
			napi::bindgen_prelude::Buffer::to_napi_value(
				env,
				napi::bindgen_prelude::Buffer::from(val.0),
			)
		}
	}
}

impl ToNapiValue for &Buffer {
	unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> napi::Result<sys::napi_value> {
		unsafe { Buffer::to_napi_value(env, val.clone()) }
	}
}
