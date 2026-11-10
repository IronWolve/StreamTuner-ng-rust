//! The engine adapter thread (plan 9.5): one thread owns the libmpv handle, performs every potentially blocking
//! call, receives the events and publishes owned snapshots. The UI never calls the engine.

use crate::icy::clean_icy_title;
use crate::mpv::{Ev, Mpv, Value};
use crate::{EngineState, Player, Snapshot};
use st_core::compat::strip;
use st_core::security::{redact_text, valid_url};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const NORMALIZE: &str = "dynaudnorm=f=150:g=5:p=0.9:m=12";
const METER: &str = "@vumeter:astats=metadata=1:reset=1";

#[derive(Debug, Clone, Default)]
pub struct EngineConfig {
    /// `ao=` override (tests use `null`).
    pub audio_driver: Option<String>,
    /// An explicit library path (tests, bundled engines); otherwise the usual places.
    pub library: Option<PathBuf>,
    /// The CA bundle for TLS on Linux (the system file when found).
    pub ca_file: Option<PathBuf>,
    /// The `User-Agent` of the engine's own stream requests (the app passes its one agent).
    pub user_agent: Option<String>,
    /// Seconds of a stream to collect before it starts playing; 0 (the default) starts at once.
    pub buffer_secs: u32,
}

pub const DEFAULT_BUFFER_SECS: u32 = 0;
pub const MAX_BUFFER_SECS: u32 = 30;
/// After a dropout the engine always collects at least this much before it resumes, so a thin connection does not
/// stutter on and off.
pub const REBUFFER_SECS: u32 = 3;

/// How much of a station is collected before its sound starts: the chosen pre-roll, or with none the dropout wait (which
/// then only matters after a dropout). The engine has one option for the start and for a dropout, so the adapter sets
/// it back to `REBUFFER_SECS` once the sound has begun.
fn start_wait(preroll: u32) -> u32 {
    if preroll > 0 { preroll } else { REBUFFER_SECS }
}

/// The engine settings for a pre-roll of `preroll` seconds (0 = none). With a pre-roll a station waits until that much
/// of it is collected before the sound starts, which gives a cushion against skipping; without one it starts at once.
/// Either way the engine keeps 10 seconds more than it waits for ahead when the server sends faster than real time, and
/// the sound output holds half a second, which carries it over a moment when the computer is busy.
pub fn buffer_options(preroll: u32) -> Vec<(&'static str, String)> {
    let preroll = preroll.min(MAX_BUFFER_SECS);
    // the cache holds the pre-roll (or a dropout wait) and 10 seconds more
    let ahead = preroll.max(REBUFFER_SECS) + 10;
    vec![
        ("cache-pause-initial", if preroll > 0 { "yes" } else { "no" }.into()),
        ("cache-pause-wait", start_wait(preroll).to_string()),
        ("demuxer-readahead-secs", ahead.to_string()),
        ("cache-secs", ahead.to_string()),
        ("demuxer-max-bytes", "16MiB".into()),
        ("audio-buffer", "0.5".into()),
    ]
}

/// Where a station is between "play" and its first sound, so the pre-roll wait can give way to the dropout wait.
#[derive(Debug, Default)]
struct Start {
    /// A pre-roll is being collected: `cache-pause-wait` still holds it.
    waiting: bool,
    /// The station's file has been opened (this ends the old file's claim on the core).
    loaded: bool,
}

impl Start {
    fn begin(&mut self, preroll: u32) {
        *self = Start { waiting: preroll > 0, loaded: false };
    }

    fn file_loaded(&mut self) {
        self.loaded = true;
    }

    /// Whether the poll should look at the core now.
    fn watching(&self) -> bool {
        self.waiting && self.loaded
    }

    /// True once, when the sound has begun: the core is playing, not paused for the cache or still starting. `core_idle`
    /// is the engine's own answer to that (`None` when it gave none).
    fn sound_began(&mut self, core_idle: Option<bool>) -> bool {
        let began = self.watching() && core_idle == Some(false);
        if began {
            self.waiting = false;
        }
        began
    }
}

/// What an engine event does to the snapshot the UI reads. Only the playback generation that is playing counts.
fn apply_event(snap: &mut Snapshot, generation: u64, ev: &Ev) {
    if snap.generation != generation {
        return;
    }
    match ev {
        Ev::EndError { message, .. } => snap.error = redact_text(message, &[]),
        // a later playlist entry plays: an earlier entry's failure no longer says anything about this station
        Ev::FileLoaded => snap.error.clear(),
        _ => {}
    }
}

enum Cmd {
    Play { url: String, generation: u64 },
    Stop,
    Volume(i64),
    Mute(bool),
    Normalize(bool),
    Meter(bool),
    Buffer(u32),
    Shutdown(Sender<()>),
}

