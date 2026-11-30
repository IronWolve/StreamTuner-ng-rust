//! The engine adapter thread (plan 9.5): one thread owns the engine library handle, performs every potentially blocking
//! call, receives the events and publishes owned snapshots. The UI never calls the engine.

use crate::icy::clean_icy_title;
use crate::binding::{EngineLib, Ev, Value, Wakeup};
use crate::{EngineState, Player, Snapshot};
use st_core::compat::strip;
use st_core::security::{redact_text, valid_url};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Sender};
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
    Play { url: String, generation: u64, epoch: u64 },
    Stop,
    Volume(i64),
    Mute(bool),
    Normalize(bool),
    Meter(bool),
    Buffer(u32),
    Shutdown(Sender<()>),
}

#[derive(Default)]
struct Commands {
    jobs: Vec<Cmd>,
    closed: bool,
}

impl Commands {
    fn push(&mut self, cmd: Cmd) -> bool {
        if self.closed {
            return false;
        }
        match cmd {
            Cmd::Shutdown(_) => {
                self.closed = true;
                self.jobs.clear();
            }
            Cmd::Stop => self.jobs.retain(|job| !matches!(job, Cmd::Play { .. } | Cmd::Stop)),
            _ => {
                let kind = std::mem::discriminant(&cmd);
                self.jobs.retain(|job| std::mem::discriminant(job) != kind);
            }
        }
        self.jobs.push(cmd);
        true
    }

    /// The adapter is gone: nothing more is taken, and what waits is dropped, so a shutdown that is waiting for its
    /// answer sees at once that none will come.
    fn close(&mut self) {
        self.closed = true;
        self.jobs.clear();
    }
}

#[derive(Default)]
struct StreamIdentity {
    expected: Vec<std::ops::RangeInclusive<i64>>,
    active: Option<i64>,
    adopt_next: bool,
}

impl StreamIdentity {
    fn new(entry: Option<i64>) -> Self {
        match entry {
            Some(entry) => Self { expected: vec![entry..=entry], active: None, adopt_next: false },
            None => Self { expected: Vec::new(), active: None, adopt_next: true },
        }
    }

    fn contains(&self, id: i64) -> bool {
        self.expected.iter().any(|range| range.contains(&id))
    }

    fn start(&mut self, entry: i64) {
        if self.adopt_next {
            self.adopt_next = false;
            self.expected.push(entry..=entry);
            self.active = Some(entry);
        } else {
            self.active = self.contains(entry).then_some(entry);
        }
    }

    fn expand(&mut self, entry: i64, first: i64, count: i32) {
        if self.contains(entry) && count > 0 {
            if let Some(last) = first.checked_add(i64::from(count) - 1) {
                self.expected.push(first..=last);
            }
        }
    }
}

struct Shared {
    snap: Snapshot,
    epoch: u64,
}

/// The real player: the engine library on its adapter thread.
pub struct EnginePlayer {
    commands: Arc<Mutex<Commands>>,
    shared: Arc<Mutex<Shared>>,
    wakeup: Arc<Mutex<Option<Wakeup>>>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Drop for EnginePlayer {
    fn drop(&mut self) {
        self.commands.lock().unwrap_or_else(|e| e.into_inner()).close();
        self.wake();
    }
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
        let shared = Arc::new(Mutex::new(Shared {
            snap: Snapshot { volume: 70, state: EngineState::Starting, ..Snapshot::default() },
            epoch: 0,
        }));
        let commands = Arc::new(Mutex::new(Commands::default()));
        let wakeup = Arc::new(Mutex::new(None));
        let (queue, sh, wake) = (commands.clone(), shared.clone(), wakeup.clone());
        let worker = match std::thread::Builder::new().name("audio-engine".into()).spawn(move || adapter(cfg, queue, sh, wake)) {
            Ok(handle) => Some(handle),
            Err(e) => {
                fail(&shared, e.to_string());
                commands.lock().unwrap_or_else(|e| e.into_inner()).close();
                None
            }
        };
        EnginePlayer { commands, shared, wakeup, worker: Mutex::new(worker) }
    }

