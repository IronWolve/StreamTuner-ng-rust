//! The airlock's message catalogue (plan 8.3): wording copied verbatim from the original.

pub const NO_SUCH_PLUGIN: &str = "no such plugin: "; // + cid
pub const DISABLED: &str = "plugin is disabled";
pub const UNSUPPORTED_METHOD: &str = "unsupported plugin method";
pub const STILL_RUNNING: &str = "previous plugin requests are still running";
pub const CAPACITY_BUSY: &str = "plugin request capacity is busy";
/// A second background call of a provider that already has one. Not recorded: it leaves a slot for the user's click.
pub const BACKGROUND_ALREADY: &str = "a background refresh of this provider is already running";
pub const QUEUE_FULL: &str = "plugin worker queue is full";
pub const CANCELLED: &str = "request cancelled";
pub const INVALID_PAGE_METADATA: &str = "Plugin returned invalid page metadata";
pub const INVALID_PLAYBACK_URL: &str = "Plugin returned an invalid playback URL";
pub const NO_RESULTS: &str = "no results";

pub fn timed_out(secs: f64) -> String {
    format!("timed out after {secs:.0}s")
}

pub fn partial(n: usize) -> String {
    format!("partial results ({n} provider request error(s))")
}

pub fn rejected(n: usize, cid: &str, first: &str) -> String {
    format!("{n} row(s) rejected from {cid}: {first}")
}

pub fn auto_disabled(n: u32, last: &str) -> String {
    format!("auto-disabled after {n} errors (last: {last})")
}
