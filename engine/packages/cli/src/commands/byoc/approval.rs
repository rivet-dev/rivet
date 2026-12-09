//! What `rivet byoc ee commands` and `approve` show about the enterprise operator's `RivetCommand`
//! resources: one per command Rivet sent, waiting for the customer's approval. Everything here
//! reads the resource as `kubectl get -o json` prints it; the operator blanks presigned links in
//! `spec.payload`, so nothing shown is a credential.

use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use serde_json::Value;

/// The phase the operator gives a command waiting for approval.
pub const REQUIRES_APPROVAL: &str = "RequiresApproval";

/// The command's idx from `3` or `command-3`.
pub fn parse_idx(argument: &str) -> Result<u64> {
	let digits = argument.strip_prefix("command-").unwrap_or(argument);
	digits.parse().map_err(|_| {
		anyhow::anyhow!(
			"{argument} is not a command; pass its number as rivet byoc ee commands lists it, such as 3"
		)
	})
}

/// One `RivetCommand`.
#[derive(Debug, Clone, PartialEq)]
pub struct Command {
	pub name: String,
	/// The resource's version when read, so approving fails if the command changed since.
	pub resource_version: String,
	pub kind: String,
	pub summary: String,
	pub phase: String,
	pub approved: bool,
	pub created_at: Option<DateTime<Utc>>,
	pub expires_at: Option<DateTime<Utc>>,
	pub payload: Value,
}

impl Command {
	pub fn parse(resource: &Value) -> Self {
		let text = |pointer: &str| {
			resource
				.pointer(pointer)
				.and_then(Value::as_str)
				.unwrap_or_default()
				.to_owned()
		};
		let time = |pointer: &str| {
			resource
				.pointer(pointer)
				.and_then(Value::as_str)
				.and_then(|value| DateTime::parse_from_rfc3339(value).ok())
				.map(|value| value.with_timezone(&Utc))
		};
		Self {
			name: text("/metadata/name"),
			resource_version: text("/metadata/resourceVersion"),
			kind: text("/spec/type"),
			summary: text("/spec/summary"),
			phase: text("/status/phase"),
			approved: resource
				.pointer("/spec/approved")
				.and_then(Value::as_bool)
				.unwrap_or(false),
			created_at: time("/metadata/creationTimestamp"),
			expires_at: time("/status/expiresAt"),
			payload: resource
				.pointer("/spec/payload")
				.cloned()
				.unwrap_or(Value::Null),
		}
	}

	/// The idx Rivet gave the command, from its name `command-<idx>`.
	pub fn idx(&self) -> &str {
		self.name.strip_prefix("command-").unwrap_or(&self.name)
	}
}

/// Why `command` cannot be approved at `now`, or `None` when it waits for approval. A command the
/// operator has not given a phase yet is treated as waiting; one past its expiry is refused even
/// before the operator marks it expired.
pub fn refusal(command: &Command, now: DateTime<Utc>) -> Option<String> {
	let idx = command.idx();
	let past_expiry = command.expires_at.is_some_and(|expires| expires <= now);
	match command.phase.as_str() {
		REQUIRES_APPROVAL | "" if past_expiry && !command.approved => Some(format!(
			"command {idx} expired before it was approved and will never run. Tell Rivet, and they will send the command again"
		)),
		REQUIRES_APPROVAL | "" if command.approved => Some(format!(
			"command {idx} is already approved; the operator runs it shortly"
		)),
		REQUIRES_APPROVAL | "" => None,
		"Expired" => Some(format!(
			"command {idx} expired before it was approved and will never run. Tell Rivet, and they will send the command again"
		)),
		"Running" => Some(format!("command {idx} was already approved and is running")),
		"Completed" => Some(format!("command {idx} already ran and completed")),
		"Failed" => Some(format!(
			"command {idx} already ran and failed; nothing is left to approve"
		)),
		"Cancelled" => Some(format!(
			"command {idx} was cancelled by Rivet; nothing is left to approve"
		)),
		other => Some(format!(
			"command {idx} is {other}, not waiting for approval"
		)),
	}
}

/// `duration` as hours and minutes, such as `2h 13m`, or `under a minute`.
pub fn human_duration(duration: chrono::Duration) -> String {
	let minutes = duration.num_minutes();
	match (minutes / 60, minutes % 60) {
		(0, 0) => "under a minute".to_owned(),
		(0, minutes) => format!("{minutes}m"),
		(hours, 0) => format!("{hours}h"),
		(hours, minutes) => format!("{hours}h {minutes}m"),
	}
}

/// When a waiting command expires, relative to `now`: `expires in 2h 13m`, or `expired` once past.
pub fn time_left(command: &Command, now: DateTime<Utc>) -> String {
	match command.expires_at {
		Some(expires) if expires > now => format!("expires in {}", human_duration(expires - now)),
		Some(_) => "expired".to_owned(),
		None => "no expiry yet".to_owned(),
	}
}

fn payload_text(payload: &Value, pointer: &str) -> Option<String> {
	payload
		.pointer(pointer)
		.and_then(Value::as_str)
		.filter(|value| !value.is_empty())
		.map(str::to_owned)
}

