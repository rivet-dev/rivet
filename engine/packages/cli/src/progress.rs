//! Step indicators on stderr for the quiet steps of `rivet byoc`: a spinner beside the step's
//! text while it runs, then a green ✔ line when it is done or a red ✖ line when it fails. Without
//! a terminal, or with NO_COLOR, each step prints plain lines instead.

use std::{
	future::Future,
	io::Write,
	time::{Duration, Instant},
};

use anyhow::Result;

const FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// How often the spinner moves.
const TICK: Duration = Duration::from_millis(80);

/// Steps shorter than this end without their elapsed time.
const SHOW_ELAPSED_AFTER: Duration = Duration::from_secs(2);

/// The spinner frame for tick `tick`.
pub fn frame(tick: usize) -> char {
	FRAMES[tick % FRAMES.len()]
}

/// `bytes` in MiB with one decimal, such as `12.3`.
pub fn mib(bytes: u64) -> String {
	format!("{:.1}", bytes as f64 / (1024.0 * 1024.0))
}

/// The progress of a download: `12.3 / 48.0 MiB`, or `12.3 MiB` when the size is unknown.
pub fn download_detail(downloaded: u64, total: Option<u64>) -> String {
	match total {
		Some(total) if total > 0 => format!("{} / {} MiB", mib(downloaded), mib(total)),
		Some(_) | None => format!("{} MiB", mib(downloaded)),
	}
}

/// `elapsed` as `45s` or `3m 07s`.
pub fn elapsed_text(elapsed: Duration) -> String {
	let seconds = elapsed.as_secs();
	if seconds < 60 {
		format!("{seconds}s")
	} else {
		format!("{}m {:02}s", seconds / 60, seconds % 60)
	}
}

/// `text` with the elapsed time in parentheses once the step took long enough to be worth it.
pub fn with_elapsed(text: &str, elapsed: Duration) -> String {
	if elapsed < SHOW_ELAPSED_AFTER {
		text.to_owned()
	} else {
		format!("{text} ({})", elapsed_text(elapsed))
	}
}

/// The line the running [`Spinner`] last drew, so [`println_above`] can print over it and draw it
/// again.
static ACTIVE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Prints `text` as its own line on stderr. While a spinner runs, the line goes above it and the
/// spinner is drawn again under it, so the two never share a line.
pub fn println_above(text: &str) {
	let active = ACTIVE
		.lock()
		.unwrap_or_else(|poisoned| poisoned.into_inner());
	let mut err = std::io::stderr();
	let out = match active.as_deref() {
		Some(line) => format!("\r\x1b[2K{text}\n{line}"),
		None => format!("{text}\n"),
	};
	let _ = err.write_all(out.as_bytes());
	let _ = err.flush();
}

/// Prints the ✔ line `done` (plain `done.` without colors), above the spinner if one runs.
pub fn println_done(done: &str) {
	if crate::util::stderr_color_enabled() {
		println_above(&format!("\x1b[32m✔\x1b[0m {done}"));
	} else {
		println_above(&format!("{done}."));
	}
}

/// Whether a spinner is running now.
pub fn spinner_active() -> bool {
	ACTIVE
		.lock()
		.unwrap_or_else(|poisoned| poisoned.into_inner())
		.is_some()
}

fn set_active(line: Option<String>) {
	*ACTIVE
		.lock()
		.unwrap_or_else(|poisoned| poisoned.into_inner()) = line;
}

/// One running step. Dropped without [`Spinner::finish`], as when the step returns an error, it
/// ends with the red ✖ line.
pub struct Spinner {
	text: String,
	detail: Option<String>,
	started: Instant,
	fancy: bool,
	tick: usize,
	drawn_at: Option<Instant>,
	finished: bool,
}

impl Spinner {
	/// Starts the step `text`, such as `Creating the state bucket`.
	pub fn start(text: impl Into<String>) -> Self {
		let mut spinner = Self {
			text: text.into(),
			detail: None,
			started: Instant::now(),
			fancy: crate::util::stderr_color_enabled(),
			tick: 0,
			drawn_at: None,
			finished: false,
		};
		if spinner.fancy {
			spinner.draw();
		} else {
			eprintln!("{}.", spinner.text);
		}
		spinner
	}

