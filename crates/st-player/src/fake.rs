//! A fake player for tests: records calls, serves a settable snapshot. A station opens at once unless the test holds
//! it (`hold`), and then opens or fails when the test says so (`open`, `fail`); `refuse` makes the next start fail in
//! the call itself.

use crate::{EngineState, Player, Snapshot};
use st_core::security::valid_url;
use std::sync::Mutex;

#[derive(Default)]
pub struct FakePlayer {
    pub calls: Mutex<Vec<String>>,
    pub state: Mutex<Snapshot>,
    /// While set, a started station stays unopened (connecting) until `open` or `fail`.
    held: Mutex<bool>,
    /// The next `play` returns false with this error.
    refusal: Mutex<Option<String>>,
}

impl FakePlayer {
    pub fn new() -> FakePlayer {
        let p = FakePlayer::default();
        p.state.lock().unwrap().state = EngineState::Ready;
        p.state.lock().unwrap().volume = 70;
        p
    }

    pub fn unavailable(reason: &str) -> FakePlayer {
        let p = FakePlayer::default();
        {
            let mut s = p.state.lock().unwrap();
            s.state = EngineState::Failed;
            s.engine_error = reason.into();
        }
        p
    }

    pub fn set(&self, f: impl FnOnce(&mut Snapshot)) {
        f(&mut self.state.lock().unwrap());
    }

    /// Stations started from now on stay connecting (or open at once again).
    pub fn hold(&self, on: bool) {
        *self.held.lock().unwrap() = on;
    }

    /// The station that is connecting has opened.
    pub fn open(&self) {
        self.set(|s| {
            s.accepted = true;
            s.playing = true;
        });
    }

    /// The station that is connecting did not open. With `retained` the engine refused the switch and the station
    /// before it plays on; without, the engine is idle.
    pub fn fail(&self, error: &str, retained: bool) {
        self.set(|s| {
            s.error = error.into();
            s.accepted = false;
            s.retained_playback = retained;
            s.playing = retained;
        });
    }

    /// The next `play` is refused in the call (false), with this as the player's error.
    pub fn refuse(&self, error: &str) {
        *self.refusal.lock().unwrap() = Some(error.into());
    }

    pub fn log(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl Player for FakePlayer {
    fn available(&self) -> bool {
        self.state.lock().unwrap().state == EngineState::Ready
    }
    fn error(&self) -> String {
        let s = self.state.lock().unwrap();
        if s.state == EngineState::Failed { s.engine_error.clone() } else { s.error.clone() }
    }
    fn play(&self, url: &str, local: bool, generation: u64) -> bool {
        if !valid_url(url, false, false, local) {
            self.state.lock().unwrap().error = "Unsupported or invalid network stream URL".into();
            return false;
        }
        // like the real engine: a station is queued while the engine starts, refused once it has failed
        if self.state.lock().unwrap().state == EngineState::Failed {
            return false;
        }
        if let Some(error) = self.refusal.lock().unwrap().take() {
            self.state.lock().unwrap().error = error;
            return false;
        }
        self.calls.lock().unwrap().push(format!("play {url} #{generation}"));
        let mut s = self.state.lock().unwrap();
        // nothing opens while the engine is still starting
        let held = *self.held.lock().unwrap() || s.state == EngineState::Starting;
        s.generation = generation;
        s.playing = true;
        s.accepted = !held;
        s.retained_playback = false;
        s.heard = false;
        s.error.clear();
        true
    }
    fn stop(&self) {
        self.calls.lock().unwrap().push("stop".into());
        self.state.lock().unwrap().playing = false;
    }
    fn set_volume(&self, v: i32) {
        self.calls.lock().unwrap().push(format!("volume {}", v.clamp(0, 100)));
        self.state.lock().unwrap().volume = v.clamp(0, 100) as u8;
    }
    fn set_muted(&self, on: bool) {
        self.calls.lock().unwrap().push(format!("mute {on}"));
        self.state.lock().unwrap().muted = on;
    }
    fn volume(&self) -> u8 {
        self.state.lock().unwrap().volume
    }
    fn set_normalize(&self, on: bool) {
        self.calls.lock().unwrap().push(format!("normalize {on}"));
    }
    fn set_meter(&self, on: bool) {
        self.calls.lock().unwrap().push(format!("meter {on}"));
    }
    fn set_buffer_secs(&self, secs: u32) {
        self.calls.lock().unwrap().push(format!("buffer {secs}"));
    }
    fn snapshot(&self) -> Snapshot {
        self.state.lock().unwrap().clone()
    }
    fn shutdown(&self) {
        self.calls.lock().unwrap().push("shutdown".into());
        self.state.lock().unwrap().state = EngineState::Failed;
    }
}
