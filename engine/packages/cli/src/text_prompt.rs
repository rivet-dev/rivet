//! A one-line text prompt whose validation hint updates as the user types, in the style of the
//! picker in [`crate::picker`]. [`TextPrompt`] holds the state and reacts to events without a
//! terminal; [`run`] drives it with crossterm.

use std::io::Write;

use anyhow::Result;

/// Answers a value with the hint to show under it, or `None` when there is nothing to say.
pub type Validate = fn(&str) -> Option<&'static str>;

/// An input the prompt reacts to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
	Enter,
	Backspace,
	/// Deletes the character at the cursor.
	Delete,
	Left,
	Right,
	Home,
	End,
	Char(char),
	Paste(String),
	Cancel,
}

/// What the caller does after an input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
	Redraw,
	/// The trimmed value was accepted.
	Submit(String),
	Cancel,
}

/// One line of the view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
	Prompt { prompt: String, value: String },
	Hint(String),
	Help(String),
}

pub struct TextPrompt {
	value: String,
	/// Where the cursor is, in characters from the start of `value`.
	cursor: usize,
	validate: Validate,
	/// Set by an Enter on an empty value, which shows the hint until the next edit.
	forced: bool,
}

/// The hint for `value`: none while it is empty, unless an Enter on it `forced` one, else what
/// `validate` says about the trimmed value.
pub fn hint(value: &str, validate: Validate, forced: bool) -> Option<&'static str> {
	let value = value.trim();
	if value.is_empty() && !forced {
		return None;
	}
	validate(value)
}

impl TextPrompt {
	pub fn new(initial: &str, validate: Validate) -> Self {
		Self {
			value: initial.to_owned(),
			cursor: initial.chars().count(),
			validate,
			forced: false,
		}
	}

	/// The cursor's position, in characters from the start of the value.
	pub fn cursor(&self) -> usize {
		self.cursor
	}

	/// The byte offset of the character index `index` in the value.
	fn byte_at(&self, index: usize) -> usize {
		self.value
			.char_indices()
			.nth(index)
			.map_or(self.value.len(), |(at, _)| at)
	}

	fn insert(&mut self, text: &str) {
		let at = self.byte_at(self.cursor);
		self.value.insert_str(at, text);
		self.cursor += text.chars().count();
		self.forced = false;
	}

	pub fn handle(&mut self, input: Input) -> Step {
		match input {
			Input::Enter => {
				let value = self.value.trim();
				if !value.is_empty() && (self.validate)(value).is_none() {
					return Step::Submit(value.to_owned());
				}
				self.forced = true;
			}
			Input::Backspace => {
				if self.cursor > 0 {
					self.cursor -= 1;
					let at = self.byte_at(self.cursor);
					self.value.remove(at);
				}
				self.forced = false;
			}
			Input::Delete => {
				if self.cursor < self.value.chars().count() {
					let at = self.byte_at(self.cursor);
					self.value.remove(at);
				}
				self.forced = false;
			}
			Input::Left => self.cursor = self.cursor.saturating_sub(1),
			Input::Right => self.cursor = (self.cursor + 1).min(self.value.chars().count()),
			Input::Home => self.cursor = 0,
			Input::End => self.cursor = self.value.chars().count(),
			Input::Char(c) => self.insert(c.encode_utf8(&mut [0; 4])),
			Input::Paste(text) => {
				let text: String = text.chars().filter(|c| !c.is_control()).collect();
				self.insert(&text);
			}
			Input::Cancel => return Step::Cancel,
		}
		Step::Redraw
	}

	pub fn view(&self, prompt: &str, help: &str) -> Vec<Line> {
		let mut lines = vec![Line::Prompt {
			prompt: prompt.to_owned(),
			value: self.value.clone(),
		}];
		if let Some(hint) = hint(&self.value, self.validate, self.forced) {
			lines.push(Line::Hint(hint.to_owned()));
		}
		lines.push(Line::Help(help.to_owned()));
		lines
	}
}

