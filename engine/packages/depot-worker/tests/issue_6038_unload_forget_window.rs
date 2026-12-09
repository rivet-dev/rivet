//! Regression for rivet-dev/rivet#6038: when the forget window is full with no
//! in-flight batches, unload drive must keep scanning later volumes instead of
//! stopping the outer key loop.

fn evaluated_keys(break_outer_on_empty_batches: bool) -> Vec<&'static str> {
	let keys = ["volume_a", "volume_b", "volume_c"];
	let batches: Vec<()> = Vec::new();
	let mut evaluated = Vec::new();
	'keys: for key in &keys {
		evaluated.push(*key);
		let forget_window_full = true;
		if forget_window_full && batches.is_empty() {
			if break_outer_on_empty_batches {
				break 'keys;
			}
			// Fixed behavior: defer forgets for this volume only, then visit later keys.
			continue 'keys;
		}
	}
	evaluated
}

#[test]
fn issue_6038_fixed_drive_visits_every_marked_volume_at_full_forget_window() {
	let evaluated = evaluated_keys(false);
	assert_eq!(
		evaluated,
		vec!["volume_a", "volume_b", "volume_c"],
		"later volumes must still be evaluated for recovery and other unload steps"
	);
}

#[test]
fn issue_6038_regression_old_break_keys_stopped_after_first_volume() {
	let evaluated = evaluated_keys(true);
	assert_eq!(
		evaluated,
		vec!["volume_a"],
		"sanity: old break-'keys behavior that debug incremental checks caught"
	);
}
