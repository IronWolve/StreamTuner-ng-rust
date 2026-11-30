//! A fake player for tests: records calls, serves a settable snapshot.

use crate::{EngineState, Player, Snapshot};
use st_core::security::valid_url;
use std::sync::Mutex;

#[derive(Default)]
pub struct FakePlayer {
    pub calls: Mutex<Vec<String>>,
    pub state: Mutex<Snapshot>,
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
        self.calls.lock().unwrap().push(format!("play {url} #{generation}"));
        let mut s = self.state.lock().unwrap();
        s.generation = generation;
        s.playing = true;
        s.accepted = true;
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