    /// Wait until the engine is up: true when it is `Ready`, false when it failed or `timeout` passed first. Only the
    /// headless self-check and tests wait; the window reads the state from the snapshot instead.
    pub fn wait_ready(&self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        loop {
            match self.shared.lock().unwrap_or_else(|e| e.into_inner()).snap.state {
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

    fn wake(&self) {
        let guard = self.wakeup.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(w) = guard.as_ref() {
            w.wake();
        }
    }

    fn send(&self, c: Cmd) -> bool {
        let queued = self.commands.lock().unwrap_or_else(|e| e.into_inner()).push(c);
        if queued {
            self.wake();
        }
        queued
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
        let epoch = {
            let mut g = self.shared.lock().unwrap();
            // while the engine starts the station is queued (true); once it has failed there is nothing to play it
            if g.snap.state == EngineState::Failed {
                return false;
            }
            g.epoch = g.epoch.wrapping_add(1).max(1);
            g.snap.error.clear();
            g.snap.generation = generation;
            g.snap.heard = false;
            g.snap.icy_title.clear();
            g.snap.playing = true; // not idle while connecting
            g.snap.accepted = false;
            g.snap.retained_playback = false;
            g.snap.bitrate_kbps = 0;
            g.snap.codec.clear();
            g.snap.buffer_percent = None;
            g.snap.levels = None;
            g.epoch
        };
        self.send(Cmd::Play { url: url.to_string(), generation, epoch })
    }

    fn stop(&self) {
        {
            let mut g = self.shared.lock().unwrap();
            g.epoch = g.epoch.wrapping_add(1).max(1);
            g.snap.playing = false;
            g.snap.accepted = false;
            g.snap.retained_playback = false;
            g.snap.heard = false;
            g.snap.icy_title.clear();
            g.snap.levels = None;
            g.snap.bitrate_kbps = 0;
            g.snap.codec.clear();
            g.snap.buffer_percent = None;
            g.snap.error.clear();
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

    fn levels(&self) -> Option<[f32; 4]> {
        self.shared.lock().unwrap().snap.levels
    }

    fn shutdown(&self) {
        let (ack_tx, ack_rx) = channel();
        let acked = if self.send(Cmd::Shutdown(ack_tx)) {
            ack_rx.recv_timeout(Duration::from_secs(5)).is_ok()
        } else {
            false
        };
        if acked {
            if let Some(handle) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = handle.join();
            }
        }
        let mut g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        g.snap.state = EngineState::Failed;
        g.snap.playing = false;
    }
}

/// The engine did not come up: publish why, and drop any station that was queued while it started.
fn fail(shared: &Mutex<Shared>, why: String) {
    let mut g = shared.lock().unwrap_or_else(|e| e.into_inner());
    g.snap.state = EngineState::Failed;
    g.snap.engine_error = why;
    g.snap.playing = false;
}

fn is_requested(shared: &Mutex<Shared>, generation: u64, epoch: u64) -> bool {
    let g = shared.lock().unwrap_or_else(|e| e.into_inner());
    g.snap.playing && g.snap.generation == generation && g.epoch == epoch
}

/// Marks the engine failed and closes the queue if the adapter thread unwinds unexpectedly.
struct AdapterGuard {
    shared: Arc<Mutex<Shared>>,
    queue: Arc<Mutex<Commands>>,
    armed: bool,
}

impl AdapterGuard {
    fn new(shared: Arc<Mutex<Shared>>, queue: Arc<Mutex<Commands>>) -> Self {
        Self { shared, queue, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for AdapterGuard {
    fn drop(&mut self) {
        if self.armed {
            fail(&self.shared, "Audio engine stopped".into());
            self.queue.lock().unwrap_or_else(|e| e.into_inner()).close();
        }
    }
}

fn handle_event(
    ev: &Ev,
    stream: &mut StreamIdentity,
    start: &mut Start,
    observed_idle: &mut bool,
    shared: &Mutex<Shared>,
    generation: u64,
    active_epoch: u64,
) {
    match ev {
        Ev::StartFile(entry) => {
            stream.start(*entry);
            start.loaded = false;
            if stream.active.is_some() {
                *observed_idle = false;
            }
        }
        Ev::Playlist { entry, first, count } => stream.expand(*entry, *first, *count),
        Ev::FileLoaded if stream.active.is_some() => {
            start.file_loaded();
            *observed_idle = false;
            let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
            if sh.epoch == active_epoch {
                apply_event(&mut sh.snap, generation, ev);
                if sh.snap.generation == generation {
                    sh.snap.accepted = true;
                }
            }
        }
        Ev::EndError { entry, .. } if stream.contains(*entry) => {
            let entry = *entry;
            let ended_active = stream.active == Some(entry) || stream.active.is_none();
            if ended_active {
                stream.active = None;
                start.loaded = false;
                *observed_idle = false;
            }
            let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
            if sh.epoch == active_epoch {
                apply_event(&mut sh.snap, generation, ev);
                if ended_active && sh.snap.generation == generation {
                    sh.snap.levels = None;
                }
            }
        }
        Ev::EndOther(entry) if stream.active == Some(*entry) || (stream.active.is_none() && stream.contains(*entry)) => {
            stream.active = None;
            start.loaded = false;
            *observed_idle = false;
            let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
            if sh.epoch == active_epoch && sh.snap.generation == generation {
                sh.snap.levels = None;
            }
        }
        _ => {}
    }
}

/// Loads and initialises the engine first, then serves the commands in the order they were sent, so a volume or filter
/// choice made while it was starting still applies (after the adapter's own `volume 70`).
fn adapter(
    cfg: EngineConfig,
    queue: Arc<Mutex<Commands>>,
    shared: Arc<Mutex<Shared>>,
    wakeup: Arc<Mutex<Option<Wakeup>>>,
) {
    let mut guard = AdapterGuard::new(shared.clone(), queue.clone());
    let mut lib = match EngineLib::load(cfg.library.clone()) {
        Ok(m) => m,
        Err(e) => {
            fail(&shared, e);
            queue.lock().unwrap_or_else(|e| e.into_inner()).close();
            guard.disarm();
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
            lib.set_option(k, v)?;
        }
        for (k, v) in buffer_options(cfg.buffer_secs) {
            let _ = lib.set_option(k, &v);
        }
        // scripts and ytdl are disabled when the build knows the options (a minimal build does not)
        let _ = lib.set_option("load-scripts", "no");
        let _ = lib.set_option("ytdl", "no");
        if let Some(ua) = &cfg.user_agent {
            let _ = lib.set_option("user-agent", ua);
        }
        if cfg!(target_os = "linux") {
            let ca = cfg.ca_file.clone().or_else(|| ["/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt", "/etc/ssl/cert.pem"].iter().map(PathBuf::from).find(|p| p.exists()));
            if let Some(ca) = ca {
                lib.set_option("tls-ca-file", &ca.to_string_lossy())?;
            }
            if cfg.audio_driver.is_none() {
                lib.set_option("ao", "pulse,pipewire,alsa")?;
            }
        }
        if let Some(ao) = &cfg.audio_driver {
            lib.set_option("ao", ao)?;
        }
        lib.initialize()?;
        lib.set_property("volume", "70")?;
        Ok(())
    })();
    if let Err(e) = init {
        drop(lib);
        fail(&shared, e.lines().next().unwrap_or("engine init failed").to_string());
        queue.lock().unwrap_or_else(|e| e.into_inner()).close();
        guard.disarm();
        return;
    }
    {
        let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.closed {
            let ack = std::mem::take(&mut q.jobs).into_iter().find_map(|c| match c {
                Cmd::Shutdown(ack) => Some(ack),
                _ => None,
            });
            drop(q);
            guard.disarm();
            drop(lib);
            if let Some(ack) = ack {
                let _ = ack.send(());
            }
            return;
        }
    }
    lib.bind_wakeup(wakeup);
    shared.lock().unwrap_or_else(|e| e.into_inner()).snap.state = EngineState::Ready;

    let (mut normalize, mut meter) = (false, false);
    let mut generation: u64 = 0;
    let mut active_epoch: u64 = 0;
    let mut preroll = cfg.buffer_secs.min(MAX_BUFFER_SECS);
    let mut start = Start::default();
    let mut last_poll: Option<Instant> = None;
    let mut last_levels: Option<Instant> = None;
    let mut observed_idle = true;
    let mut stream = StreamIdentity::default();
    let apply_filters = |lib: &EngineLib, normalize: bool, meter: bool| {
        let mut parts: Vec<&str> = Vec::new();
        if normalize {
            parts.push(NORMALIZE);
        }
        if meter {
            parts.push(METER); // the meter goes last so it measures the final output
        }
        let _ = lib.set_property("af", &parts.join(",")); // a bad filter must never kill playback
    };
    loop {
        // A stalled native call leaves a bounded set of latest settings and playback intents.
        let (commands, closed) = {
            let mut queue = queue.lock().unwrap_or_else(|e| e.into_inner());
            (std::mem::take(&mut queue.jobs), queue.closed)
        };
        if closed {
            guard.disarm();
            let ack = commands.into_iter().find_map(|c| match c {
                Cmd::Shutdown(ack) => Some(ack),
                _ => None,
            });
            drop(lib);
            if let Some(ack) = ack {
                let _ = ack.send(());
            }
            return;
        }
        for command in commands {
            match command {
                Cmd::Play { url, generation: g, epoch } => {
                    if !is_requested(&shared, g, epoch) {
                        continue;
                    }
                    let _ = lib.set_property("cache-pause-wait", &start_wait(preroll).to_string());
                    let muted = shared.lock().unwrap_or_else(|e| e.into_inner()).snap.muted;
                    let _ = lib.set_property("mute", if muted { "yes" } else { "no" });
                    if !is_requested(&shared, g, epoch) {
                        continue;
                    }
                    match lib.load_file(&url) {
                        Ok(entry) => {
                            generation = g;
                            active_epoch = epoch;
                            stream = StreamIdentity::new(entry);
                            start.begin(preroll);
                            observed_idle = false;
                        }
                        Err(e) => {
                            let retained = stream.active.is_some() && lib.get_string("idle-active").is_some_and(|s| s == "no");
                            let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
                            if sh.epoch == epoch && sh.snap.generation == g {
                                sh.snap.error = redact_text(&e, &[]);
                                sh.snap.retained_playback = retained;
                                sh.snap.playing = retained;
                                generation = g;
                                active_epoch = epoch;
                            }
                            if !retained && !start.loaded && stream.active.is_none() {
                                observed_idle = true;
                            }
                        }
                    }
                }
                Cmd::Stop => {
                    let _ = lib.command(&["stop"]);
                    active_epoch = 0;
                    stream = StreamIdentity::default();
                    start = Start::default();
                    observed_idle = true;
                }
                Cmd::Volume(v) => {
                    let _ = lib.set_property("volume", &v.to_string());
                }
                Cmd::Mute(on) => {
                    let _ = lib.set_property("mute", if on { "yes" } else { "no" });
                }
                Cmd::Normalize(on) => {
                    normalize = on;
                    apply_filters(&lib, normalize, meter);
                }
                Cmd::Buffer(secs) => {
                    preroll = secs.min(MAX_BUFFER_SECS);
                    for (k, v) in buffer_options(secs) {
                        // a station that is playing keeps its dropout wait; the new pre-roll is the wait of the next start
                        if k == "cache-pause-wait" && !start.waiting {
                            continue;
                        }
                        let _ = lib.set_property(k, &v);
                    }
                }
                Cmd::Meter(on) => {
                    meter = on;
                    apply_filters(&lib, normalize, meter);
                    if !on {
                        shared.lock().unwrap_or_else(|e| e.into_inner()).snap.levels = None;
                    }
                }
                Cmd::Shutdown(ack) => {
                    guard.disarm();
                    drop(lib);
                    let _ = ack.send(());
                    return;
                }
            }
        }
        // Longer wait when idle (commands wake the wait immediately via `Wakeup`).
        let idle_now = !start.loaded && stream.active.is_none() && (active_epoch == 0 || observed_idle);
        let wait_secs = if idle_now {
            0.5
        } else if meter && start.loaded {
            0.02
        } else {
            0.05
        };
        let ev = lib.wait(wait_secs);
        if matches!(ev, Ev::Shutdown) {
            drop(lib);
            fail(&shared, "Audio engine stopped".into());
            queue.lock().unwrap_or_else(|e| e.into_inner()).close();
            guard.disarm();
            return;
        }
        handle_event(&ev, &mut stream, &mut start, &mut observed_idle, &shared, generation, active_epoch);
        if meter && start.loaded && last_levels.is_none_or(|t| t.elapsed() >= Duration::from_millis(30)) {
            last_levels = Some(Instant::now());
            let levels = lib.get_vumeter_levels();
            let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
            if sh.epoch == active_epoch && sh.snap.generation == generation {
                sh.snap.levels = levels;
            }
        }
        // Status and ICY work is independent of the faster meter cadence; skip once idle is observed.
        let idle_now = !start.loaded && stream.active.is_none() && (active_epoch == 0 || observed_idle);
        if !idle_now && last_poll.is_none_or(|t| t.elapsed() >= Duration::from_millis(200)) {
            last_poll = Some(Instant::now());
            let idle = lib.get_string("idle-active").is_some_and(|s| s == "yes");
            if !start.loaded {
                if idle && stream.active.is_none() {
                    observed_idle = true;
                }
                let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
                if sh.epoch == active_epoch && sh.snap.generation == generation && !sh.snap.retained_playback {
                    sh.snap.playing = !idle;
                }
                continue;
            }
            let core_idle = lib.get_string("core-idle").map(|s| s == "yes");
            if start.sound_began(core_idle) {
                let _ = lib.set_property("cache-pause-wait", &REBUFFER_SECS.to_string());
            }
            let title = match lib.get_node("metadata") {
                Some(md @ Value::Map(_)) => {
                    let pick = |k: &str| match md.get(k) {
                        Some(Value::Str(s)) if !s.is_empty() => Some(s.clone()),
                        _ => None,
                    };
                    clean_icy_title(&pick("icy-title").or_else(|| pick("title")).unwrap_or_default())
                }
                _ => String::new(),
            };
            let bitrate = lib.get_string("audio-bitrate").and_then(|s| strip(&s).parse::<f64>().ok()).filter(|b| b.is_finite() && *b > 0.0).map_or(0, |b| (b / 1000.0).round() as u32);
            let codec = lib.get_string("audio-codec-name").unwrap_or_default();
            let buffer = lib.get_string("cache-buffering-state").and_then(|s| strip(&s).parse::<f64>().ok()).map(|b| b.clamp(0.0, 100.0) as u8);
            let mut sh = shared.lock().unwrap_or_else(|e| e.into_inner());
            // a reply is accepted only for the current playback generation and epoch
            if sh.epoch == active_epoch && sh.snap.generation == generation {
                sh.snap.playing = !idle;
                // core-idle is false only while the core is actually advancing, which is the sound having started
                if !idle && core_idle == Some(false) {
                    sh.snap.heard = true;
                }
                sh.snap.icy_title = title;
                sh.snap.bitrate_kbps = bitrate;
                sh.snap.codec = codec;
                sh.snap.buffer_percent = buffer;
            }
        }
    }
}

#[cfg(test)]
include!("engine.tests.rs");
