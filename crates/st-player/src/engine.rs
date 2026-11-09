//! The engine adapter thread (plan 9.5): one thread owns the libmpv handle, performs every potentially blocking
//! call, receives the events and publishes owned snapshots. The UI never calls the engine.

use crate::icy::clean_icy_title;
use crate::mpv::{Ev, Mpv, Value};
use crate::{Player, Snapshot};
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

/// The engine settings for a pre-roll of `preroll` seconds (0 = none). With a pre-roll a station waits until that much
/// of it is collected before the sound starts, which gives a cushion against skipping; without one it starts at once.
/// Either way the engine keeps 10 seconds more than it waits for ahead when the server sends faster than real time, and
/// the sound output holds half a second, which carries it over a moment when the computer is busy.
pub fn buffer_options(preroll: u32) -> Vec<(&'static str, String)> {
    let preroll = preroll.min(MAX_BUFFER_SECS);
    let wait = preroll.max(REBUFFER_SECS);
    vec![
        ("cache-pause-initial", if preroll > 0 { "yes" } else { "no" }.into()),
        ("cache-pause-wait", wait.to_string()),
        ("demuxer-readahead-secs", (wait + 10).to_string()),
        ("cache-secs", (wait + 10).to_string()),
        ("demuxer-max-bytes", "16MiB".into()),
        ("audio-buffer", "0.5".into()),
    ]
}

enum Cmd {
    Play { url: String, generation: u64 },
    Stop,
    Volume(i64),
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
    /// Never fails: a missing or broken engine leaves `available() == false` and every call a safe no-op.
    pub fn new(cfg: EngineConfig) -> EnginePlayer {
        let shared = Arc::new(Mutex::new(Shared { snap: Snapshot { volume: 70, ..Snapshot::default() } }));
        let (tx, rx) = channel::<Cmd>();
        let (ready_tx, ready_rx) = channel::<Result<(), String>>();
        let sh = shared.clone();
        let spawned = std::thread::Builder::new().name("audio-engine".into()).spawn(move || adapter(cfg, rx, ready_tx, sh));
        let result = match spawned {
            Ok(_) => ready_rx.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| Err("audio engine did not start".into())),
            Err(e) => Err(e.to_string()),
        };
        {
            let mut g = shared.lock().unwrap();
            match &result {
                Ok(()) => g.snap.available = true,
                Err(e) => {
                    g.snap.available = false;
                    g.snap.engine_error = e.clone();
                }
            }
        }
        EnginePlayer { tx: Mutex::new(if result.is_ok() { Some(tx) } else { None }), shared }
    }

    fn send(&self, c: Cmd) -> bool {
        self.tx.lock().unwrap().as_ref().is_some_and(|t| t.send(c).is_ok())
    }
}

impl Player for EnginePlayer {
    fn available(&self) -> bool {
        self.shared.lock().unwrap().snap.available
    }

    fn error(&self) -> String {
        let g = self.shared.lock().unwrap();
        if g.snap.available { g.snap.error.clone() } else { g.snap.engine_error.clone() }
    }

    fn play(&self, url: &str, local: bool, generation: u64) -> bool {
        if !valid_url(url, false, false, local) {
            self.shared.lock().unwrap().snap.error = "Unsupported or invalid network stream URL".into();
            return false;
        }
        if !self.available() {
            return false;
        }
        {
            let mut g = self.shared.lock().unwrap();
            g.snap.error.clear();
            g.snap.generation = generation;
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
            g.snap.icy_title.clear();
        }
        self.send(Cmd::Stop);
    }

    fn set_volume(&self, v: i32) {
        let v = v.clamp(0, 100);
        self.shared.lock().unwrap().snap.volume = v as u8;
        self.send(Cmd::Volume(v as i64));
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
        g.snap.available = false;
        g.snap.playing = false;
    }
}

fn adapter(cfg: EngineConfig, rx: Receiver<Cmd>, ready: Sender<Result<(), String>>, shared: Arc<Mutex<Shared>>) {
    let mut mpv = match Mpv::load(cfg.library.clone()) {
        Ok(m) => m,
        Err(e) => {
            let _ = ready.send(Err(e));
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
        let _ = ready.send(Err(e.lines().next().unwrap_or("engine init failed").to_string()));
        return;
    }
    let _ = ready.send(Ok(()));

    let (mut normalize, mut meter) = (false, false);
    let mut generation: u64 = 0;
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
                Ok(Cmd::Normalize(on)) => {
                    normalize = on;
                    apply_filters(&mpv, normalize, meter);
                }
                Ok(Cmd::Buffer(secs)) => {
                    for (k, v) in buffer_options(secs) {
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
        match mpv.wait(if meter { 0.02 } else { 0.05 }) {
            Ev::EndError { message, .. } => {
                let mut sh = shared.lock().unwrap();
                if sh.snap.generation == generation {
                    sh.snap.error = redact_text(&message, &[]);
                }
            }
            Ev::Shutdown => {
                mpv.destroy();
                return;
            }
            _ => {}
        }
        // poll the properties the UI reads, at 5 Hz (30 Hz while metering)
        let due = if meter { Duration::from_millis(30) } else { Duration::from_millis(200) };
        if last_poll.elapsed() >= due {
            last_poll = Instant::now();
            let idle = mpv.get_string("idle-active").is_some_and(|s| s == "yes");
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