	/// Shows `detail` after the text, such as a download's progress. Redraws at most once a tick.
	pub fn set_detail(&mut self, detail: String) {
		self.detail = Some(detail);
		self.tick();
	}

	/// Moves the spinner if a tick passed since it was last drawn.
	pub fn tick(&mut self) {
		if !self.fancy {
			return;
		}
		if self.drawn_at.is_some_and(|at| at.elapsed() < TICK) {
			return;
		}
		self.tick += 1;
		self.draw();
	}

	pub fn elapsed(&self) -> Duration {
		self.started.elapsed()
	}

	fn draw(&mut self) {
		let mut line = format!("\r\x1b[2K\x1b[36m{}\x1b[0m {}", frame(self.tick), self.text);
		match &self.detail {
			Some(detail) => line.push_str(&format!(" \x1b[2m{detail}\x1b[0m")),
			None if self.elapsed() >= SHOW_ELAPSED_AFTER => {
				line.push_str(&format!(" \x1b[2m{}\x1b[0m", elapsed_text(self.elapsed())));
			}
			None => {}
		}
		let mut active = ACTIVE
			.lock()
			.unwrap_or_else(|poisoned| poisoned.into_inner());
		let mut err = std::io::stderr();
		let _ = err.write_all(line.as_bytes());
		let _ = err.flush();
		*active = Some(line);
		self.drawn_at = Some(Instant::now());
	}

	/// Ends the step with the green ✔ line `done`.
	pub fn finish(mut self, done: &str) {
		self.finished = true;
		set_active(None);
		if self.fancy {
			eprintln!("\r\x1b[2K\x1b[32m✔\x1b[0m {done}");
		} else {
			eprintln!("{done}.");
		}
	}
}

impl Drop for Spinner {
	fn drop(&mut self) {
		if self.finished {
			return;
		}
		set_active(None);
		if self.fancy {
			eprintln!("\r\x1b[2K\x1b[31m✖\x1b[0m {}", self.text);
		} else {
			eprintln!("{} failed.", self.text);
		}
	}
}

/// Runs `work` as the step `text` and ends it with `done` plus the elapsed time, or with ✖ when
/// it fails. Anything `work` prints to stderr must go through [`println_above`].
pub async fn step<T, F>(text: &str, done: &str, work: F) -> Result<T>
where
	F: Future<Output = Result<T>>,
{
	let mut spinner = Spinner::start(text);
	let mut ticks = tokio::time::interval(TICK);
	tokio::pin!(work);
	let result = loop {
		tokio::select! {
			result = &mut work => break result,
			_ = ticks.tick() => spinner.tick(),
		}
	};
	let value = result?;
	let elapsed = spinner.elapsed();
	spinner.finish(&with_elapsed(done, elapsed));
	Ok(value)
}

/// Lines of a tool's output shown under its step line while it runs.
pub const WINDOW_ROWS: usize = 16;

/// Lines of a tool's output kept to show when it fails.
pub const KEPT_ROWS: usize = 50;

/// The last lines a tool printed, for the rolling window under its step line.
#[derive(Default)]
pub struct Window {
	lines: std::collections::VecDeque<String>,
	/// The line still being written, without its newline yet.
	partial: String,
}

impl Window {
	/// Takes the next text the tool wrote. A carriage return starts its line over, as a terminal
	/// would show it.
	pub fn feed(&mut self, text: &str) {
		for c in text.chars() {
			match c {
				'\n' => {
					let line = std::mem::take(&mut self.partial);
					self.lines.push_back(line);
					if self.lines.len() > KEPT_ROWS {
						self.lines.pop_front();
					}
				}
				'\r' => self.partial.clear(),
				c => self.partial.push(c),
			}
		}
	}

	/// The last `count` lines, the unfinished one included.
	pub fn last(&self, count: usize) -> Vec<String> {
		let mut all: Vec<String> = self.lines.iter().cloned().collect();
		if !self.partial.is_empty() {
			all.push(self.partial.clone());
		}
		let skip = all.len().saturating_sub(count);
		all.split_off(skip)
	}
}

