/// Number of changelog entries to fetch in a single catch-up page.
///
/// This keeps learner range reads bounded while still making steady progress through the
/// immutable per-key commit history.
pub const CHANGELOG_READ_COUNT: u64 = 1_000;
