use crate::async_promise::spawn_promise;
use crate::buffer::Buffer;
use napi::{Env, JsObject};
use napi_derive::napi;
use rivetkit_core::{ActorContext as CoreActorContext, ListOpts};

use crate::types::{JsKvEntry, JsKvListOptions};
use crate::{NapiInvalidArgument, napi_anyhow_error};

#[napi]
pub struct Kv {
	inner: CoreActorContext,
}

impl Kv {
	pub(crate) fn new(inner: CoreActorContext) -> Self {
		Self { inner }
	}
}

#[napi]
#[allow(deprecated)]
impl Kv {
	#[napi(ts_return_type = "Promise<Buffer | null>")]
	pub fn get(&self, env: Env, key: Buffer) -> napi::Result<JsObject> {
		let inner = self.inner.clone();
		spawn_promise(env, async move {
			inner
				.kv_batch_get(&[key.as_ref()])
				.await
				.map(|mut values| values.pop().flatten().map(Buffer::from))
				.map_err(napi_anyhow_error)
		})
	}

	#[napi(ts_return_type = "Promise<void>")]
	pub fn put(&self, env: Env, key: Buffer, value: Buffer) -> napi::Result<JsObject> {
		let inner = self.inner.clone();
		spawn_promise(env, async move {
			inner
				.kv_batch_put(&[(key.as_ref(), value.as_ref())])
				.await
				.map_err(napi_anyhow_error)
		})
	}

	#[napi(ts_return_type = "Promise<void>")]
	pub fn delete(&self, env: Env, key: Buffer) -> napi::Result<JsObject> {
		let inner = self.inner.clone();
		spawn_promise(env, async move {
			inner
				.kv_batch_delete(&[key.as_ref()])
				.await
				.map_err(napi_anyhow_error)
		})
	}

	#[napi(ts_return_type = "Promise<void>")]
	pub fn delete_range(&self, env: Env, start: Buffer, end: Buffer) -> napi::Result<JsObject> {
		let inner = self.inner.clone();
		spawn_promise(env, async move {
			inner
				.kv_delete_range(start.as_ref(), end.as_ref())
				.await
				.map_err(napi_anyhow_error)
		})
	}

	#[napi(ts_return_type = "Promise<Array<JsKvEntry>>")]
	pub fn list_prefix(
		&self,
		env: Env,
		prefix: Buffer,
		options: Option<JsKvListOptions>,
	) -> napi::Result<JsObject> {
		let inner = self.inner.clone();
		spawn_promise(env, async move {
			inner
				.kv_list_prefix(prefix.as_ref(), list_opts(options)?)
				.await
				.map(js_kv_entries)
				.map_err(napi_anyhow_error)
		})
	}

	#[napi(ts_return_type = "Promise<Array<JsKvEntry>>")]
	pub fn list_range(
		&self,
		env: Env,
		start: Buffer,
		end: Buffer,
		options: Option<JsKvListOptions>,
	) -> napi::Result<JsObject> {
		let inner = self.inner.clone();
		spawn_promise(env, async move {
			inner
				.kv_list_range(start.as_ref(), end.as_ref(), list_opts(options)?)
				.await
				.map(js_kv_entries)
				.map_err(napi_anyhow_error)
		})
	}

	#[napi(ts_return_type = "Promise<Array<Buffer | undefined | null>>")]
	pub fn batch_get(&self, env: Env, keys: Vec<Buffer>) -> napi::Result<JsObject> {
		let inner = self.inner.clone();
		spawn_promise(env, async move {
			let key_refs: Vec<&[u8]> = keys.iter().map(Buffer::as_ref).collect();
			inner
				.kv_batch_get(&key_refs)
				.await
				.map(|values| {
					values
						.into_iter()
						.map(|value| value.map(Buffer::from))
						.collect::<Vec<_>>()
				})
				.map_err(napi_anyhow_error)
		})
	}

	#[napi(ts_return_type = "Promise<void>")]
	pub fn batch_put(&self, env: Env, entries: Vec<JsKvEntry>) -> napi::Result<JsObject> {
		let inner = self.inner.clone();
		spawn_promise(env, async move {
			let entry_refs: Vec<(&[u8], &[u8])> = entries
				.iter()
				.map(|entry| (entry.key.as_ref(), entry.value.as_ref()))
				.collect();
			inner
				.kv_batch_put(&entry_refs)
				.await
				.map_err(napi_anyhow_error)
		})
	}

	#[napi(ts_return_type = "Promise<void>")]
	pub fn batch_delete(&self, env: Env, keys: Vec<Buffer>) -> napi::Result<JsObject> {
		let inner = self.inner.clone();
		spawn_promise(env, async move {
			let key_refs: Vec<&[u8]> = keys.iter().map(Buffer::as_ref).collect();
			inner
				.kv_batch_delete(&key_refs)
				.await
				.map_err(napi_anyhow_error)
		})
	}
}

fn list_opts(options: Option<JsKvListOptions>) -> napi::Result<ListOpts> {
	let reverse = options
		.as_ref()
		.and_then(|options| options.reverse)
		.unwrap_or(false);
	let limit = match options.and_then(|options| options.limit) {
		Some(limit) if limit < 0 => {
			return Err(napi_anyhow_error(
				NapiInvalidArgument {
					argument: "limit".to_owned(),
					reason: "must be non-negative".to_owned(),
				}
				.build(),
			));
		}
		Some(limit) => Some(u32::try_from(limit).map_err(|_| {
			napi_anyhow_error(
				NapiInvalidArgument {
					argument: "limit".to_owned(),
					reason: "exceeds u32 range".to_owned(),
				}
				.build(),
			)
		})?),
		None => None,
	};

	Ok(ListOpts { reverse, limit })
}

fn js_kv_entries(entries: Vec<(Vec<u8>, Vec<u8>)>) -> Vec<JsKvEntry> {
	entries
		.into_iter()
		.map(|(key, value)| JsKvEntry {
			key: Buffer::from(key),
			value: Buffer::from(value),
		})
		.collect()
}
