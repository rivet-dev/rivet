//! The terminal picker behind the `rivet byoc` organization and cluster prompts: a filterable
//! list that also takes a pasted Rivet dashboard link. [`Picker`] holds the state and reacts to
//! events without a terminal; [`run`] drives it with crossterm.

use std::{
	io::Write,
	time::{Duration, Instant},
};

use anyhow::Result;

use crate::target::{DashboardLink, INVALID_URL, LinkText, parse_dashboard_link};

/// Rows shown at once; longer lists scroll.
pub const PAGE_SIZE: usize = 10;

/// How long an error stays under the list.
pub const ERROR_TIMEOUT: Duration = Duration::from_secs(2);

pub const HELP: &str = "↑↓ move · enter select · type to filter";

/// The tip under the rows, above [`HELP`].
pub const TIP: &str = "Tip: paste a dashboard link to quick select";

pub const CHECKING: &str = "Checking link…";

/// An input the picker reacts to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
	Up,
	Down,
	Enter,
	Backspace,
	Char(char),
	Paste(String),
	Cancel,
}

/// What the caller does after an input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
	/// Draw the view again.
	Redraw,
	/// The option at this index of the full list was picked.
	Pick(usize),
	/// Check this link, then pass the answer to [`Picker::checked`].
	Check(DashboardLink),
	/// The link was checked; the string is the summary to print.
	Link(DashboardLink, String),
	Cancel,
}

/// One line of the view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
	Prompt { prompt: String, filter: String },
	Row { label: String, highlighted: bool },
	NoMatches,
	Error(String),
	Checking,
	Tip,
	Help,
}

pub struct Picker {
	options: Vec<String>,
	filter: String,
	/// Position in [`Picker::matches`].
	highlight: usize,
	/// First visible position in [`Picker::matches`].
	scroll: usize,
	error: Option<(String, Instant)>,
}

/// Indexes of the options containing `filter`, ignoring case and surrounding space.
pub fn filter_options(options: &[String], filter: &str) -> Vec<usize> {
	let needle = filter.trim().to_lowercase();
	options
		.iter()
		.enumerate()
		.filter(|(_, option)| option.to_lowercase().contains(&needle))
		.map(|(index, _)| index)
		.collect()
}

/// The first visible row that keeps `highlight` on a page of `page` rows, moving `scroll` as
/// little as possible.
pub fn scroll_for(highlight: usize, scroll: usize, len: usize, page: usize) -> usize {
	if len <= page {
		return 0;
	}
	let scroll = scroll.min(len - page);
	if highlight < scroll {
		highlight
	} else if highlight >= scroll + page {
		highlight + 1 - page
	} else {
		scroll
	}
}

impl Picker {
	pub fn new(options: Vec<String>) -> Self {
		Self {
			options,
			filter: String::new(),
			highlight: 0,
			scroll: 0,
			error: None,
		}
	}

	/// A picker that starts with the option at `index` highlighted, or the first when `index` is
	/// out of range.
	pub fn starting_at(options: Vec<String>, index: usize) -> Self {
		let mut picker = Self::new(options);
		if index < picker.options.len() {
			picker.highlight = index;
			picker.scroll = scroll_for(index, 0, picker.options.len(), PAGE_SIZE);
		}
		picker
	}

	fn matches(&self) -> Vec<usize> {
		filter_options(&self.options, &self.filter)
	}

	fn set_filter(&mut self, filter: String) {
		self.filter = filter;
		self.highlight = 0;
		self.scroll = 0;
	}

	fn show_error(&mut self, message: String, now: Instant) {
		self.error = Some((message, now + ERROR_TIMEOUT));
	}

	/// When the shown error clears itself, if one is shown.
	pub fn deadline(&self) -> Option<Instant> {
		self.error.as_ref().map(|(_, deadline)| *deadline)
	}

	/// Clears an error whose time is up. Returns whether the view changed.
	pub fn tick(&mut self, now: Instant) -> bool {
		match &self.error {
			Some((_, deadline)) if *deadline <= now => {
				self.error = None;
				true
			}
			Some(_) | None => false,
		}
	}

