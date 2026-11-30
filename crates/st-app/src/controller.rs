//! The application controller (plan 5, 9.3): state, commands and the result messages of the background jobs.
//! Only the UI thread mutates it; workers post `Event`s on one channel that `pump` drains. Every message carries the
//! token of its own operation, so a stale completion can never replace a newer view.

use crate::presence::{self, Action as PresenceAction, Presence, Throttle};
use crate::list_providers::{BookmarksProvider, LocalProvider, FAVORITES, LOCAL};
use crate::memcache::{MemCache, Stamp, row_cost};
use crate::pool::Pool;

mod browse;
mod pager;
mod playback;
mod refresh;
mod search;
mod transfer;
pub use transfer::ListKind;
use serde_json::Value;
use st_core::compat::thousands;
use st_core::security::{redact_text, redact_url, valid_url};
use st_core::{station_row, Row, Status};
use st_host::{Call, CallData, Method, OptionSource, PluginHost, PluginState, ProviderMeta};
use st_net::{CancelToken, HttpService};
use st_player::{EngineState, Player};
use st_store::cache::{DiskCache, Payload, CATEGORIES_KEY};
use st_store::files::Files;
use st_store::lists::{Bookmarks, LocalStations};
use st_store::secrets::Secrets;
use st_store::settings::Settings;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const LISTENERS_CATEGORY: &str = "\u{2605} With Listeners";
const DISPLAY_CAP: usize = 100_000;
const MAX_PAGE_REQUESTS: usize = 2048;
const LOAD_TIMEOUT: Duration = Duration::from_secs(45);
/// Back and Forward remember this many lists. Opening another drops what was ahead.
const NAV_LIMIT: usize = 60;
/// The most rows one result message carries. A provider that does not page answers with its whole directory in one
/// call; the worker cuts that into messages this size so the window applies it in steps (see `pump`).
const SLICE: usize = 2_000;
/// One `pump` applies about this many rows (a message that is not a list counts as one) and then stops, so a long
/// queue of results reaches the window over several ticks instead of in one. A message is never split.
const ROW_BUDGET: usize = 10_000;
/// ... or stops once this much time has passed, whichever comes first. The rest stays in the channel, in order.
const PUMP_BUDGET: Duration = Duration::from_millis(8);
/// Results waiting for `pump`: a worker that finishes while this many are queued waits for room on its own thread
/// (holding its pool slot), so a window that is busy slows the workers down instead of piling results up (plan 9.3).
/// Only worker threads ever send; the window's thread only receives, so a full queue can never block it.
const RESULT_QUEUE: usize = 128;
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(12);
/// How long each start-up message about a preserved data file stays up before the next one.
const STARTUP_NOTE_HOLD: Duration = Duration::from_secs(8);
/// How often a song history that could not be read is tried again.
const HISTORY_RETRY_SECS: u32 = 5;
/// The background refresh of the visible category runs every 20 minutes (plan 5.4).
pub const BACKGROUND_REFRESH_SECS: u64 = 20 * 60;
/// The 20-minute refresh leaves the All category and lists bigger than this to the 6-hour rule (D55).
const REFRESH_MAX_ROWS: usize = 3_000;
/// A page refused because the provider's slots are full is asked again this many times (D55).
const BUSY_RETRIES: u32 = 6;
/// How long a refresh that came due while the window was hidden waits after the window returns.
const REFRESH_AFTER_SHOW: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchScope {
    ThisSource,
    AllSources,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ServiceEntry {
    pub id: String,
    pub title: String,
    pub icon: Option<String>,
    pub status: Option<Status>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct StatusLine {
    pub text: String,
    pub error: bool,
    pub seq: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Playing {
    pub row: Row,
    pub source: String,
}

/// Everything the UI draws.
#[derive(Debug, Clone)]
pub struct View {
    pub services: Vec<ServiceEntry>,
    pub current_service: Option<String>,
    pub categories: Vec<String>,
    pub categories_loading: bool,
    pub current_category: Option<String>,
    pub rows: Arc<Vec<Row>>,
    pub rows_rev: u64,
    pub loading: bool,
    pub notice: String,
    pub can_retry: bool,
    pub can_cancel: bool,
    /// A Reload all run is under way (the Cancel button is shown for it).
    pub reload_all: bool,
    pub status: StatusLine,
    pub search_text: String,
    pub search_scope: SearchScope,
    pub playing: Option<Playing>,
    pub player_text: String,
    pub stream_info: String,
    pub volume: u8,
    /// Muted until the volume is moved. Not saved: a start is always with sound.
    pub muted: bool,
    pub normalize: bool,
    pub no_engine: Option<String>,
    pub levels: Option<[f32; 4]>,
    pub visualization: String,
    pub extra_columns: Vec<st_core::ExtraColumn>,
    /// One `{service}: {reason}` line per failed service of an all-sources search (the notice tooltip).
    pub notice_tip: String,
    /// When `rows` grew by appending (`rows_append_rev == rows_rev`), the length before: the table extends instead of rebuilding.
    pub rows_append_base: usize,
    /// Bumped when the service changes; the window then applies `default_sort`. A category of that service keeps the sort.
    pub sort_epoch: u64,
    pub default_sort: Option<(String, bool)>,
    pub rows_append_rev: u64,
    /// Pending live titles for incremental table updates. The catalog remains immutable.
    pub row_patch: Vec<(String, String)>,
    pub live_titles: HashMap<String, String>,
    /// A search view is on screen (the Back to category button shows).
    pub in_search: bool,
    /// A row just left the list on screen. The window selects the station that takes its place, then clears this.
    pub select_after_drop: Option<String>,
}

impl View {
    pub fn playing_text<'a>(&'a self, row: &'a Row) -> &'a str {
        self.live_titles.get(&row.url).map_or(row.playing.as_str(), String::as_str)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Token {
    cgen: u64,
    svc: u64,
    view: u64,
    job: u64,
}

enum Event {
    CatsDisk { cgen: u64, svc: u64, cid: String, hit: Option<(Vec<String>, f64)> },
    Cats { cgen: u64, svc: u64, cid: String, result: st_core::CallResult<CallData>, fresh: bool },
    RowsDisk { token: Token, cid: String, cat: String, hit: Option<(Vec<Row>, f64, usize)> },
    ListenerRows { token: Token, rows: Vec<Row> },
    /// The All category with the newer category snapshots merged in, made from `base`.
    AllUnion { token: Token, base: Arc<Vec<Row>>, rows: Vec<Row>, said: String },
    Page { token: Token, cid: String, rows: Vec<Row>, cost: usize, status: Status, message: String, errors: Vec<String>, complete: bool, last: bool, retrying: bool },
    Resolved { lookup: u64, row: Row, result: st_core::CallResult<CallData> },
    Transfer(transfer::TransferKind, transfer::TransferDone),
    AllPage { view: u64, cid: String, rows: Vec<Row>, status: Status, message: String, errors: Vec<String>, complete: bool, last: bool },
    /// The saved lists a Reload all run was waiting for, with the open list at the time of the request.
    ReloadIndex { id: u64, current: (Option<String>, Option<String>), pairs: Vec<(String, String)> },
    BgDone { job: u64, run: u64, cid: String, cat: String, epoch: u64, cgen: u64, cats: Option<Vec<String>>, rows: Arc<Vec<Row>>, prepared: CatalogWork, complete: bool, error: String },
    /// A favorite's stream announced (or did not announce) its song.
    SongFound { round: u64, url: String, title: Option<String> },
    SongsLoaded(crate::songlog::Loaded),
    /// The cache files are gone; how many there were.
    CacheCleared(usize),
}

struct CatalogWork {
    cost: usize,
    identical_to: Option<Arc<Vec<Row>>>,
}

/// An all-sources search in progress (plan 5.7).
struct AllSearch {
    view: u64,
    query: String,
    cancel: CancelToken,
    pending: Vec<String>,
    failures: Vec<(String, String)>,
    seen: HashSet<String>,
    rows: Vec<Row>,
    /// When the window was last given `rows`.
    last_publish: Instant,
    /// `view.rows_rev` of the list this search last put on screen: another revision means that list was replaced.
    shown_rev: u64,
    capped: bool,
}

struct BgJob {
    cancel: CancelToken,
    /// Which refresh holds the key: a cancelled older one finishing late must not free its successor's slot.
    id: u64,
}

/// A "Reload all" run: the saved lists still to refresh, those queued or running, and the counts for the status line.
struct ReloadAll {
    /// Tells this run's lists from those of an earlier run or of the timed refresh when they finish.
    id: u64,
    /// (feed, category, refresh the feed's categories too)
    queue: VecDeque<(String, String, bool)>,
    waiting: HashSet<(String, String)>,
    total: usize,
    done: usize,
    failed: usize,
    /// While music plays the next list waits until this moment, so the lists come one by one with a pause between.
    pause_until: Option<Instant>,
}

/// What asking for a background refresh came to.
enum BgStart {
    Started,
    /// Nothing to fetch: a derived view, or the same list already on its way.
    Skipped,
    /// The work queue is full.
    Refused,
}

/// Looking up the songs of the favorites: how many streams are asked, answered and had a song.
#[derive(Default)]
struct SongHunt {
    round: u64,
    cancel: CancelToken,
    /// Fetch the songs when the Favorites list has loaded (set by F5).
    wanted: bool,
    total: usize,
    answered: usize,
    found: usize,
    new_titles: Vec<(String, String)>,
}

/// Lists refreshed at the same time by a Reload all run: two when nothing is playing, one while music plays.
const RELOAD_ALL_PARALLEL: usize = 2;
/// An all-sources search shows results that arrived but were held back by the size rule once this long has passed.
const ALL_PUBLISH_STALE: Duration = Duration::from_millis(500);
/// Each publish copies the whole list, so the longer it is the longer small growth may wait: another half second for
/// every 10,000 stations on screen.
fn all_publish_stale(published: usize) -> Duration {
    ALL_PUBLISH_STALE * (1 + (published / 10_000) as u32)
}
/// The pause between two lists of a Reload all run while music plays.
const RELOAD_ALL_PAUSE: Duration = Duration::from_secs(1);
/// Favorites asked for their song at the same time: three when nothing is playing, two while music plays.
const SONG_HUNT_WORKERS: usize = 3;
/// Favorites asked for their song at once by F5 (the first this many in the list).
const SONG_HUNT_MAX: usize = 100;

struct LoadHandle {
    token: Token,
    cancel: CancelToken,
    cid: String,
    category: String,
    search: Option<String>,
    retain: bool,
    cacheable: bool,
    /// What the pages so far said: any of them partial (not complete, or with errors), the first errors and whether the
    /// display cap cut the list. A clean last page does not make a load whole when an earlier page was not.
    partial: bool,
    errors: Vec<String>,
    capped: bool,
    /// What the sources said about pages that arrived (rejected rows, for one): the first two different ones.
    notes: Vec<String>,
    cost: usize,
}

/// Everything the controller is built from; tests pass fakes.
pub struct Deps {
    pub host: Arc<PluginHost>,
    pub player: Arc<dyn Player>,
    pub settings: Settings,
    pub bookmarks: Bookmarks,
    pub local: LocalStations,
    pub disk: DiskCache,
    pub files: Files,
}

pub struct Controller {
    d: Deps,
    tx: SyncSender<Event>,
    rx: Receiver<Event>,
    resolve_tx: SyncSender<Event>,
    resolve_rx: Receiver<Event>,
    work: Pool,
    playback: Pool,
    song_lookups: Pool,
    cache: Pool,
    io: Pool,
    mem: MemCache,
    cat_mem: HashMap<String, (Arc<Vec<String>>, Stamp)>,
    svc_gen: u64,
    view_gen: u64,
    resolve_cancel: CancelToken,
    job_seq: u64,
    load: Option<LoadHandle>,
    listeners_job: Option<Token>,
    retain_buf: Vec<Row>,
    /// Rows of a live load not yet published in full (published geometrically, see `on_page`).
    live_buf: Vec<Row>,
    /// `view.rows_rev` when the running `pump` began: a list made after that has not been seen by the window yet.
    pump_rows_rev: u64,
    /// Rows the last `pump` applied, and the page messages applied so far (test hooks).
    last_pump_rows: usize,
    pages_applied: u64,
    pages_dropped: u64,
    /// Where the user has been: (service, category). Back and Forward move along it.
    nav: Vec<(String, String)>,
    nav_pos: usize,
    /// The list Back or Forward is moving to, until that list is actually shown.
    nav_target: Option<(String, String)>,
    want_category: Option<String>,
    /// Playback: the phase of the station on the player line and what the engine holds (see `Playback`).
    pb: playback::Playback,
    last_np: String,
    /// Songs heard, newest first (it is stored oldest first and shared with the save job and the history window), saved
    /// in the data folder; `song_rev` changes whenever the list does.
    pub song_history: crate::songlog::SongHistory,
    pub song_rev: u64,
    history_loading: bool,
    discard_loaded_history: bool,
    /// The saved history could not be opened or read: it is not saved over, and the load is tried again.
    history_unread: bool,
    history_retry_secs: u32,
    /// Writes the history in the background, only ever the newest version; the controller never writes it itself except on quit.
    songs_saver: Arc<crate::songlog::Saver>,
    meter_on: bool,
    status_expires: Option<Instant>,
    all: Option<AllSearch>,
    bg: HashMap<(String, String), BgJob>,
    ra: Option<ReloadAll>,
    /// A Reload all run whose list of saved lists is still being read by a worker (its id).
    ra_index: Option<u64>,
    http: Option<Arc<HttpService>>,
    /// The song each favorite's stream last announced, shown in the Playing column of Favorites and History.
    fav_songs: HashMap<String, String>,
    hunt: SongHunt,
    epochs: HashMap<String, u64>,
    cache_gen: u64,
    bg_secs: u64,
    /// The window is on screen. A hidden or minimised window postpones the 20-minute refresh.
    window_shown: bool,
    /// The 20-minute refresh came due while nobody was looking.
    refresh_due: bool,
    /// When a postponed refresh may run (1.5 s after the window returns).
    refresh_at: Option<Instant>,
    /// Cancels the category fetch of the service just left. A search or a category click does not.
    cat_cancel: CancelToken,
    /// Cancels a disk read the view has already moved on from, before the file is parsed.
    disk_cancel: CancelToken,
    /// The Options "Cache & Data" message line and the busy flag of an export or import.
    pub data_msg: String,
    pub data_busy: bool,
    /// The station cache is being cleared (the button is disabled meanwhile).
    pub cache_clearing: bool,
    transfer_pending: usize,
    /// Bumped when a backup import changed settings or lists, so the window re-reads what it shows.
    pub data_rev: u64,
    /// A batch Add station is running (the Add action is disabled meanwhile).
    pub batch_pending: bool,
    notice_hold: Option<(String, Instant)>,
    /// Start-up messages about preserved data files still waiting their turn (see `show_startup_notes`).
    startup_notes: Vec<String>,
    presence: Option<Presence>,
    presence_throttle: Throttle,
    presence_connector: Option<Arc<dyn Fn() -> presence::Connector + Send + Sync>>,
    /// Desktop pop-ups waiting for the window: (title, message).
    pub notifications: Vec<(String, String)>,
    last_notified: String,
    pub view: View,
}

/// Reads provider option values from the settings and the secret store.
pub struct SettingsOptions {
    pub settings: Settings,
    pub secrets: Secrets,
}

impl OptionSource for SettingsOptions {
    fn get(&self, key: &str) -> Option<String> {
        if self.secrets.is_secret(key) {
            Some(self.secrets.get(key))
        } else if self.settings.contains(key) {
            Some(self.settings.get_str(key, ""))
        } else {
            None
        }
    }
}

/// Apply `category_pins` first (declared order), sort the rest by lower-case when `category_sort`, and inject the
/// derived listeners category under the All category.
pub fn arrange_categories(meta: &ProviderMeta, names: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in &meta.category_pins {
        if names.contains(p) && !out.contains(p) {
            out.push(p.clone());
        }
    }
    let mut rest: Vec<String> = names.iter().filter(|n| !out.contains(n)).cloned().collect();
    if meta.category_sort {
        rest.sort_by_key(|n| n.to_lowercase());
    }
    out.extend(rest);
    if let (Some(all), Some(lc)) = (&meta.all_category, &meta.listeners_category) {
        if let Some(i) = out.iter().position(|n| n == all) {
            out.insert(i + 1, lc.clone());
        }
    }
    out
}

/// Ask again when the provider's slots are still held by the categories just left. Other refusals are returned as they are.
fn call_asking_again(host: &PluginHost, call: &Call, cancel: &CancelToken) -> st_core::CallResult<CallData> {
    let mut tries = 0u32;
    loop {
        let r = host.call(call);
        let busy = r.status == Status::Timeout
            && (r.message == st_host::messages::STILL_RUNNING
                || (call.background && r.message == st_host::messages::BACKGROUND_ALREADY));
        if !busy || tries >= BUSY_RETRIES || cancel.is_cancelled() || !host.is_enabled(&call.cid) {
            return r;
        }
        tries += 1;
        for _ in 0..10 {
            if cancel.is_cancelled() {
                return r;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn n(x: usize) -> String {
    thousands(x as u64)
}

/// The status line when there is no audio engine.
fn no_engine_text(why: &str) -> String {
    format!("No audio engine \u{2014} {}", if why.is_empty() { "libmpv not found" } else { why })
}

impl Controller {
    pub fn new(d: Deps) -> Controller {
        Self::with_history(d, false)
    }

    /// `deferred`: the saved song history is read in the background, as the application opens a data folder (public so
    /// the tests can open one the same way).
    #[doc(hidden)]
    pub fn with_history(d: Deps, deferred: bool) -> Controller {
        let (tx, rx) = sync_channel(RESULT_QUEUE);
        let (resolve_tx, resolve_rx) = sync_channel(4);
        let io_threads = d.settings.get_int("io_threads", 4).clamp(1, 32) as usize;
        let volume = d.settings.get_int("volume", 70).clamp(0, 100) as u8;
        let normalize = d.settings.get_bool("normalize", false);
        d.player.set_volume(volume as i32);
        d.player.set_normalize(normalize);
        let visualization = d.settings.get_str("visualization", "vu");
        // the engine starts on its own thread: while it does there is no label and no complaint, only a failure shows
        let engine = d.player.snapshot().state;
        let engine_starting = engine == EngineState::Starting;
        let no_engine = (engine == EngineState::Failed).then(|| d.player.error());
        let view = View {
            services: Vec::new(),
            current_service: None,
            categories: Vec::new(),
            categories_loading: false,
            current_category: None,
            rows: Arc::new(Vec::new()),
            rows_rev: 0,
            loading: false,
            notice: String::new(),
            can_retry: false,
            can_cancel: false,
            reload_all: false,
            status: StatusLine::default(),
            search_text: String::new(),
            search_scope: SearchScope::ThisSource,
            playing: None,
            player_text: "Stopped".into(),
            stream_info: String::new(),
            volume,
            muted: false,
            normalize,
            no_engine: no_engine.clone(),
            levels: None,
            visualization,
            extra_columns: Vec::new(),
            notice_tip: String::new(),
            rows_append_base: 0,
            sort_epoch: 0,
            default_sort: None,
            rows_append_rev: u64::MAX,
            row_patch: Vec::new(),
            live_titles: HashMap::new(),
            in_search: false,
            select_after_drop: None,
        };
        let songs_saver = crate::songlog::Saver::new(d.files.root());
        let mut c = Controller {
            d,
            tx,
            rx,
            resolve_tx,
            resolve_rx,
            work: Pool::new("work", 8),
            playback: Pool::new("playback", 2),
            song_lookups: Pool::new("song-hunt", SONG_HUNT_WORKERS),
            cache: Pool::new("cache", 1),
            io: Pool::new("io", io_threads),
            mem: MemCache::new(),
            cat_mem: HashMap::new(),
            svc_gen: 0,
            view_gen: 0,
            resolve_cancel: CancelToken::new(),
            job_seq: 0,
            load: None,
            listeners_job: None,
            retain_buf: Vec::new(),
            live_buf: Vec::new(),
            pump_rows_rev: 0,
            last_pump_rows: 0,
            pages_applied: 0,
            pages_dropped: 0,
            nav: Vec::new(),
            nav_pos: 0,
            nav_target: None,
            want_category: None,
            pb: playback::Playback::new(engine_starting),
            last_np: String::new(),
            song_history: crate::songlog::SongHistory::default(),
            song_rev: 0,
            history_loading: false,
            discard_loaded_history: false,
            history_unread: false,
            history_retry_secs: 0,
            songs_saver,
            meter_on: false,
            status_expires: None,
            all: None,
            bg: HashMap::new(),
            ra: None,
            ra_index: None,
            http: None,
            fav_songs: HashMap::new(),
            hunt: SongHunt::default(),
            epochs: HashMap::new(),
            cache_gen: 0,
            bg_secs: 0,
            window_shown: true,
            refresh_due: false,
            refresh_at: None,
            cat_cancel: CancelToken::new(),
            disk_cancel: CancelToken::new(),
            data_msg: String::new(),
            data_busy: false,
            cache_clearing: false,
            transfer_pending: 0,
            data_rev: 0,
            batch_pending: false,
            notice_hold: None,
            startup_notes: Vec::new(),
            presence: None,
            presence_throttle: Throttle::new(),
            presence_connector: None,
            notifications: Vec::new(),
            last_notified: String::new(),
            view,
        };
        c.refresh_services();
        if !deferred || !c.load_history_in_background() {
            let loaded = crate::songlog::load(c.d.files.root());
            c.history_unread = loaded.unread;
            c.startup_notes.extend(loaded.note);
            c.song_history = crate::songlog::SongHistory::from_oldest_first(loaded.entries);
        }
        if let Some(e) = no_engine {
            c.set_status(&no_engine_text(&e), false, None);
        }
        c
    }

    /// The first screen: Favorites, its first category, with the loading text until the list arrives (plan 4.1).
    pub fn start(&mut self) {
        self.select_service(FAVORITES);
        self.view.notice = "Loading Favorites\u{2026}".into();
        self.set_status("Loading Favorites\u{2026}", false, None);
    }

    /// Register Favorites and Local over the stores (tests add their own providers after this).
    pub fn register_builtin_lists(host: &PluginHost, bookmarks: &Bookmarks, local: &LocalStations) -> Result<(), String> {
        host.register(Arc::new(BookmarksProvider(bookmarks.clone())), false)?;
        host.register(Arc::new(LocalProvider(local.clone())), false)
    }

    /// Register Favorites and Local over the stores, then the twelve providers.
    pub fn register_builtin(host: &PluginHost, bookmarks: &Bookmarks, local: &LocalStations) -> Result<(), String> {
        host.register(Arc::new(BookmarksProvider(bookmarks.clone())), false)?;
        host.register(Arc::new(LocalProvider(local.clone())), false)?;
        st_providers::registry::register_all(host)
    }

    /// Build the host the application uses: options from the settings, `plugin_state` persisted back.
    pub fn make_host(settings: &Settings, secrets: &Secrets, http: Arc<HttpService>) -> PluginHost {
        let opts = Arc::new(SettingsOptions { settings: settings.clone(), secrets: secrets.clone() });
        let s2 = settings.clone();
        let mut host = PluginHost::new(
            http,
            opts,
            Arc::new(move |m: &HashMap<String, PluginState>| {
                let mut obj = serde_json::Map::new();
                for (k, v) in m {
                    let mut e = serde_json::Map::new();
                    if let Some(b) = v.enabled {
                        e.insert("enabled".into(), Value::Bool(b));
                    }
                    if let Some(b) = v.visible {
                        e.insert("visible".into(), Value::Bool(b));
                    }
                    obj.insert(k.clone(), Value::Object(e));
                }
                let _ = s2.set("plugin_state", Value::Object(obj));
            }),
        );
        let sec = secrets.clone();
        host.set_secret_source(Arc::new(move || sec.redaction_values()));
        let saved = settings.get("plugin_state", &Value::Object(Default::default()));
        let mut state = HashMap::new();
        if let Value::Object(m) = saved {
            for (k, v) in m {
                if let Value::Object(o) = v {
                    state.insert(
                        k,
                        PluginState { enabled: o.get("enabled").and_then(Value::as_bool), visible: o.get("visible").and_then(Value::as_bool) },
                    );
                }
            }
        }
        host.load_state(state);
        host
    }

    // ------------------------------------------------------------------ status and services

    pub fn set_status(&mut self, text: &str, error: bool, secs: Option<u64>) {
        self.set_status_for(text, error, secs.map(Duration::from_secs));
    }

    pub fn set_status_for(&mut self, text: &str, error: bool, keep: Option<Duration>) {
        self.view.status = StatusLine { text: text.to_string(), error, seq: self.view.status.seq + 1 };
        self.status_expires = keep.map(|d| Instant::now() + d);
    }

    fn redact(&self, text: &str) -> String {
        redact_text(text, &self.d.settings.secret_values())
    }

    /// Rebuild the sidebar: Favorites, Local, then the enabled providers by lower-cased title.
    pub fn refresh_services(&mut self) {
        let host = &self.d.host;
        let mut list: Vec<ServiceEntry> = Vec::new();
        for id in [FAVORITES, LOCAL] {
            if let Some(m) = host.meta(id) {
                list.push(ServiceEntry { id: id.into(), title: m.title, icon: m.icon_emoji, status: host.status(id) });
            }
        }
        let mut others: Vec<ServiceEntry> = host
            .ids()
            .into_iter()
            .filter(|id| id != FAVORITES && id != LOCAL)
            .filter(|id| host.is_enabled(id) && host.is_visible(id))
            .filter_map(|id| host.meta(&id).map(|m| ServiceEntry { id: id.clone(), title: m.title, icon: m.icon_emoji, status: host.status(&id) }))
            .collect();
        others.sort_by_key(|e| e.title.to_lowercase());
        list.extend(others);
        self.view.services = list;
    }

    /// The user showed, hid, enabled or disabled a service: rebuild the sidebar, and when the service on screen left
    /// it, open the first one (as the original does).
    pub fn services_changed(&mut self) {
        self.refresh_services();
        let gone = self.view.current_service.as_ref().is_some_and(|cur| !self.view.services.iter().any(|s| s.id == *cur));
        if let Some(first) = self.view.services.first().map(|s| s.id.clone()).filter(|_| gone) {
            self.select_service(&first);
        }
    }

    fn meta(&self, cid: &str) -> Option<ProviderMeta> {
        self.d.host.meta(cid)
    }

    fn title_of(&self, cid: &str) -> String {
        self.meta(cid).map(|m| m.title).unwrap_or_else(|| cid.to_string())
    }

    pub fn deps(&self) -> &Deps {
        &self.d
    }

    // ------------------------------------------------------------------ the songs of the favorites

    /// The stream lookup needs the HTTP service the providers use.
    pub fn set_http(&mut self, http: Arc<HttpService>) {
        self.http = Some(http);
    }

    /// Put the songs found so far into Favorites rows.
    fn overlay_songs(&self, rows: &mut [Row]) {
        if self.fav_songs.is_empty() {
            return;
        }
        for r in rows.iter_mut() {
            if let Some(song) = self.fav_songs.get(&r.url) {
                r.playing = song.clone();
            }
        }
    }

    /// F5 in Favorites (an option in Options, General; on by default): ask the stream of each listed favorite which song it is
    /// announcing now. Only streams that carry titles in the stream (ICY) can answer; the rest keep their column empty.
    fn start_song_hunt(&mut self) {
        self.hunt.wanted = false;
        self.hunt.cancel.cancel();
        self.song_lookups.discard_pending();
        self.hunt.cancel = CancelToken::new();
        self.hunt.round += 1;
        let Some(http) = self.http.clone() else { return };
        let mut seen: HashSet<String> = HashSet::new();
        let urls: Vec<String> = self.view.rows.iter().filter(|r| r.url.starts_with("http") && seen.insert(r.url.clone())).take(SONG_HUNT_MAX).map(|r| r.url.clone()).collect();
        if urls.is_empty() {
            return;
        }
        let round = self.hunt.round;
        self.hunt.total = urls.len();
        self.hunt.answered = 0;
        self.hunt.found = 0;
        self.hunt.new_titles.clear();
        // a few threads of their own at a low priority take the addresses one by one: three at a time, two while music
        // plays; a newer round (or the end of the list) makes them stop
        let queue = Arc::new(std::sync::Mutex::new(urls.into_iter().collect::<VecDeque<String>>()));
        let workers = (if self.view.playing.is_some() { SONG_HUNT_WORKERS - 1 } else { SONG_HUNT_WORKERS }).min(self.hunt.total);
        self.song_lookups.set_max_threads(workers);
        let mut started = 0;
        for _ in 0..workers {
            let (tx, http, queue, cancel) = (self.tx.clone(), http.clone(), queue.clone(), self.hunt.cancel.clone());
            let job = move || {
                st_net::prio::lower_current_thread();
                while !cancel.is_cancelled() {
                    let Some(url) = queue.lock().ok().and_then(|mut q| q.pop_front()) else { break };
                    let title = crate::songs::stream_title_cancellable(&http, &url, Some(&cancel));
                    if cancel.is_cancelled() {
                        break;
                    }
                    let _ = tx.send(Event::SongFound { round, url, title });
                }
            };
            if self.song_lookups.submit(0, job).is_ok() {
                started += 1;
            }
        }
        if started == 0 {
            self.hunt.total = 0;
            return;
        }
        self.hunt_status();
    }

    fn hunt_status(&mut self) {
        if self.view.current_service.as_deref() != Some(FAVORITES) {
            return;
        }
        let h = &self.hunt;
        let text = if h.answered >= h.total {
            format!("Playing songs: {} of {} favorites announce a song now", n(h.found), n(h.total))
        } else {
            format!("Looking up what the favorites are playing\u{2026} {} of {}", n(h.answered), n(h.total))
        };
        let done = h.answered >= h.total;
        self.set_status(&text, false, if done { Some(10) } else { None });
    }

    fn on_song_found(&mut self, round: u64, url: String, title: Option<String>) {
        if round != self.hunt.round {
            return;
        }
        self.hunt.answered += 1;
        if let Some(t) = title.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) {
            self.hunt.found += 1;
            self.hunt.new_titles.push((url.clone(), t.clone()));
            self.fav_songs.insert(url, t);
        }
        let finished = self.hunt.answered >= self.hunt.total;
        if finished || self.hunt.answered % 10 == 0 {
            let patches = std::mem::take(&mut self.hunt.new_titles);
            if self.view.current_service.as_deref() == Some(FAVORITES) {
                self.patch_rows_playing(&patches);
            }
        }
        if finished || self.hunt.answered % 5 == 0 {
            self.hunt_status();
        }
    }

    /// Save the song history in the background: the saver is handed the shared list and writes only the newest version.
    /// If the background queue is full the version waits and `tick_1s` queues the job again; nothing is written here
    /// (quitting saves it directly, see `shutdown`).
    fn save_songs(&self) {
        if !self.history_loading && !self.history_unread {
            self.songs_saver.submit(&self.cache, self.song_history.snapshot(), self.song_rev);
        }
    }

    /// Read the saved history on the cache pool; false when the job could not be queued.
    fn load_history_in_background(&mut self) -> bool {
        let path = self.d.files.root().to_path_buf();
        let tx = self.tx.clone();
        self.history_loading = self.cache.submit(0, move || {
            let _ = tx.send(Event::SongsLoaded(crate::songlog::load(&path)));
        }).is_ok();
        self.history_loading
    }

    /// Put a loaded history under the songs heard since the start, and save the two together when there are any.
    fn take_history(&mut self, loaded: crate::songlog::Loaded) {
        self.history_loading = false;
        // a failed retry says nothing new
        if !(loaded.unread && self.history_unread) {
            self.startup_notes.extend(loaded.note);
        }
        self.history_unread = loaded.unread;
        if loaded.unread {
            return;
        }
        let dirty = self.song_rev != 0;
        if !std::mem::take(&mut self.discard_loaded_history) {
            let mut rows = loaded.entries;
            let new = self.song_history.snapshot();
            let first_is_repeat = rows.last().zip(new.first()).is_some_and(|(a, b)| a.song == b.song && a.station == b.station);
            rows.extend(new.iter().skip(usize::from(first_is_repeat)).map(|e| crate::songlog::SongEntry::clone(e)));
            self.song_history = crate::songlog::SongHistory::from_oldest_first(rows);
        }
        self.song_rev += 1;
        if dirty {
            self.save_songs();
        }
    }

    /// Forget every song.
    pub fn clear_song_history(&mut self) {
        self.discard_loaded_history = self.history_loading || self.history_unread;
        self.song_history.clear();
        self.song_rev += 1;
        self.save_songs();
    }

    /// Forget one entry.
    pub fn remove_song(&mut self, at: i64, song: &str, station: &str) {
        if self.song_history.remove(at, song, station) {
            self.song_rev += 1;
            self.save_songs();
        }
    }

    /// Forget several entries, each named by its time, song and station: one change and one save.
    pub fn remove_songs(&mut self, keys: &[(i64, String, String)]) {
        if self.song_history.remove_all(keys) > 0 {
            self.song_rev += 1;
            self.save_songs();
        }
    }

    fn save_categories(&self, cid: String, names: Vec<String>) {
        let (disk, files) = (self.d.disk.clone(), self.d.files.clone());
        let revision = disk.revision();
        let _ = self.cache.submit(1, move || {
            let saved = disk.save_at(&cid, CATEGORIES_KEY, &Payload::Categories(names), revision);
            note_cache_save(&files, &cid, saved);
        });
    }

    fn save_station_rows(&self, cid: String, cat: String, rows: Arc<Vec<Row>>) {
        let (disk, files) = (self.d.disk.clone(), self.d.files.clone());
        let revision = disk.revision();
        let _ = self.cache.submit(1, move || {
            let saved = disk.save_rows_at(&cid, &cat, &rows, revision);
            note_cache_save(&files, &cid, saved);
        });
    }

    /// Options: Clear station cache. Memory snapshots go and running background refreshes are discarded at once; the
    /// files are removed on the cache pool, ahead of reads queued later, and the open list is then loaded afresh.
    pub fn clear_station_cache(&mut self) {
        if self.cache_clearing {
            return;
        }
        self.cache_gen += 1;
        for (_, j) in self.bg.drain() {
            j.cancel.cancel();
        }
        self.mem.clear();
        self.cat_mem.clear();
        let (disk, tx) = (self.d.disk.clone(), self.tx.clone());
        let queued = self.cache.submit(0, move || {
            let _ = tx.send(Event::CacheCleared(disk.clear_disk()));
        });
        self.cache_clearing = queued.is_ok();
        self.data_msg = match queued {
            Ok(()) => "Clearing station cache\u{2026}".into(),
            Err(full) => full.into(),
        };
    }

    fn on_cache_cleared(&mut self, files: usize) {
        self.cache_clearing = false;
        self.data_msg = format!("Cleared {} station-cache file(s).", n(files));
        // what is on screen came from what was just removed
        self.mem.clear();
        self.cat_mem.clear();
        self.reload();
    }

    // ------------------------------------------------------------------ event handling

    /// Apply finished background work, at most `ROW_BUDGET` rows or `PUMP_BUDGET` of time per call (the rest waits in
    /// order for the next one); true when anything on screen changed.
    pub fn pump(&mut self) -> bool {
        self.run_due_refresh();
        let mut changed = self.sync_engine();
        changed |= self.sync_play_start();
        while let Ok(event) = self.resolve_rx.try_recv() {
            if !self.stale_event(&event) {
                self.handle(event);
                changed = true;
            }
        }
        if let Some(t) = self.status_expires {
            if Instant::now() >= t {
                self.status_expires = None;
                self.view.status = StatusLine { text: String::new(), error: false, seq: self.view.status.seq + 1 };
                changed = true;
            }
        }
        // a long queue (a big directory arrives as many slices) is applied in steps: what is left waits for the next tick
        self.pump_rows_rev = self.view.rows_rev;
        let (started, mut rows_done) = (Instant::now(), 0usize);
        while let Ok(ev) = self.rx.try_recv() {
            if self.stale_event(&ev) {
                self.pages_dropped += u64::from(matches!(ev, Event::Page { .. }));
                if started.elapsed() >= PUMP_BUDGET {
                    break;
                }
                continue;
            }
            changed = true;
            rows_done += self.weight(&ev);
            self.handle(ev);
            if rows_done >= ROW_BUDGET || started.elapsed() >= PUMP_BUDGET {
                break;
            }
        }
        self.last_pump_rows = rows_done;
        if self.load.as_ref().is_some_and(|load| !load.retain) {
            let published = self.view.rows.len();
            let growth = self.live_buf.len().saturating_sub(published);
            if growth > 0 && (published == 0 || growth >= (published / 8).max(1000)) {
                self.publish_foreground(false);
                changed = true;
            }
        }
        if self.all.as_ref().is_some_and(|a| {
            let published = self.view.rows.len();
            a.rows.len() > published
                && (published == 0 || a.pending.is_empty() || a.rows.len() - published >= (published / 8).max(1000)
                    || a.last_publish.elapsed() >= all_publish_stale(published))
        }) {
            self.publish_all_rows();
            changed = true;
        } else if let Some(search) = self.all.as_mut().filter(|search| search.pending.is_empty()) {
            search.rows = Vec::new();
        }
        if let Some((text, until)) = self.notice_hold.clone() {
            if Instant::now() >= until {
                self.notice_hold = None;
                if self.view.notice == text {
                    self.view.notice.clear();
                    changed = true;
                }
            } else if self.view.notice != text {
                self.view.notice = text;
                changed = true;
            }
        }
        if self.notice_hold.is_none() && self.next_startup_note() {
            changed = true;
        }
        // the meter reads the adapter's cached snapshot, only while a visualisation is on and a stream plays
        let want = self.window_shown && self.view.playing.is_some() && self.view.visualization != "off";
        if want != self.meter_on {
            self.meter_on = want;
            self.d.player.set_meter(want);
            if !want {
                self.view.levels = None;
                changed = true;
            }
        }
        if want {
            let lv = self.d.player.snapshot().levels;
            // not a change of the view: only the visualiser draws a level, and it reads this at every tick
            self.view.levels = lv;
        }
        changed
    }

    fn stale_event(&self, event: &Event) -> bool {
        match event {
            Event::Page { token, .. } => !self.load.as_ref().is_some_and(|load| load.token == *token),
            Event::ListenerRows { token, .. } => self.listeners_job != Some(*token),
            Event::RowsDisk { token, .. } => token.svc != self.svc_gen || token.view != self.view_gen,
            Event::CatsDisk { svc, .. } | Event::Cats { svc, .. } => *svc != self.svc_gen,
            Event::AllPage { view, .. } => *view != self.view_gen || self.all.as_ref().is_none_or(|a| a.cancel.is_cancelled()),
            Event::Resolved { lookup, .. } => *lookup != self.pb.lookup_gen,
            Event::SongFound { round, .. } => *round != self.hunt.round,
            _ => false,
        }
    }

    /// What applying a message costs the window, in rows; a page of a load that is no longer the open one is dropped
    /// at once and counts as one, as does everything that is not a list.
    fn weight(&self, ev: &Event) -> usize {
        match ev {
            Event::Page { token, rows, .. } if self.load.as_ref().is_some_and(|l| l.token.job == token.job) => rows.len().max(1),
            Event::RowsDisk { hit: Some((rows, _, _)), .. } | Event::ListenerRows { rows, .. } | Event::AllUnion { rows, .. } => rows.len().max(1),
            Event::AllPage { rows, .. } => rows.len().max(1),
            Event::BgDone { rows, .. } => rows.len().max(1),
            _ => 1,
        }
    }

    fn handle(&mut self, ev: Event) {
        match ev {
            Event::CatsDisk { cgen, svc, cid, hit } => {
                if svc != self.svc_gen {
                    return;
                }
                match hit.filter(|_| self.cache_gen == cgen) {
                    Some((names, age)) => {
                        let stamp = Stamp::aged(age);
                        let arc = Arc::new(names);
                        self.cat_mem.insert(cid.clone(), (arc.clone(), stamp));
                        self.show_categories(&cid, &arc);
                        self.ensure_category();
                        if !stamp.is_fresh() {
                            self.spawn_categories(svc, &cid, false);
                        }
                    }
                    None => self.spawn_categories(svc, &cid, false),
                }
            }
            Event::Cats { cgen, svc, cid, result, fresh } => {
                self.refresh_services();
                if svc != self.svc_gen {
                    return;
                }
                match (&result.data, result.ok()) {
                    (Some(CallData::Categories(names)), true) if !names.is_empty() => {
                        let names = names.clone();
                        if cgen == self.cache_gen {
                            self.cat_mem.insert(cid.clone(), (Arc::new(names.clone()), Stamp::At(Instant::now())));
                            if cid != FAVORITES && cid != LOCAL {
                                self.save_categories(cid.clone(), names.clone());
                            }
                        }
                        if self.view.categories != arrange_categories(&self.meta(&cid).unwrap_or_else(|| ProviderMeta::new(&cid, &cid)), &names) || fresh {
                            self.show_categories(&cid, &names);
                        }
                        // a service opens on its first category; a refreshed list that dropped the selection does too
                        self.ensure_category();
                    }
                    _ => {
                        // a failed list must not keep a Back or Forward aimed at it
                        self.nav_target = None;
                        self.want_category = None;
                        self.view.categories_loading = false;
                        self.categories_failed(&cid, &result.message);
                    }
                }
            }
            Event::RowsDisk { token, cid, cat, hit } => {
                if token.svc != self.svc_gen || token.view != self.view_gen {
                    return;
                }
                match hit.filter(|_| token.cgen == self.cache_gen) {
                    Some((rows, age, cost)) => {
                        let stamp = Stamp::aged(age);
                        let arc = Arc::new(rows);
                        self.mem.put_prepared(&cid, &cat, arc.clone(), stamp, cost);
                        self.view.rows = arc.clone();
                        self.view.rows_rev += 1;
                        self.view.loading = false;
                        self.view.notice.clear();
                        self.set_status(&format!("Loaded {} saved stations", n(arc.len())), false, None);
                        self.after_cached_rows(&cid, &cat, stamp, "Loaded {n} saved stations".into());
                    }
                    None => self.start_load(&cid, &cat, None, false, true),
                }
            }
            Event::AllUnion { token, base, rows, said } => {
                // only over the very list it was made from: a refresh or another view since then wins
                if token.svc == self.svc_gen && token.view == self.view_gen && Arc::ptr_eq(&self.view.rows, &base) {
                    let count = n(rows.len());
                    self.view.rows = Arc::new(rows);
                    self.view.rows_rev += 1;
                    self.set_status(&said.replace("{n}", &count), false, None);
                }
            }
            Event::ListenerRows { token: _, rows } => {
                let count = rows.len();
                self.listeners_job = None;
                self.view.loading = false;
                self.view.can_cancel = false;
                self.view.rows = Arc::new(rows);
                self.view.rows_rev += 1;
                self.view.notice.clear();
                self.set_status(&format!("{} stations with listeners", n(count)), false, None);
            }
            Event::Page { token, cid, rows, cost, status, message, errors, complete, last, retrying } => {
                self.pages_applied += 1;
                self.on_page(token, cid, rows, cost, status, message, errors, complete, last, retrying);
                if self.ra.is_some() && last {
                    // the open list is loaded: its feed's other lists may go now, and a run that has nothing left
                    // ends here, so its summary is the last word
                    self.pump_reload_all();
                }
            }
            Event::Transfer(kind, done) => self.on_transfer(kind, done),
            Event::ReloadIndex { id, current, pairs } => {
                if self.ra_index == Some(id) {
                    self.ra_index = None;
                    self.start_reload_all(id, current, pairs);
                }
            }
            Event::AllPage { view, cid, rows, status, message, errors, complete, last } => self.on_all_page(view, cid, rows, status, message, errors, complete, last),
            Event::BgDone { job, run, cid, cat, epoch, cgen, cats, rows, prepared, complete, error } => self.on_bg_done(job, run, cid, cat, epoch, cgen, cats, rows, prepared, complete, error),
            Event::SongFound { round, url, title } => self.on_song_found(round, url, title),
            Event::SongsLoaded(loaded) => self.take_history(loaded),
            Event::CacheCleared(files) => self.on_cache_cleared(files),
            Event::Resolved { lookup, row, result } => {
                if lookup == self.pb.lookup_gen {
                    self.on_resolved(row, result);
                }
            }
        }
    }

    // ------------------------------------------------------------------ presence and notifications

    /// Tests supply their own connection to a stand-in peer.
    pub fn set_presence_connector(&mut self, f: Arc<dyn Fn() -> presence::Connector + Send + Sync>) {
        self.presence_connector = Some(f);
    }

    /// Follow the `discord_rpc` setting: build the presence when it is on, close it when it is off.
    fn sync_presence(&mut self, announce: bool) {
        let on = self.d.settings.get_bool("discord_rpc", false);
        match (on, self.presence.is_some()) {
            (true, false) => {
                let conn = match &self.presence_connector {
                    Some(f) => f(),
                    None => presence::system_connector(),
                };
                self.presence = Some(Presence::new(presence::APP_ID, conn));
                // turning it on while something plays shows it at once
                if let Some(p) = self.view.playing.clone().filter(|_| announce) {
                    let details = if p.row.playing.is_empty() { p.row.title.clone() } else { p.row.playing.clone() };
                    self.queue_presence(PresenceAction::Update { details, state: p.row.title.clone(), reset: true });
                }
            }
            (false, true) => {
                if let Some(d) = self.presence.take() {
                    d.close();
                }
                self.presence_throttle.drop_pending();
            }
            _ => {}
        }
    }

    fn queue_presence(&mut self, action: PresenceAction) {
        if self.presence.is_none() {
            self.presence_throttle.drop_pending();
            return;
        }
        if let Some(a) = self.presence_throttle.queue(action, Instant::now()) {
            self.write_presence(a);
        }
    }

    fn write_presence(&self, a: PresenceAction) {
        if let Some(d) = &self.presence {
            match a {
                PresenceAction::Update { details, state, reset } => d.update(&details, &state, reset),
                PresenceAction::Clear => d.clear(),
            }
        }
    }

    fn presence_tick(&mut self) {
        self.sync_presence(true);
        if let Some(a) = self.presence_throttle.due(Instant::now()) {
            self.write_presence(a);
        }
    }

    fn notify(&mut self, title: &str, message: &str) {
        if self.d.settings.get_bool("notifications", true) && !title.is_empty() {
            self.notifications.push((title.to_string(), message.to_string()));
            if self.notifications.len() > 8 {
                self.notifications.remove(0);
            }
        }
    }

    /// The window shows these as OS pop-ups (5 s) and empties the list.
    pub fn take_notifications(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.notifications)
    }

    /// The track title the station announced last (empty before the first one); meaningful while something plays.
    pub fn track_title(&self) -> &str {
        &self.last_np
    }

    /// `track_title` as it may be shown outside the window: with any credential in it hidden.
    pub fn shown_track_title(&self) -> String {
        self.redact(&self.last_np)
    }

    pub fn set_visualization(&mut self, mode: &str) {
        self.view.visualization = mode.to_string();
        let _ = self.d.settings.set("visualization", Value::String(mode.to_string()));
    }

    /// Options: Icon fetch threads. The io pool is resized at once.
    pub fn set_io_threads(&mut self, n: usize) {
        self.io.set_max_threads(n);
    }

    /// Options, Cache & Data tab: how many seconds of a station are collected before it starts playing (0 = at once).
    pub fn set_buffer_secs(&mut self, secs: u32) {
        let secs = secs.min(st_player::MAX_BUFFER_SECS);
        let _ = self.d.settings.set("stream_preroll_secs", Value::Number(secs.into()));
        self.d.player.set_buffer_secs(secs);
    }

    pub fn set_volume(&mut self, v: i32) {
        let v = v.clamp(0, 100);
        let was = self.view.muted;
        self.view.volume = v as u8;
        self.d.player.set_volume(v);
        if was {
            self.view.muted = false;
            self.d.player.set_muted(false);
            self.set_status(&format!("Volume {v}%"), false, Some(2));
        }
        let _ = self.d.settings.set("volume", Value::Number(v.into()));
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn restore_player_settings(&mut self) -> u8 {
        let s = &self.d.settings;
        let volume = s.get_int("volume", 70).clamp(0, 100) as u8;
        let normalize = s.get_bool("normalize", false);
        self.view.volume = volume;
        self.view.normalize = normalize;
        self.view.visualization = s.get_str("visualization", "vu");
        self.d.player.set_volume(volume as i32);
        self.d.player.set_normalize(normalize);
        volume
    }

    /// Mute or restore the sound. The saved volume is left as it is, and the choice is not saved.
    pub fn set_muted(&mut self, on: bool) {
        self.view.muted = on;
        self.d.player.set_muted(on);
        let back = format!("Volume {}%", self.view.volume);
        self.set_status(if on { "Muted" } else { &back }, false, Some(2));
    }

    pub fn toggle_mute(&mut self) {
        self.set_muted(!self.view.muted);
    }

    pub fn set_normalize(&mut self, on: bool) {
        self.view.normalize = on;
        self.d.player.set_normalize(on);
        let _ = self.d.settings.set("normalize", Value::Bool(on));
        self.set_status(if on { "Loudness normalization on" } else { "Loudness normalization off" }, false, Some(3));
    }

    /// The 1 s status poll: playback text, the end-of-stream check and the writer's error list.
    pub fn tick_1s(&mut self) {
        self.sync_engine();
        self.sync_play_start();
        self.bg_secs += 1;
        if self.ra.is_some() {
            self.pump_reload_all();
        }
        if self.bg_secs >= BACKGROUND_REFRESH_SECS {
            self.bg_secs = 0;
            if self.window_shown {
                self.refresh_due = false;
                self.refresh_at = None;
                self.background_refresh();
            } else {
                self.refresh_due = true;
            }
        }
        self.run_due_refresh();
        self.poll_playback();
        self.presence_tick();
        if self.history_unread && !self.history_loading {
            self.history_retry_secs += 1;
            if self.history_retry_secs >= HISTORY_RETRY_SECS {
                self.history_retry_secs = 0;
                self.load_history_in_background();
            }
        }
        // a credential copy leaves settings.json once the secret store's file is on disk
        let _ = self.d.settings.finish_moves();
        // a song history version the full background queue refused earlier
        self.songs_saver.retry(&self.cache);
        let mut errs = self.d.files.drain_errors();
        errs.extend(self.songs_saver.take_error());
        if !errs.is_empty() {
            let m = self.redact(&errs.join("; "));
            self.set_status(&format!("\u{26a0} Data could not be saved: {m}"), true, None);
        }
    }

    /// Publish live text separately so a song change never copies the catalog.
    fn patch_rows_playing(&mut self, patches: &[(String, String)]) {
        for (url, text) in patches {
            if self.view.live_titles.get(url) == Some(text) {
                continue;
            }
            self.view.live_titles.insert(url.clone(), text.clone());
            match self.view.row_patch.iter_mut().find(|(u, _)| u == url) {
                Some(entry) => entry.1 = text.clone(),
                None => self.view.row_patch.push((url.clone(), text.clone())),
            }
        }
    }

    // ------------------------------------------------------------------ favorites, local

    /// Rebuild a bookmark list on screen, with the songs F5 found.
    pub(super) fn show_bookmarks(&mut self, cat: &str) {
        let mut rows = self.d.bookmarks.list(cat, None);
        self.overlay_songs(&mut rows);
        self.view.rows = Arc::new(rows);
        self.view.rows_rev += 1;
    }

    /// Fresh rows say what is playing now: titles laid over the old ones go, except the playing station's.
    fn drop_old_titles(&mut self) {
        let keep = self.view.playing.as_ref().map(|p| p.row.url.clone());
        self.view.live_titles.retain(|url, _| Some(url) == keep.as_ref());
        self.view.row_patch.retain(|(url, _)| Some(url) == keep.as_ref());
    }

    pub fn is_favorite(&self, url: &str) -> bool {
        self.d.bookmarks.is_favorite(url)
    }

    pub fn toggle_favorite(&mut self, row: &Row) {
        let mut r = row.clone();
        if r.source.is_none() {
            r.source = Some(self.source_of(row)).filter(|s| st_core::security::valid_id(s));
        }
        match self.d.bookmarks.toggle(&r) {
            Ok(now) => {
                // search results stay: only the Favorites list itself loses the row
                let in_favs = !self.view.in_search && self.view.current_service.as_deref() == Some(FAVORITES) && self.view.current_category.as_deref() == Some("Favorites");
                if !now && in_favs {
                    if !self.drop_row_in_place(&row.url) {
                        self.show_bookmarks("Favorites");
                    }
                    self.set_status(&format!("Removed from Favorites: {}", row.title), false, Some(3));
                } else if now {
                    self.set_status(&format!("Favorited {}", row.title), false, Some(3));
                } else {
                    self.set_status(&format!("Unfavorited {}", row.title), false, Some(3));
                }
            }
            Err(e) => {
                let m = self.redact(&e.to_string());
                self.set_status(&format!("\u{26a0} {m}"), true, None);
            }
        }
    }

    /// Messages the stores collected when they kept a data file they could not load (a newer format, an original-app
    /// file): each is shown once, naming the file, one after another, in the notice and the status bar. The notice is held
    /// like `hold_notice`, so the Favorites load that follows the first screen does not replace it.
    pub fn show_startup_notes(&mut self, notes: Vec<String>) {
        self.startup_notes.splice(0..0, notes);
        self.next_startup_note();
    }

    /// Show the next waiting start-up message; false when there is none.
    fn next_startup_note(&mut self) -> bool {
        if self.startup_notes.is_empty() {
            return false;
        }
        let text = format!("\u{26a0} {}", self.startup_notes.remove(0));
        self.view.notice = text.clone();
        self.notice_hold = Some((text.clone(), Instant::now() + STARTUP_NOTE_HOLD));
        self.set_status_for(&text, true, Some(STARTUP_NOTE_HOLD));
        true
    }

    /// Show `text` in the notice for 5 s whatever the list loads write meanwhile (plan 13.1 #33).
    pub(crate) fn hold_notice(&mut self, text: &str) {
        self.view.notice = text.to_string();
        self.notice_hold = Some((text.to_string(), Instant::now() + Duration::from_secs(5)));
        self.set_status(text, false, Some(5));
    }

    /// After a Local add: the Local service is selected (its list is re-filled when it already is) and the result stays.
    pub(crate) fn show_local_after_add(&mut self, text: &str) {
        if self.view.current_service.as_deref() == Some(LOCAL) {
            self.select_category("My Stations");
        } else {
            self.select_service(LOCAL);
        }
        self.hold_notice(text);
    }

    pub fn add_local(&mut self, title: &str, url: &str) -> Result<(), String> {
        let url = url.trim();
        let mut row = Row::make(title.trim(), url);
        row.listformat = "pls".into();
        if row.title.is_empty() {
            row.title = redact_url(url);
        }
        let saved = self.d.local.add(&row).map_err(|e| self.redact(&e.to_string()))?;
        self.show_local_after_add(&format!("Saved {} to Local", saved.title));
        Ok(())
    }

    pub fn remove_local(&mut self, url: &str) {
        let title = self.d.local.rows().iter().find(|r| r.url == url).map(|r| r.title.clone()).unwrap_or_default();
        if let Err(e) = self.d.local.remove(url) {
            let m = self.redact(&e.to_string());
            self.set_status(&format!("\u{26a0} {m}"), true, None);
            return;
        }
        let msg = format!("Removed from Local: {title}");
        if self.view.current_service.as_deref() == Some(LOCAL) && self.drop_row_in_place(url) {
            self.hold_notice(&msg);
        } else {
            self.set_status(&msg, false, Some(3));
        }
    }

    /// Take one station out of the list on screen. The sort, the scroll place and the other rows stay.
    fn drop_row_in_place(&mut self, url: &str) -> bool {
        if !self.view.rows.iter().any(|r| r.url == url) {
            return false;
        }
        let rows: Vec<Row> = self.view.rows.iter().filter(|r| r.url != url).cloned().collect();
        self.view.rows = Arc::new(rows);
        self.view.rows_rev += 1;
        self.view.select_after_drop = Some(url.to_string());
        true
    }

    /// The window is on screen (`false` when it is hidden or minimised). A refresh that came due while it was away
    /// runs 1.5 s after it returns.
    pub fn set_window_visible(&mut self, shown: bool) {
        if shown && !self.window_shown && self.refresh_due {
            self.refresh_at = Some(Instant::now() + REFRESH_AFTER_SHOW);
        }
        self.window_shown = shown;
    }

    fn run_due_refresh(&mut self) {
        if self.refresh_due && self.window_shown && self.refresh_at.is_some_and(|t| Instant::now() >= t) {
            self.refresh_due = false;
            self.refresh_at = None;
            self.background_refresh();
        }
    }

    /// Cancel Reload all and every background refresh without a status line. Used when the app is quitting.
    fn stop_background_work(&mut self) {
        self.ra_index.take();
        self.ra.take();
        for (_, job) in self.bg.drain() {
            job.cancel.cancel();
        }
        self.view.reload_all = false;
        self.cat_cancel.cancel();
    }

    fn cancel_for_shutdown(&mut self) {
        if let Some(d) = self.presence.take() {
            d.close();
        }
        self.cancel_load();
        self.stop_background_work();
        self.hunt.cancel.cancel();
        self.forget_playback();
        // nothing reads the results from here on: dropping the receiver lets a worker waiting for room go on its way
        self.rx = sync_channel(1).1;
        self.resolve_rx = sync_channel(1).1;
        self.d.player.stop();
    }

    fn shut_down_pools(&self) {
        self.d.files.shutdown();
        self.work.shutdown();
        self.playback.shutdown();
        self.song_lookups.shutdown();
        self.cache.shutdown();
        self.io.shutdown();
    }

    // The window quits with these four, in this order (public so the tests can do the same): `retry_saves` once, wait
    // while `unsaved_work`, `begin_shutdown`, then wait for its answer and for `cache_idle`.
    #[doc(hidden)]
    pub fn retry_saves(&mut self) {
        // songs heard while the saved history could not be read: one more try before the program ends
        if self.history_unread && !self.history_loading && self.song_rev != 0 {
            let loaded = crate::songlog::load(self.d.files.root());
            self.take_history(loaded);
        }
        self.d.files.retry_failed();
        self.songs_saver.retry_failed(&self.cache);
    }

    #[doc(hidden)]
    pub fn unsaved_work(&self) -> bool {
        // queues the settings.json that no longer holds a moved credential, so that a close waits for it too
        let _ = self.d.settings.finish_moves();
        self.transfer_pending != 0 || (self.history_loading && self.song_rev != 0)
            || self.d.files.unsaved() || self.songs_saver.unsaved()
    }

    #[doc(hidden)]
    pub fn begin_shutdown(&mut self) -> Receiver<()> {
        self.cancel_for_shutdown();
        self.keep_unread_songs();
        self.shut_down_pools();
        let player = self.d.player.clone();
        let (tx, rx) = sync_channel(1);
        let _ = std::thread::Builder::new().name("audio-shutdown".into()).spawn(move || {
            player.shutdown();
            let _ = tx.send(());
        });
        rx
    }

    #[doc(hidden)]
    pub fn cache_idle(&self) -> bool {
        self.cache.wait_idle(Duration::ZERO)
    }

    /// Quitting while the saved history still cannot be read: this session's songs go to a file of their own, which the
    /// next successful load takes in. The history file itself is not touched.
    fn keep_unread_songs(&self) {
        if self.history_unread && self.song_rev > 0 {
            let _ = crate::songlog::keep_unsaved(self.d.files.root(), &self.song_history.snapshot(), self.discard_loaded_history);
        }
    }

    /// Blocking shutdown for callers without a window event loop.
    pub fn shutdown(&mut self) {
        self.cancel_for_shutdown();
        self.d.player.shutdown();
        if self.song_rev > 0 {
            // the saved list may still be on its way (or could not be read): the songs heard are added to it, never
            // written in its place
            if self.history_loading || self.history_unread {
                let _ = self.cache.wait_idle(Duration::from_secs(5));
                self.take_history(crate::songlog::load(self.d.files.root()));
            }
            // the last song heard must not depend on a background job finishing before the process ends
            if !self.history_unread {
                let _ = crate::songlog::save_shared(self.d.files.root(), &self.song_history.snapshot(), self.song_rev);
            }
        }
        self.keep_unread_songs();
        self.d.files.retry_failed();
        self.d.files.flush(Duration::from_secs(5));
        let _ = self.d.settings.finish_moves();
        self.d.files.flush(Duration::from_secs(5));
        self.shut_down_pools();
        // in-flight list saves finish, or the wait ends and the process may cut them (plan 5.9, 5 s)
        let _ = self.cache.wait_idle(Duration::from_secs(5));
    }

    /// Test hook: the rows the last `pump` applied (it stops at `ROW_BUDGET`, or earlier on time).
    #[doc(hidden)]
    pub fn last_pump_rows(&self) -> usize {
        self.last_pump_rows
    }

    /// Test hook: the page messages of live loads handled so far, stale ones included.
    #[doc(hidden)]
    pub fn pages_applied(&self) -> u64 {
        self.pages_applied
    }

    /// Test hook: the page messages taken off the queue and thrown away because their load is no longer wanted.
    #[doc(hidden)]
    pub fn pages_dropped(&self) -> u64 {
        self.pages_dropped
    }

    /// Test hook: wait until no directory job is queued or running, so all it had to send is in the result queue.
    #[doc(hidden)]
    pub fn work_pool_wait_idle(&self, limit: Duration) -> bool {
        self.work.wait_idle(limit)
    }

    #[doc(hidden)]
    pub fn io_pool_pending(&self) -> usize {
        self.io.pending()
    }

    /// Test hook: a job on the pool the directory fetches run on (`Err` when its queue is full).
    #[doc(hidden)]
    pub fn work_pool_submit(&self, job: impl FnOnce() + Send + 'static) -> Result<(), &'static str> {
        self.work.submit(0, job)
    }

    /// Test hook: a job on the cache pool, the one the song history is saved on (`Err` when its queue is full).
    #[doc(hidden)]
    pub fn cache_pool_submit(&self, job: impl FnOnce() + Send + 'static) -> Result<(), &'static str> {
        self.cache.submit(0, job)
    }
}

/// A list that could not be cached is said with the other save failures (plan 6.3, A-183). A write refused because
/// the cache was cleared meanwhile is not one.
fn note_cache_save(files: &st_store::files::Files, cid: &str, saved: st_store::Result<()>) {
    if let Err(e) = saved {
        let why = e.to_string();
        if why != st_store::cache::CLEARED {
            files.record_error(format!("Cache save for {cid} failed: {why}"));
        }
    }
}
