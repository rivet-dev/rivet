//! Shared config validation helpers that always name the offending config key.

use anyhow::{Result, bail};

/// Rejects `0` for any required scalar field and names the exact `<prefix>.<field>` key.
pub(crate) fn ensure_positive<T>(prefix: &str, fields: &[(&str, T)]) -> Result<()>
where
	T: Copy + Default + PartialEq,
{
	let zero = T::default();
	for &(field, value) in fields {
		if value == zero {
			bail!("{prefix}.{field} must be greater than 0");
		}
	}
	Ok(())
}

/// Rejects `Some(0)` for any optional scalar field and names the exact `<prefix>.<field>` key.
pub(crate) fn ensure_positive_opt<T>(prefix: &str, fields: &[(&str, Option<T>)]) -> Result<()>
where
	T: Copy + Default + PartialEq,
{
	let zero = T::default();
	for &(field, value) in fields {
		if value == Some(zero) {
			bail!("{prefix}.{field} must be greater than 0");
		}
	}
	Ok(())
}

/// Rejects any `(min_key, min, max_key, max)` pair where `max < min`, naming both full keys.
pub(crate) fn ensure_min_le_max(prefix: &str, pairs: &[(&str, u64, &str, u64)]) -> Result<()> {
	for &(min_key, min, max_key, max) in pairs {
		if max < min {
			bail!("{prefix}.{max_key} must be at least {prefix}.{min_key}");
		}
	}
	Ok(())
}
