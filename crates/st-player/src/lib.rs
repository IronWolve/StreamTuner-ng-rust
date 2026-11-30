//! st-player: the audio engine binding (a library loaded at run time, on its own adapter thread), the `Player`
//! trait with a fake for tests, and the ICY title cleaner. GUI-free. See plan 9.5.

mod engine;
pub mod fake;
pub mod icy;
mod binding;

pub use engine::{buffer_options, levels_from, EngineConfig, EnginePlayer, DEFAULT_BUFFER_SECS, MAX_BUFFER_SECS, REBUFFER_SECS};
pub use fake::FakePlayer;
pub use icy::clean_icy_title;

/// How far the engine's start-up has got. It loads on its own thread, so the window opens without waiting for it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EngineState {
    /// The library is loading and initialising; commands sent now are kept and applied in order once it is up.
    #[default]
    Starting,
    Ready,
    /// There is no engine (`Snapshot::engine_error` says why); every call is a safe no-op.
    Failed,
}

/// Everything the UI reads about playback: an owned, cached copy (never a direct engine call).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub state: EngineState,
    /// Why there is no engine (empty unless `state` is `Failed`).
    pub engine_error: String,
    /// The playback generation the values belong to.
    pub generation: u64,
    /// Not idle: loading, buffering or playing.
    pub playing: bool,
    /// The requested file has opened on the audio thread.
    pub accepted: bool,
    /// A rejected switch left the prior file running.
    pub retained_playback: bool,
    pub bitrate_kbps: u32,
    pub codec: String,
    pub buffer_percent: Option<u8>,
    /// The cleaned ICY (or stream) title.
    pub icy_title: String,
    /// The last playback error of the current generation, redacted.
    pub error: String,
    /// This generation has produced sound. It stays set after the stream drops, and a new play clears it.
    pub heard: bool,
    /// The engine is muted. The volume is unchanged, and a new start of the app begins unmuted.
    pub muted: bool,
    /// `(left, right, left peak, right peak)` dB while the meter is on.
    pub levels: Option<[f32; 4]>,
    pub volume: u8,
}

pub trait Player: Send + Sync {
    /// True only when the engine is `Ready`; while it is still `Starting` this is false too (see `Snapshot::state`).
    fn available(&self) -> bool;
    /// The engine init failure, or the last play failure.
    fn error(&self) -> String;
    /// Start playing; false when the URL is invalid or there is no engine. While the engine starts the station is
    /// queued and this returns true; a failed start shows up later as `EngineState::Failed`.
    fn play(&self, url: &str, local: bool, generation: u64) -> bool;
    fn stop(&self);
    fn set_volume(&self, v: i32);
    fn volume(&self) -> u8;
    /// Mute without changing the volume. The default does nothing, for a player that has no engine.
    fn set_muted(&self, _on: bool) {}
    fn set_normalize(&self, on: bool);
    fn set_meter(&self, on: bool);
    /// Seconds of a stream to collect before it starts playing (0 to 30; 0 starts at once).
    fn set_buffer_secs(&self, _secs: u32) {}
    fn snapshot(&self) -> Snapshot;
    /// Current meter levels without cloning the rest of the snapshot.
    fn levels(&self) -> Option<[f32; 4]> {
        self.snapshot().levels
    }
    fn shutdown(&self);
}