struct Shared {
    snap: Snapshot,
}

/// The real player: libmpv on its adapter thread.
pub struct EnginePlayer {
    tx: Mutex<Option<Sender<Cmd>>>,
    shared: Arc<Mutex<Shared>>,
}

fn parse_level(v: Option<&Value>) -> f32 {
    let f = match v {
        Some(Value::Str(s)) => s.trim().parse::<f64>().ok(),
        Some(Value::Double(d)) => Some(*d),
        Some(Value::Int(i)) => Some(*i as f64),
        _ => None,
    };
    match f {
        Some(x) if x.is_finite() => x as f32,
        _ => -100.0,
    }
}

/// `(l, r, l_peak, r_peak)` dB from `af-metadata/vumeter` (R8 §1.8), or `None` when the property is absent.
pub fn levels_from(md: &Value) -> Option<[f32; 4]> {
    if !matches!(md, Value::Map(_)) {
        return None;
    }
    let has = |k: &str| md.get(k).is_some();
    let g = |k: &str| parse_level(md.get(k));
    let (mut l, mut r, mut lp, mut rp) = (g("lavfi.astats.1.RMS_level"), g("lavfi.astats.2.RMS_level"), g("lavfi.astats.1.Peak_level"), g("lavfi.astats.2.Peak_level"));
    if !has("lavfi.astats.1.RMS_level") && !has("lavfi.astats.2.RMS_level") {
        l = g("lavfi.astats.Overall.RMS_level");
        r = l;
        lp = g("lavfi.astats.Overall.Peak_level");
        rp = lp;
    } else if !has("lavfi.astats.2.RMS_level") {
        r = l;
        rp = lp;
    }
    Some([l, r, lp, rp])
}

impl EnginePlayer {
    /// Returns at once, so the window never waits for the engine: the library loads and initialises on the adapter
    /// thread and the state is `Starting` until then. Never fails: a missing or broken engine ends in `Failed`, with
    /// `available() == false`, the reason in `error()` and every call a safe no-op.
    pub fn new(cfg: EngineConfig) -> EnginePlayer {
        let shared = Arc::new(Mutex::new(Shared { snap: Snapshot { volume: 70, state: EngineState::Starting, ..Snapshot::default() } }));
        let (tx, rx) = channel::<Cmd>();
        let sh = shared.clone();
        if let Err(e) = std::thread::Builder::new().name("audio-engine".into()).spawn(move || adapter(cfg, rx, sh)) {
            fail(&shared, e.to_string());
        }
        EnginePlayer { tx: Mutex::new(Some(tx)), shared }
    }