	pub fn handle(&mut self, input: Input, now: Instant) -> Step {
		let matches = self.matches();
		match input {
			Input::Up => {
				self.highlight = self.highlight.saturating_sub(1);
			}
			Input::Down => {
				if self.highlight + 1 < matches.len() {
					self.highlight += 1;
				}
			}
			Input::Enter => {
				if let Some(index) = matches.get(self.highlight) {
					return Step::Pick(*index);
				}
				match parse_dashboard_link(&self.filter) {
					LinkText::Link(link) => return Step::Check(link),
					LinkText::Invalid => self.show_error(INVALID_URL.to_owned(), now),
					LinkText::NotUrl => {}
				}
			}
			Input::Backspace => {
				let mut filter = self.filter.clone();
				filter.pop();
				self.set_filter(filter);
			}
			Input::Char(c) => {
				let mut filter = self.filter.clone();
				filter.push(c);
				self.set_filter(filter);
			}
			Input::Paste(text) => match parse_dashboard_link(&text) {
				LinkText::Link(link) => return Step::Check(link),
				LinkText::Invalid => self.show_error(INVALID_URL.to_owned(), now),
				LinkText::NotUrl => {
					let pasted: String = text.chars().filter(|c| !c.is_control()).collect();
					let filter = format!("{}{pasted}", self.filter);
					self.set_filter(filter);
				}
			},
			Input::Cancel => return Step::Cancel,
		}
		self.scroll = scroll_for(self.highlight, self.scroll, matches.len(), PAGE_SIZE);
		Step::Redraw
	}

	/// Takes the answer of a [`Step::Check`]: the summary to print, or the error to show.
	pub fn checked(
		&mut self,
		link: DashboardLink,
		result: Result<String, String>,
		now: Instant,
	) -> Step {
		match result {
			Ok(summary) => Step::Link(link, summary),
			Err(message) => {
				self.show_error(message, now);
				Step::Redraw
			}
		}
	}

	pub fn view(&self, prompt: &str, checking: bool) -> Vec<Line> {
		let matches = self.matches();
		let mut lines = vec![Line::Prompt {
			prompt: prompt.to_owned(),
			filter: self.filter.clone(),
		}];
		if matches.is_empty() {
			lines.push(Line::NoMatches);
		}
		for (position, index) in matches.iter().enumerate().skip(self.scroll).take(PAGE_SIZE) {
			lines.push(Line::Row {
				label: self.options[*index].clone(),
				highlighted: position == self.highlight,
			});
		}
		if checking {
			lines.push(Line::Checking);
		} else if let Some((message, _)) = &self.error {
			lines.push(Line::Error(message.clone()));
		}
		lines.push(Line::Tip);
		lines.push(Line::Help);
		lines
	}
}

/// `line` as terminal text, cut to `width` columns.
fn paint(line: &Line, width: usize) -> String {
	let cut = |text: String| -> String { text.chars().take(width.max(1)).collect() };
	match line {
		Line::Prompt { prompt, filter } => {
			let text = cut(format!("? {prompt}: {filter}"));
			format!("\x1b[32m?\x1b[0m\x1b[1m{}\x1b[0m", &text[1..])
		}
		Line::Row {
			label,
			highlighted: true,
		} => {
			format!("\x1b[36m{}\x1b[0m", cut(format!("❯ {label}")))
		}
		Line::Row {
			label,
			highlighted: false,
		} => cut(format!("  {label}")),
		Line::NoMatches => format!("\x1b[2m{}\x1b[0m", cut("  No matches".to_owned())),
		Line::Error(message) => format!("\x1b[31m{}\x1b[0m", cut(message.clone())),
		Line::Checking => format!("\x1b[2m{}\x1b[0m", cut(CHECKING.to_owned())),
		Line::Tip => format!("\x1b[3;33m{}\x1b[0m", cut(TIP.to_owned())),
		Line::Help => format!("\x1b[2m{}\x1b[0m", cut(HELP.to_owned())),
	}
}

/// Puts the terminal back on every exit path.
pub(crate) struct TerminalGuard;

impl Drop for TerminalGuard {
	fn drop(&mut self) {
		let mut err = std::io::stderr();
		let _ = crossterm::execute!(
			err,
			crossterm::event::DisableBracketedPaste,
			crossterm::cursor::Show
		);
		let _ = crossterm::terminal::disable_raw_mode();
	}
}

