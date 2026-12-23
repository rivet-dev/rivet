//! Plain C types shared by every entry point: status codes, borrowed byte and
//! string views, headers, and the opaque owned error.

use std::ffi::c_char;

use rivet_error::RivetError;

/// Result of every fallible entry point. Structured failures also fill the
/// `out_error` parameter.
#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum rk_status {
	RK_STATUS_OK = 0,
	/// The operation failed with a structured error (see `out_error`).
	RK_STATUS_ERROR = 1,
	/// A handle, pointer or argument was invalid for this call.
	RK_STATUS_INVALID_ARG = 2,
	/// The target is not in a state that allows this call.
	RK_STATUS_INVALID_STATE = 3,
	RK_STATUS_NOT_FOUND = 4,
	/// The completion queue is full; the operation was refused at admission.
	RK_STATUS_OVERLOADED = 5,
	/// The reply arrived after core stopped waiting for it.
	RK_STATUS_STALE_REPLY = 6,
	/// The completion queue is closed and drained.
	RK_STATUS_CLOSED = 7,
	/// A previous panic poisoned the runtime; every call fails from now on.
	RK_STATUS_POISONED = 8,
	/// This call panicked. The runtime is now poisoned.
	RK_STATUS_PANIC = 9,
}

/// A borrowed byte range. Input views are valid for the duration of the call;
/// output views are valid until the batch or value that owns them is released.
#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_bytes {
	pub ptr: *const u8,
	pub len: usize,
}

/// A borrowed UTF-8 string, length-delimited and never NUL-terminated.
#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_str {
	pub ptr: *const c_char,
	pub len: usize,
}

#[repr(C)]
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, Debug)]
pub struct rk_header {
	pub name: rk_str,
	pub value: rk_str,
}

impl rk_bytes {
	pub(crate) const EMPTY: Self = Self {
		ptr: std::ptr::null(),
		len: 0,
	};

	pub(crate) fn view(bytes: &[u8]) -> Self {
		Self {
			ptr: bytes.as_ptr(),
			len: bytes.len(),
		}
	}

	/// Copies a caller-owned view. A null pointer with zero length is empty.
	pub(crate) unsafe fn to_vec(self) -> Vec<u8> {
		if self.ptr.is_null() || self.len == 0 {
			return Vec::new();
		}
		// SAFETY: the caller promises `ptr` points at `len` readable bytes for
		// the duration of the call.
		unsafe { std::slice::from_raw_parts(self.ptr, self.len).to_vec() }
	}
}

impl rk_str {
	pub(crate) const EMPTY: Self = Self {
		ptr: std::ptr::null(),
		len: 0,
	};

	pub(crate) fn view(text: &str) -> Self {
		Self {
			ptr: text.as_ptr().cast(),
			len: text.len(),
		}
	}

	/// Copies a caller-owned view, rejecting invalid UTF-8.
	pub(crate) unsafe fn to_string(self) -> Result<String, FfiError> {
		if self.ptr.is_null() || self.len == 0 {
			return Ok(String::new());
		}
		// SAFETY: the caller promises `ptr` points at `len` readable bytes for
		// the duration of the call.
		let bytes = unsafe { std::slice::from_raw_parts(self.ptr.cast::<u8>(), self.len) };
		std::str::from_utf8(bytes)
			.map(str::to_owned)
			.map_err(|_| FfiError::invalid_arg("string is not valid UTF-8"))
	}
}

/// A structured error: the RivetKit `group`, `code`, `message` and JSON
/// `metadata`. Owned by the caller once returned; free with `rk_error_free`.
#[allow(non_camel_case_types)]
pub struct rk_error {
	group: String,
	code: String,
	message: String,
	metadata_json: String,
}

impl rk_error {
	pub(crate) fn from_anyhow(error: &anyhow::Error) -> Self {
		let extracted = RivetError::extract(error);
		Self {
			group: extracted.group().to_owned(),
			code: extracted.code().to_owned(),
			message: extracted.message().to_owned(),
			metadata_json: extracted
				.metadata()
				.map(|metadata| metadata.to_string())
				.unwrap_or_default(),
		}
	}