    /// Wait until the engine is up: true when it is `Ready`, false when it failed or `timeout` passed first. Only the
    /// headless self-check and tests wait; the window reads the state from the snapshot instead.
    pub fn wait_ready(&self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        loop {
            match self.shared.lock().unwrap().snap.state {
                EngineState::Ready => return true,
                EngineState::Failed => return false,
                EngineState::Starting => {}
            }
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn send(&self, c: Cmd) -> bool {
        self.tx.lock().unwrap().as_ref().is_some_and(|t| t.send(c).is_ok())
    }
}

impl Player for EnginePlayer {
    fn available(&self) -> bool {
        self.shared.lock().unwrap().snap.state == EngineState::Ready
    }

    fn error(&self) -> String {
        let g = self.shared.lock().unwrap();
        if g.snap.state == EngineState::Failed { g.snap.engine_error.clone() } else { g.snap.error.clone() }
    }

    fn play(&self, url: &str, local: bool, generation: u64) -> bool {
        if !valid_url(url, false, false, local) {
            self.shared.lock().unwrap().snap.error = "Unsupported or invalid network stream URL".into();
            return false;
        }
        {
            let mut g = self.shared.lock().unwrap();
            // while the engine starts the station is queued (true); once it has failed there is nothing to play it
            if g.snap.state == EngineState::Failed {
                return false;
            }
            g.snap.error.clear();
            g.snap.generation = generation;
            g.snap.heard = false;
            g.snap.icy_title.clear();
            g.snap.playing = true; // not idle while connecting
            g.snap.bitrate_kbps = 0;
            g.snap.codec.clear();
            g.snap.buffer_percent = None;
        }
        self.send(Cmd::Play { url: url.to_string(), generation })
    }

    fn stop(&self) {
        {
            let mut g = self.shared.lock().unwrap();
            g.snap.playing = false;
            g.snap.heard = false;
            g.snap.icy_title.clear();
        }
        self.send(Cmd::Stop);
    }

    fn set_volume(&self, v: i32) {
        let v = v.clamp(0, 100);
        self.shared.lock().unwrap().snap.volume = v as u8;
        self.send(Cmd::Volume(v as i64));
    }

    fn set_muted(&self, on: bool) {
        self.shared.lock().unwrap().snap.muted = on;
        self.send(Cmd::Mute(on));
    }

    fn volume(&self) -> u8 {
        self.shared.lock().unwrap().snap.volume
    }

    fn set_normalize(&self, on: bool) {
        self.send(Cmd::Normalize(on));
    }

    fn set_meter(&self, on: bool) {
        self.send(Cmd::Meter(on));
    }

    fn set_buffer_secs(&self, secs: u32) {
        self.send(Cmd::Buffer(secs));
    }

    fn snapshot(&self) -> Snapshot {
        self.shared.lock().unwrap().snap.clone()
    }

    fn shutdown(&self) {
        let tx = self.tx.lock().unwrap().take();
        if let Some(tx) = tx {
            let (ack_tx, ack_rx) = channel();
            if tx.send(Cmd::Shutdown(ack_tx)).is_ok() {
                // wait at most the shutdown deadline; a stuck engine thread is abandoned, never joined
                let _ = ack_rx.recv_timeout(Duration::from_secs(5));
            }
        }
        let mut g = self.shared.lock().unwrap();
        g.snap.state = EngineState::Failed;
        g.snap.playing = false;
    }
}

/// The engine did not come up: publish why, and drop any station that was queued while it started.
fn fail(shared: &Mutex<Shared>, why: String) {
    let mut g = shared.lock().unwrap();
    g.snap.state = EngineState::Failed;
    g.snap.engine_error = why;
    g.snap.playing = false;
}

/// Loads and initialises the engine first, then serves the commands in the order they were sent, so a volume or filter
/// choice made while it was starting still applies (after the adapter's own `volume 70`).
fn adapter(cfg: EngineConfig, rx: Receiver<Cmd>, shared: Arc<Mutex<Shared>>) {
    let mut mpv = match Mpv::load(cfg.library.clone()) {
        Ok(m) => m,
        Err(e) => {
            fail(&shared, e);
            return;
        }
    };
    let init = (|| -> Result<(), String> {
        for (k, v) in [
            ("audio-display", "no"),
            ("video", "no"),
            ("idle", "yes"),
            ("cache", "yes"),
            ("config", "no"),
            ("load-unsafe-playlists", "no"),
            ("tls-verify", "yes"),
            ("network-timeout", "15"),
        ] {
            mpv.set_option(k, v)?;
        }
        for (k, v) in buffer_options(cfg.buffer_secs) {
            let _ = mpv.set_option(k, &v);
        }
        // scripts and ytdl are disabled when the build knows the options (a minimal build does not)
        let _ = mpv.set_option("load-scripts", "no");
        let _ = mpv.set_option("ytdl", "no");
        if let Some(ua) = &cfg.user_agent {
            let _ = mpv.set_option("user-agent", ua);
        }
        if cfg!(target_os = "linux") {
            let ca = cfg.ca_file.clone().or_else(|| ["/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt", "/etc/ssl/cert.pem"].iter().map(PathBuf::from).find(|p| p.exists()));
            if let Some(ca) = ca {
                mpv.set_option("tls-ca-file", &ca.to_string_lossy())?;
            }
            if cfg.audio_driver.is_none() {
                mpv.set_option("ao", "pulse,pipewire,alsa")?;
            }
        }
        if let Some(ao) = &cfg.audio_driver {
            mpv.set_option("ao", ao)?;
        }
        mpv.initialize()?;
        mpv.set_property("volume", "70")?;
        Ok(())
    })();
    if let Err(e) = init {
        mpv.destroy();
        fail(&shared, e.lines().next().unwrap_or("engine init failed").to_string());
        return;
    }
    shared.lock().unwrap().snap.state = EngineState::Ready;

    let (mut normalize, mut meter) = (false, false);
    let mut generation: u64 = 0;
    let mut preroll = cfg.buffer_secs.min(MAX_BUFFER_SECS);
    let mut start = Start::default();
    let mut last_poll = Instant::now() - Duration::from_secs(1);
    let apply_filters = |mpv: &Mpv, normalize: bool, meter: bool| {
        let mut parts: Vec<&str> = Vec::new();
        if normalize {
            parts.push(NORMALIZE);
        }
        if meter {
            parts.push(METER); // the meter goes last so it measures the final output
        }
        let _ = mpv.set_property("af", &parts.join(",")); // a bad filter must never kill playback
    };
    loop {
        // commands first
        loop {
            match rx.try_recv() {
                Ok(Cmd::Play { url, generation: g }) => {
                    generation = g;
                    // the poll of the previous station may have latched heard after play() cleared it; this start has not been heard
                    {
                        let mut sh = shared.lock().unwrap();
                        if sh.snap.generation == g {
                            sh.snap.heard = false;
                        }
                    }
                    // this start waits for the pre-roll; once the sound begins the poll sets the dropout wait again
                    start.begin(preroll);
                    let _ = mpv.set_property("cache-pause-wait", &start_wait(preroll).to_string());
                    let muted = shared.lock().unwrap().snap.muted;
                    let _ = mpv.set_property("mute", if muted { "yes" } else { "no" });
                    if let Err(e) = mpv.command(&["loadfile", &url, "replace"]) {
                        let mut sh = shared.lock().unwrap();
                        if sh.snap.generation == g {
                            sh.snap.error = redact_text(&e, &[]);
                            sh.snap.playing = false;
                        }
                    }
                }
                Ok(Cmd::Stop) => {
                    let _ = mpv.command(&["stop"]);
                }
                Ok(Cmd::Volume(v)) => {
                    let _ = mpv.set_property("volume", &v.to_string());
                }
                Ok(Cmd::Mute(on)) => {
                    let _ = mpv.set_property("mute", if on { "yes" } else { "no" });
                }
                Ok(Cmd::Normalize(on)) => {
                    normalize = on;
                    apply_filters(&mpv, normalize, meter);
                }
                Ok(Cmd::Buffer(secs)) => {
                    preroll = secs.min(MAX_BUFFER_SECS);
                    for (k, v) in buffer_options(secs) {
                        // a station that is playing keeps its dropout wait; the new pre-roll is the wait of the next start
                        if k == "cache-pause-wait" && !start.waiting {
                            continue;
                        }
                        let _ = mpv.set_property(k, &v);
                    }
                }
                Ok(Cmd::Meter(on)) => {
                    meter = on;
                    apply_filters(&mpv, normalize, meter);
                    if !on {
                        shared.lock().unwrap().snap.levels = None;
                    }
                }
                Ok(Cmd::Shutdown(ack)) => {
                    mpv.destroy();
                    let _ = ack.send(());
                    return;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    mpv.destroy();
                    return;
                }
            }
        }
        // one event wait (short: the metering cadence is 33 ms)
        let ev = mpv.wait(if meter { 0.02 } else { 0.05 });
        match ev {
            Ev::Shutdown => {
                mpv.destroy();
                return;
            }
            Ev::FileLoaded => start.file_loaded(),
            _ => {}
        }
        if matches!(ev, Ev::EndError { .. } | Ev::FileLoaded) {
            apply_event(&mut shared.lock().unwrap().snap, generation, &ev);
        }
        if start.watching() {
            let core_idle = mpv.get_string("core-idle").map(|s| s == "yes");
            if start.sound_began(core_idle) {
                let _ = mpv.set_property("cache-pause-wait", &REBUFFER_SECS.to_string());
            }
        }
        // poll the properties the UI reads, at 5 Hz (30 Hz while metering)
        let due = if meter { Duration::from_millis(30) } else { Duration::from_millis(200) };
        if last_poll.elapsed() >= due {
            last_poll = Instant::now();
            let idle = mpv.get_string("idle-active").is_some_and(|s| s == "yes");
            let core_idle = mpv.get_string("core-idle").map(|s| s == "yes");
            let title = match mpv.get_node("metadata") {
                Some(md @ Value::Map(_)) => {
                    let pick = |k: &str| match md.get(k) {
                        Some(Value::Str(s)) if !s.is_empty() => Some(s.clone()),
                        _ => None,
                    };
                    clean_icy_title(&pick("icy-title").or_else(|| pick("title")).unwrap_or_default())
                }
                _ => String::new(),
            };
            let bitrate = mpv.get_string("audio-bitrate").and_then(|s| strip(&s).parse::<f64>().ok()).filter(|b| b.is_finite() && *b > 0.0).map_or(0, |b| (b / 1000.0).round() as u32);
            let codec = mpv.get_string("audio-codec-name").unwrap_or_default();
            let buffer = mpv.get_string("cache-buffering-state").and_then(|s| strip(&s).parse::<f64>().ok()).map(|b| b.clamp(0.0, 100.0) as u8);
            let levels = if meter { mpv.get_node("af-metadata/vumeter").as_ref().and_then(levels_from) } else { None };
            let mut sh = shared.lock().unwrap();
            // a reply is accepted only for the current playback generation
            if sh.snap.generation == generation {
                sh.snap.playing = !idle;
                // core-idle is false only while the core is actually advancing, which is the sound having started
                if !idle && core_idle == Some(false) {
                    sh.snap.heard = true;
                }
                sh.snap.icy_title = title;
                sh.snap.bitrate_kbps = bitrate;
                sh.snap.codec = codec;
                sh.snap.buffer_percent = buffer;
                if meter {
                    sh.snap.levels = levels;
                }
            }
        }
    }
}

#[allow(dead_code)]
fn _recv_timeout_used(_: RecvTimeoutError) {}

#[cfg(test)]
include!("engine.tests.rs");