/// What [`run`] ends with.
pub enum Outcome {
	Pick(usize),
	Link(DashboardLink, String),
	Cancel,
}

/// Shows the picker on stderr until something is picked. `check` answers a pasted link with the
/// summary to print or the error to show. `start` is the row highlighted first. The picker's
/// lines are cleared before returning.
pub fn run<F>(prompt: &str, options: &[String], start: usize, check: F) -> Result<Outcome>
where
	F: Fn(&DashboardLink) -> Result<String, String>,
{
	use crossterm::event::{self, Event, KeyEventKind, KeyModifiers};

	crossterm::terminal::enable_raw_mode()?;
	let _guard = TerminalGuard;
	let mut err = std::io::stderr();
	crossterm::execute!(
		err,
		crossterm::event::EnableBracketedPaste,
		crossterm::cursor::Hide
	)?;

	let mut picker = Picker::starting_at(options.to_vec(), start);
	let mut drawn = 0usize;
	let mut draw = |lines: &[Line], drawn: &mut usize| -> Result<()> {
		// A terminal that reports no size gets 80 columns.
		let width = match crossterm::terminal::size() {
			Ok((columns, _)) if columns > 0 => columns as usize - 1,
			Ok(_) | Err(_) => 79,
		};
		let mut out = clear_text(*drawn);
		let painted: Vec<String> = lines.iter().map(|line| paint(line, width)).collect();
		out.push_str(&painted.join("\r\n"));
		err.write_all(out.as_bytes())?;
		err.flush()?;
		*drawn = lines.len();
		Ok(())
	};

	let outcome = loop {
		draw(&picker.view(prompt, false), &mut drawn)?;
		let now = Instant::now();
		let wait = picker
			.deadline()
			.map(|deadline| deadline.saturating_duration_since(now))
			.unwrap_or(Duration::from_secs(3600));
		if !event::poll(wait)? {
			picker.tick(Instant::now());
			continue;
		}
		let input = match event::read()? {
			Event::Key(key) if key.kind == KeyEventKind::Press => {
				let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
				match key_input(key.code, ctrl) {
					Some(input) => input,
					None => continue,
				}
			}
			Event::Paste(text) => Input::Paste(text),
			Event::Key(_)
			| Event::FocusGained
			| Event::FocusLost
			| Event::Mouse(_)
			| Event::Resize(..) => continue,
		};
		match picker.handle(input, Instant::now()) {
			Step::Redraw => {}
			Step::Pick(index) => break Outcome::Pick(index),
			Step::Cancel => break Outcome::Cancel,
			Step::Link(link, summary) => break Outcome::Link(link, summary),
			Step::Check(link) => {
				draw(&picker.view(prompt, true), &mut drawn)?;
				let result = check(&link);
				if let Step::Link(link, summary) = picker.checked(link, result, Instant::now()) {
					break Outcome::Link(link, summary);
				}
			}
		}
	};
	err.write_all(clear_text(drawn).as_bytes())?;
	err.flush()?;
	Ok(outcome)
}

/// The picker input for a key press, if the key means one.
fn key_input(code: crossterm::event::KeyCode, ctrl: bool) -> Option<Input> {
	use crossterm::event::KeyCode;
	if code == KeyCode::Esc || (ctrl && code == KeyCode::Char('c')) {
		return Some(Input::Cancel);
	}
	if code == KeyCode::Up {
		return Some(Input::Up);
	}
	if code == KeyCode::Down {
		return Some(Input::Down);
	}
	if code == KeyCode::Enter {
		return Some(Input::Enter);
	}
	if code == KeyCode::Backspace {
		return Some(Input::Backspace);
	}
	if let KeyCode::Char(c) = code {
		if !ctrl {
			return Some(Input::Char(c));
		}
	}
	None
}

/// Moves the cursor to the start of the first of `drawn` lines and clears to the end of the
/// screen.
fn clear_text(drawn: usize) -> String {
	let mut out = String::new();
	if drawn > 1 {
		out.push_str(&format!("\x1b[{}A", drawn - 1));
	}
	out.push_str("\r\x1b[J");
	out
}