/// `line` as terminal text cut to `width` columns, with the prompt line's visible length.
fn paint(line: &Line, width: usize) -> (String, usize) {
	let cut = |text: String| -> String { text.chars().take(width.max(1)).collect() };
	match line {
		Line::Prompt { prompt, value } => {
			let text = cut(format!("? {prompt}: {value}"));
			let columns = text.chars().count();
			(
				format!("\x1b[32m?\x1b[0m\x1b[1m{}\x1b[0m", &text[1..]),
				columns,
			)
		}
		Line::Hint(hint) => (format!("\x1b[31m{}\x1b[0m", cut(hint.clone())), 0),
		Line::Help(help) => (format!("\x1b[2m{}\x1b[0m", cut(help.clone())), 0),
	}
}

/// The terminal column of the cursor at character `cursor` of the value: after `? {prompt}: `,
/// but never past `shown`, the prompt line's visible length after the width cut.
pub fn cursor_column(prompt: &str, cursor: usize, shown: usize) -> usize {
	(format!("? {prompt}: ").chars().count() + cursor).min(shown)
}

/// Asks for a value on stderr until a valid one is entered, then clears the prompt's lines.
/// Returns `None` on Esc or Ctrl+C.
pub fn run(prompt: &str, help: &str, initial: &str, validate: Validate) -> Result<Option<String>> {
	use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};

	crossterm::terminal::enable_raw_mode()?;
	let _guard = crate::picker::TerminalGuard;
	let mut err = std::io::stderr();
	crossterm::execute!(err, crossterm::event::EnableBracketedPaste)?;

	let mut state = TextPrompt::new(initial, validate);
	let outcome = loop {
		// A terminal that reports no size gets 80 columns.
		let width = match crossterm::terminal::size() {
			Ok((columns, _)) if columns > 0 => columns as usize - 1,
			Ok(_) | Err(_) => 79,
		};
		let lines = state.view(prompt, help);
		let painted: Vec<(String, usize)> = lines.iter().map(|line| paint(line, width)).collect();
		// The cursor stays on the prompt line, so each draw starts from there.
		let mut out = "\r\x1b[J".to_owned();
		out.push_str(
			&painted
				.iter()
				.map(|(text, _)| text.as_str())
				.collect::<Vec<_>>()
				.join("\r\n"),
		);
		if painted.len() > 1 {
			out.push_str(&format!("\x1b[{}A", painted.len() - 1));
		}
		out.push('\r');
		let column = cursor_column(prompt, state.cursor(), painted[0].1);
		if column > 0 {
			out.push_str(&format!("\x1b[{column}C"));
		}
		err.write_all(out.as_bytes())?;
		err.flush()?;

		let input = match event::read()? {
			Event::Key(key) if key.kind == KeyEventKind::Press => {
				let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
				match key.code {
					KeyCode::Esc => Input::Cancel,
					KeyCode::Char('c') if ctrl => Input::Cancel,
					KeyCode::Enter => Input::Enter,
					KeyCode::Backspace => Input::Backspace,
					KeyCode::Delete => Input::Delete,
					KeyCode::Left => Input::Left,
					KeyCode::Right => Input::Right,
					KeyCode::Home => Input::Home,
					KeyCode::End => Input::End,
					KeyCode::Char('a') if ctrl => Input::Home,
					KeyCode::Char('e') if ctrl => Input::End,
					KeyCode::Char(c) if !ctrl => Input::Char(c),
					_ => continue,
				}
			}
			Event::Paste(text) => Input::Paste(text),
			Event::Key(_)
			| Event::FocusGained
			| Event::FocusLost
			| Event::Mouse(_)
			| Event::Resize(..) => continue,
		};
		match state.handle(input) {
			Step::Redraw => {}
			Step::Submit(value) => break Some(value),
			Step::Cancel => break None,
		}
	};
	err.write_all(b"\r\x1b[J")?;
	err.flush()?;
	Ok(outcome)
}