	pub(crate) fn new(group: &str, code: &str, message: &str, metadata_json: &str) -> Self {
		Self {
			group: group.to_owned(),
			code: code.to_owned(),
			message: message.to_owned(),
			metadata_json: metadata_json.to_owned(),
		}
	}
}

/// The error a failed entry point reports. `status` is what the entry point
/// returns; `error` is the structured payload handed to the caller.
pub(crate) struct FfiError {
	pub(crate) status: rk_status,
	pub(crate) error: Option<anyhow::Error>,
}

impl FfiError {
	pub(crate) fn invalid_arg(message: impl Into<String>) -> Self {
		Self {
			status: rk_status::RK_STATUS_INVALID_ARG,
			error: Some(anyhow::anyhow!("{}", message.into())),
		}
	}

	pub(crate) fn invalid_state(message: impl Into<String>) -> Self {
		Self {
			status: rk_status::RK_STATUS_INVALID_STATE,
			error: Some(anyhow::anyhow!("{}", message.into())),
		}
	}

	pub(crate) fn status(status: rk_status) -> Self {
		Self {
			status,
			error: None,
		}
	}
}

impl From<anyhow::Error> for FfiError {
	fn from(error: anyhow::Error) -> Self {
		Self {
			status: rk_status::RK_STATUS_ERROR,
			error: Some(error),
		}
	}
}

/// Writes `error` to `out_error` when the caller asked for it.
pub(crate) unsafe fn write_error(out_error: *mut *mut rk_error, error: rk_error) {
	if out_error.is_null() {
		return;
	}
	// SAFETY: the caller passed a writable pointer slot.
	unsafe { *out_error = Box::into_raw(Box::new(error)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_error_group(error: *const rk_error) -> rk_str {
	// SAFETY: the caller owns `error` and has not freed it.
	match unsafe { error.as_ref() } {
		Some(error) => rk_str::view(&error.group),
		None => rk_str::EMPTY,
	}
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_error_code(error: *const rk_error) -> rk_str {
	// SAFETY: see `rk_error_group`.
	match unsafe { error.as_ref() } {
		Some(error) => rk_str::view(&error.code),
		None => rk_str::EMPTY,
	}
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_error_message(error: *const rk_error) -> rk_str {
	// SAFETY: see `rk_error_group`.
	match unsafe { error.as_ref() } {
		Some(error) => rk_str::view(&error.message),
		None => rk_str::EMPTY,
	}
}

/// The error's metadata as JSON text, empty when the error carries none.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_error_metadata_json(error: *const rk_error) -> rk_str {
	// SAFETY: see `rk_error_group`.
	match unsafe { error.as_ref() } {
		Some(error) => rk_str::view(&error.metadata_json),
		None => rk_str::EMPTY,
	}
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_error_free(error: *mut rk_error) {
	if error.is_null() {
		return;
	}
	// SAFETY: `error` came from `write_error` and is freed exactly once by the caller.
	drop(unsafe { Box::from_raw(error) });
}

/// A byte buffer owned by the library, returned by sync getters. Free with
/// `rk_buffer_free`.
#[allow(non_camel_case_types)]
pub struct rk_buffer {
	bytes: Vec<u8>,
}

impl rk_buffer {
	pub(crate) fn new(bytes: Vec<u8>) -> *mut Self {
		Box::into_raw(Box::new(Self { bytes }))
	}
}

/// Hands `bytes` to the caller as an owned buffer through `out`.
pub(crate) fn write_buffer(out: *mut *mut rk_buffer, bytes: Vec<u8>) -> Result<(), FfiError> {
	if out.is_null() {
		return Err(FfiError::invalid_arg("out is null"));
	}
	// SAFETY: `out` is a writable slot supplied by the caller.
	unsafe { *out = rk_buffer::new(bytes) };
	Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_buffer_bytes(buffer: *const rk_buffer) -> rk_bytes {
	// SAFETY: the caller owns `buffer` and has not freed it.
	match unsafe { buffer.as_ref() } {
		Some(buffer) => rk_bytes::view(&buffer.bytes),
		None => rk_bytes::EMPTY,
	}
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_buffer_free(buffer: *mut rk_buffer) {
	if buffer.is_null() {
		return;
	}
	// SAFETY: `buffer` came from `rk_buffer::new` and is freed exactly once.
	drop(unsafe { Box::from_raw(buffer) });
}
