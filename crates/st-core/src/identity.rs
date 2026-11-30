//! The product identity: the one file that holds the display name, the data-folder id,
//! the user agent pieces, the backup tag and the public application id.

/// Human-facing display name (window title, About, selftest line).
pub const APP_NAME: &str = "StreamTuner-ng";
/// The port's own version (workspace version).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Identifier used in the Linux user data folder name and in backup files (`"app"` key).
pub const APP_ID: &str = "streamtuner-ng";
/// Repository shown in the About dialog.
pub const REPOSITORY_URL: &str = "https://github.com/IronWolve/StreamTuner-ng";
/// Public application id of the presence service (not a credential).
pub const PRESENCE_APP_ID: &str = "1511972697310105722";

/// The one-line `--version` output.
pub fn version_line() -> String {
    format!("{APP_NAME} {VERSION}")
}
