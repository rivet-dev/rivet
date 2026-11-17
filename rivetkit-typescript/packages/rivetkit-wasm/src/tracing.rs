//! Send real core tracing events to the JavaScript console. WASM has no stdout.
use std::io::{self, Write};
use std::sync::OnceLock;

use tracing_subscriber::prelude::*;
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
extern "C" {
	#[wasm_bindgen(js_namespace = console, js_name = log)]
	fn console_log(message: &str);
}

#[derive(Default)]
struct ConsoleWriter;

impl Write for ConsoleWriter {
	fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
		// tracing-subscriber supplies one already formatted event. Forward its
		// borrowed text directly, without retaining another growable buffer.
		let text = std::str::from_utf8(bytes)
			.map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
		console_log(text.trim_end_matches('\n'));
		Ok(bytes.len())
	}

	fn flush(&mut self) -> io::Result<()> {
		Ok(())
	}
}

/// Configure this WASM instance once, just like the native adapter's subscriber.
/// The JavaScript adapter supplies the environment's filter because std::env is
/// unavailable on wasm32-unknown-unknown.
#[wasm_bindgen(js_name = initTracing)]
pub fn init_tracing(filter: &str) -> Result<(), JsValue> {
	static INITIALIZED: OnceLock<Result<(), String>> = OnceLock::new();
	INITIALIZED
		.get_or_init(|| {
			let layer = tracing_logfmt::builder()
				.with_timestamp(false)
				.with_span_name(false)
				.with_span_path(false)
				.with_target(false)
				.with_ansi_color(false)
				.layer()
				.with_writer(ConsoleWriter::default)
				.with_filter(tracing_subscriber::EnvFilter::new(format!(
					"{filter},rivetkit::telemetry=off"
				)));
			tracing_subscriber::registry()
				.with(layer)
				.try_init()
				.map_err(|error| error.to_string())
		})
		.as_ref()
		.map(|_| ())
		.map_err(|error| JsValue::from_str(error))
}