/// `line` without control characters, cut to `width` columns.
pub fn cut(line: &str, width: usize) -> String {
	line.chars()
		.filter(|c| !c.is_control())
		.take(width.max(1))
		.collect()
}

/// The text that replaces the `drawn` lines last shown, whose last line holds the cursor, with
/// `header` and the dimmed `rows` under it. The cursor ends on the last new line.
pub fn redraw_text(drawn: usize, header: &str, rows: &[String], width: usize) -> String {
	let mut out = String::new();
	if drawn > 1 {
		out.push_str(&format!("\x1b[{}A", drawn - 1));
	}
	out.push_str("\r\x1b[J");
	out.push_str(header);
	for row in rows {
		out.push_str(&format!("\r\n\x1b[2m{}\x1b[0m", cut(row, width)));
	}
	out
}

struct LiveState {
	window: Window,
	drawn: usize,
	tick: usize,
}

/// A step line with a spinner, its elapsed time and a rolling window of the tool output under it,
/// like `docker buildx` shows a build. Shared by the tasks reading the tool's output.
pub struct Live {
	label: String,
	started: Instant,
	state: tokio::sync::Mutex<LiveState>,
}

fn terminal_width() -> usize {
	// A terminal that reports no size gets 80 columns.
	match crossterm::terminal::size() {
		Ok((columns, _)) if columns > 0 => columns as usize - 1,
		Ok(_) | Err(_) => 79,
	}
}

impl Live {
	pub fn new(label: &str) -> Self {
		Self {
			label: label.to_owned(),
			started: Instant::now(),
			state: tokio::sync::Mutex::new(LiveState {
				window: Window::default(),
				drawn: 0,
				tick: 0,
			}),
		}
	}

	fn draw(&self, state: &mut LiveState) {
		let width = terminal_width();
		let header = cut(
			&format!(
				"{} {} {}",
				frame(state.tick),
				self.label,
				elapsed_text(self.started.elapsed())
			),
			width,
		);
		let header = format!(
			"\x1b[36m{}\x1b[0m{}",
			&header[..frame(0).len_utf8()],
			&header[frame(0).len_utf8()..]
		);
		let rows = state.window.last(WINDOW_ROWS);
		let out = redraw_text(state.drawn, &header, &rows, width);
		state.drawn = 1 + rows.len();
		let mut err = std::io::stderr();
		let _ = err.write_all(out.as_bytes());
		let _ = err.flush();
	}

	/// Moves the spinner and the elapsed time.
	pub async fn tick(&self) {
		let mut state = self.state.lock().await;
		state.tick += 1;
		self.draw(&mut state);
	}

	/// Takes the next text the tool wrote.
	pub async fn feed(&self, text: &str) {
		let mut state = self.state.lock().await;
		state.window.feed(text);
		self.draw(&mut state);
	}

	/// Prints `text` above the step line, where it stays.
	pub async fn print_above(&self, text: &str) {
		let mut state = self.state.lock().await;
		let out = redraw_text(state.drawn, "", &[], 1);
		eprint!("{out}{}", text.replace('\n', "\r\n"));
		state.drawn = 0;
		self.draw(&mut state);
	}

	/// Collapses the window into the step's ✔ line, or, when the tool failed, a ✖ line with the
	/// last lines it printed under it.
	pub async fn finish(&self, success: bool) {
		let mut state = self.state.lock().await;
		let elapsed = elapsed_text(self.started.elapsed());
		let mut out = redraw_text(state.drawn, "", &[], 1);
		if success {
			out.push_str(&format!("\x1b[32m✔\x1b[0m {} ({elapsed})\n", self.label));
		} else {
			out.push_str(&format!("\x1b[31m✖\x1b[0m {} ({elapsed})\n", self.label));
			for row in state.window.last(KEPT_ROWS) {
				out.push_str(&format!("\x1b[2m{row}\x1b[0m\n"));
			}
		}
		state.drawn = 0;
		let mut err = std::io::stderr();
		let _ = err.write_all(out.as_bytes());
		let _ = err.flush();
	}
}