/// `text` as it is safe to print: every control character other than a tab is shown escaped
/// (`\r`, `\u{1b}`), so a carriage return or terminal escape sequence from Rivet cannot hide or
/// rewrite what an approver reads.
pub fn shown(text: &str) -> String {
	let mut out = String::with_capacity(text.len());
	for c in text.chars() {
		if c.is_control() && c != '\t' {
			out.extend(c.escape_default());
		} else {
			out.push(c);
		}
	}
	out
}

/// Whether `script` has control characters besides line breaks and tabs, which a terminal
/// would act on instead of showing.
fn has_hidden_characters(script: &str) -> bool {
	script
		.chars()
		.any(|c| c.is_control() && c != '\n' && c != '\t')
}

/// What `approve` prints before asking: the command, what it changes, and when it expires.
pub fn describe(command: &Command, now: DateTime<Utc>) -> Vec<String> {
	let mut lines = vec![format!(
		"Command {}: {}",
		shown(command.idx()),
		shown(&command.kind)
	)];
	match command.kind.as_str() {
		"engine_upgrade" | "update_operator" => {
			let what = if command.kind == "engine_upgrade" {
				"Installs control plane"
			} else {
				"Replaces the operator with"
			};
			let version = payload_text(&command.payload, "/version")
				.unwrap_or_else(|| "(unknown release)".into());
			lines.push(format!("{what} release {}", shown(&version)));
			let image = payload_text(&command.payload, "/image/reference")
				.or_else(|| payload_text(&command.payload, "/image/digest"));
			if let Some(image) = image {
				lines.push(format!("Image: {}", shown(&image)));
			}
		}
		"execute" => {
			lines.push("Runs this script in the operator, as Rivet sent it:".to_owned());
			match payload_text(&command.payload, "/script") {
				Some(script) => {
					if has_hidden_characters(&script) {
						lines.push(
							"  Warning: this script has control characters a terminal would hide; they are shown escaped."
								.to_owned(),
						);
					}
					// All of it: a script is approved only after reading every line.
					let script = script.strip_suffix('\n').unwrap_or(&script);
					for line in script.split('\n') {
						lines.push(format!("  | {}", shown(line)));
					}
				}
				None => lines.push(format!("  {}", shown(&command.summary))),
			}
		}
		_ => lines.push(shown(&command.summary)),
	}
	if let Some(created) = command.created_at {
		lines.push(format!(
			"Sent {} ago, {}",
			human_duration(now - created),
			time_left(command, now)
		));
	} else {
		lines.push(time_left(command, now));
	}
	lines
}

/// How many commands `rivet byoc ee commands` lists.
pub const LISTED_COMMANDS: usize = 10;

/// The `commands` listing: one aligned row per command for the newest `LISTED_COMMANDS`, newest
/// first, with the time left for commands waiting for approval and a last line saying how many
/// older ones were left out.
pub fn listing(commands: &[Command], now: DateTime<Utc>) -> Vec<String> {
	let mut rows = vec![[
		"COMMAND".to_owned(),
		"TYPE".to_owned(),
		"STATUS".to_owned(),
		"SUMMARY".to_owned(),
	]];
	// Rivet numbers commands in the order it sends them, so the number orders them even when two
	// share a creation second.
	let mut sorted: Vec<&Command> = commands.iter().collect();
	sorted.sort_by_key(|command| {
		std::cmp::Reverse((command.idx().parse::<u64>().ok(), command.created_at))
	});
	let hidden = sorted.len().saturating_sub(LISTED_COMMANDS);
	sorted.truncate(LISTED_COMMANDS);
	for command in sorted {
		let status = match command.phase.as_str() {
			REQUIRES_APPROVAL if !command.approved => {
				format!("waiting for approval, {}", time_left(command, now))
			}
			REQUIRES_APPROVAL => "approved".to_owned(),
			"" => "new".to_owned(),
			other => other.to_lowercase(),
		};
		rows.push([
			shown(command.idx()),
			shown(&command.kind),
			shown(&status),
			shown(&command.summary),
		]);
	}
	let widths: Vec<usize> = (0..3)
		.map(|column| {
			rows.iter()
				.map(|row| row[column].chars().count())
				.max()
				.unwrap_or(0)
		})
		.collect();
	let mut lines: Vec<String> = rows
		.iter()
		.map(|row| {
			format!(
				"{:w0$}  {:w1$}  {:w2$}  {}",
				row[0],
				row[1],
				row[2],
				row[3],
				w0 = widths[0],
				w1 = widths[1],
				w2 = widths[2]
			)
			.trim_end()
			.to_owned()
		})
		.collect();
	if hidden > 0 {
		let noun = if hidden == 1 { "command" } else { "commands" };
		lines.push(format!("({hidden} older {noun} not shown)"));
	}
	lines
}

/// The merge patch that approves a command, applied only while it is still at `resource_version`:
/// the cluster refuses it with a conflict if the command changed after it was shown.
pub fn approve_patch(resource_version: &str) -> String {
	serde_json::json!({
		"metadata": { "resourceVersion": resource_version },
		"spec": { "approved": true },
	})
	.to_string()
}

/// Fails unless `resource` is a `RivetCommand`, as `kubectl get` with `--ignore-not-found` prints
/// nothing for a missing one.
pub fn require_found(output: &str, idx: u64) -> Result<Value> {
	if output.trim().is_empty() {
		bail!("there is no command {idx}; list them with rivet byoc ee commands");
	}
	Ok(serde_json::from_str(output)?)
}
