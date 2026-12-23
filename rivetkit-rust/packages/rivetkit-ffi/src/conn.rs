//! Connection handles: identity, params, hibernatable state, send and
//! disconnect.

use std::sync::Arc;

use rivetkit_core::ConnHandle;

use crate::cq::CompletionQueue;
use crate::handles::HandleKind;
use crate::payloads::OpResult;
use crate::registry::submit;
use crate::runtime::{enter, rk_runtime};
use crate::types::{FfiError, rk_buffer, rk_bytes, rk_error, rk_status, rk_str, write_buffer};

pub(crate) struct FfiConn {
	pub(crate) conn: ConnHandle,
	pub(crate) cq: Arc<CompletionQueue>,
}

fn get_conn(runtime: &rk_runtime, conn: u64) -> Result<Arc<FfiConn>, FfiError> {
	runtime.slab.get::<FfiConn>(conn, HandleKind::Conn)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_conn_id(
	runtime: *mut rk_runtime,
	conn: u64,
	out: *mut *mut rk_buffer,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let conn = get_conn(runtime, conn)?;
		write_buffer(out, conn.conn.id().as_bytes().to_vec())
	})
}

/// The connection parameters the client sent (CBOR).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_conn_params(
	runtime: *mut rk_runtime,
	conn: u64,
	out: *mut *mut rk_buffer,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let conn = get_conn(runtime, conn)?;
		write_buffer(out, conn.conn.params())
	})
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_conn_state(
	runtime: *mut rk_runtime,
	conn: u64,
	out: *mut *mut rk_buffer,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let conn = get_conn(runtime, conn)?;
		write_buffer(out, conn.conn.state())
	})
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_conn_set_state(
	runtime: *mut rk_runtime,
	conn: u64,
	state: rk_bytes,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let conn = get_conn(runtime, conn)?;
		// SAFETY: the caller promises the view is readable for the call.
		conn.conn.set_state(unsafe { state.to_vec() });
		Ok(())
	})
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_conn_is_hibernatable(
	runtime: *mut rk_runtime,
	conn: u64,
	out: *mut bool,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		if out.is_null() {
			return Err(FfiError::invalid_arg("out is null"));
		}
		let conn = get_conn(runtime, conn)?;
		// SAFETY: writable slot supplied by the caller.
		unsafe { *out = conn.conn.is_hibernatable() };
		Ok(())
	})
}

/// Sends an event to this connection.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_conn_send(
	runtime: *mut rk_runtime,
	conn: u64,
	name: rk_str,
	args: rk_bytes,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let conn = get_conn(runtime, conn)?;
		// SAFETY: the caller promises the views are readable for the call.
		let name = unsafe { name.to_string()? };
		let args = unsafe { args.to_vec() };
		conn.conn.send(&name, &args);
		Ok(())
	})
}

/// Disconnects with an optional reason; completes with a unit result.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_conn_disconnect(
	runtime: *mut rk_runtime,
	conn: u64,
	has_reason: bool,
	reason: rk_str,
	user_data: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		let conn = get_conn(runtime, conn)?;
		// SAFETY: the caller promises the view is readable for the call.
		let reason = if has_reason {
			Some(unsafe { reason.to_string()? })
		} else {
			None
		};
		let handle = conn.conn.clone();
		submit(runtime, Arc::clone(&conn.cq), user_data, async move {
			handle.disconnect(reason.as_deref()).await?;
			Ok(OpResult::Unit)
		});
		Ok(())
	})
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rk_conn_release(
	runtime: *mut rk_runtime,
	conn: u64,
	out_error: *mut *mut rk_error,
) -> rk_status {
	enter(runtime, out_error, |runtime| {
		runtime.slab.remove::<FfiConn>(conn, HandleKind::Conn)?;
		Ok(())
	})
}
