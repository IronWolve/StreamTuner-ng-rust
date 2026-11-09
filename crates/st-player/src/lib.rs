//! st-player: the audio engine binding (libmpv, loaded at run time, on its own adapter thread), the `Player`
//! trait with a fake for tests, and the ICY title cleaner. GUI-free. See plan 9.5.

mod engine;
pub mod fake;
pub mod icy;
mod mpv;

pub use engine::{buffer_options, levels_from, EngineConfig, EnginePlayer, DEFAULT_BUFFER_SECS, MAX_BUFFER_SECS, REBUFFER_SECS};
pub use fake::FakePlayer;
pub use icy::clean_icy_title;

/// Everything the UI reads about playback: an owned, cached copy (never a direct engine call).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub available: bool,
    /// Why there is no engine (empty when there is one).
    pub engine_error: String,
    /// The playback generation the values belong to.
    pub generation: u64,
    /// Not idle: loading, buffering or playing.
    pub playing: bool,
    pub bitrate_kbps: u32,
    pub codec: String,
    pub buffer_percent: Option<u8>,
    /// The cleaned ICY (or stream) title.
    pub icy_title: String,
    /// The last playback error of the current generation, redacted.
    pub error: String,
    /// `(left, right, left peak, right peak)` dB while the meter is on.
    pub levels: Option<[f32; 4]>,
    pub volume: u8,
}

pub trait Player: Send + Sync {
    fn available(&self) -> bool;
    /// The engine init failure, or the last play failure.
    fn error(&self) -> String;
    /// Start playing; false when the URL is invalid or there is no engine.
    fn play(&self, url: &str, local: bool, generation: u64) -> bool;
    fn stop(&self);
    fn set_volume(&self, v: i32);
    fn volume(&self) -> u8;
    fn set_normalize(&self, on: bool);
    fn set_meter(&self, on: bool);
    /// Seconds of a stream to collect before it starts playing (0 to 30; 0 starts at once).
    fn set_buffer_secs(&self, _secs: u32) {}
    fn snapshot(&self) -> Snapshot;
    fn shutdown(&self);
}
