//! The application controller (plan 5, 9.3): state, commands and the result messages of the background jobs.
//! Only the UI thread mutates it; workers post `Event`s on one channel that `pump` drains. Every message carries the
//! token of its own operation, so a stale completion can never replace a newer view.

use crate::discord::{self, Action as DiscordAction, DiscordPresence, Throttle};
use crate::list_providers::{BookmarksProvider, LocalProvider, FAVORITES, LOCAL};
use crate::memcache::{MemCache, Stamp, row_cost};
use crate::pool::Pool;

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
    Page { token: Token, cid: String, rows: Vec<Row>, cost: usize, status: Status, message: String, errors: Vec<String>, complete: bool, last: bool, retrying: bool, repeated: bool },
    Resolved { lookup: u64, row: Row, result: st_core::CallResult<CallData> },
    Transfer(transfer::TransferKind, transfer::TransferDone),
    AllPage { view: u64, cid: String, rows: Vec<Row>, status: Status, message: String, errors: Vec<String>, complete: bool, last: bool },
    /// The saved lists a Reload all run was waiting for, with the open list at the time of the request.
    ReloadIndex { id: u64, current: (Option<String>, Option<String>), pairs: Vec<(String, String)> },
    BgDone { job: u64, run: u64, cid: String, cat: String, epoch: u64, cgen: u64, cats: Option<Vec<String>>, rows: Arc<Vec<Row>>, prepared: CatalogWork, complete: bool, error: String },
    /// A favorite's stream announced (or did not announce) its song.
    SongFound { round: u64, url: String, title: Option<String> },
    SongsLoaded(crate::songlog::Loaded),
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
    /// Set when a later page listed only stations already collected, so the load ended there.
    note: String,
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
    pb: Playback,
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
    transfer_pending: usize,
    /// Bumped when a backup import changed settings or lists, so the window re-reads what it shows.
    pub data_rev: u64,
    /// A batch Add station is running (the Add action is disabled meanwhile).
    pub batch_pending: bool,
    notice_hold: Option<(String, Instant)>,
    /// Start-up messages about preserved data files still waiting their turn (see `show_startup_notes`).
    startup_notes: Vec<String>,
    discord: Option<DiscordPresence>,
    discord_throttle: Throttle,
    discord_connector: Option<Arc<dyn Fn() -> discord::Connector + Send + Sync>>,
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

    pub(crate) fn with_history(d: Deps, deferred: bool) -> Controller {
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
            pb: Playback::new(engine_starting),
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
            transfer_pending: 0,
            data_rev: 0,
            batch_pending: false,
            notice_hold: None,
            startup_notes: Vec::new(),
            discord: None,
            discord_throttle: Throttle::new(),
            discord_connector: None,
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

    fn meta(&self, cid: &str) -> Option<ProviderMeta> {
        self.d.host.meta(cid)
    }

    fn title_of(&self, cid: &str) -> String {
        self.meta(cid).map(|m| m.title).unwrap_or_else(|| cid.to_string())
    }

    pub fn deps(&self) -> &Deps {
        &self.d
    }

    // ------------------------------------------------------------------ selecting a service

    fn cancel_load(&mut self) {
        self.listeners_job = None;
        if let Some(l) = self.load.take() {
            l.cancel.cancel();
        }
        if let Some(a) = self.all.take() {
            a.cancel.cancel();
        }
        // a list the view has passed is not parsed
        self.disk_cancel.cancel();
        self.disk_cancel = CancelToken::new();
        self.view.loading = false;
        self.view.can_cancel = false;
        self.view.in_search = false;
        self.view.notice_tip.clear();
    }

    /// Drop the category fetch of the previous service. The new token belongs to the service being entered.
    fn replace_category_fetch(&mut self) {
        self.cat_cancel.cancel();
        self.cat_cancel = CancelToken::new();
    }

    /// A new service starts from the provider's default sort, or the natural order.
    /// A category of the service already open keeps the sort on the table.
    fn reset_sort(&mut self) {
        let spec = self.view.current_service.as_deref().and_then(|c| self.d.host.meta(c)).and_then(|m| m.default_sort);
        self.view.default_sort = spec.map(|s| (s.column, s.descending));
        self.view.sort_epoch += 1;
    }

    pub fn select_service(&mut self, cid: &str) {
        // a click on a different service abandons a Back or Forward that has not landed yet
        if self.nav_target.as_ref().is_some_and(|(svc, _)| svc != cid) {
            self.nav_target = None;
            self.want_category = None;
        }
        self.replace_category_fetch();
        self.cancel_load();
        self.svc_gen += 1;
        self.view_gen += 1;
        self.retain_buf.clear();
        self.live_buf.clear();
        let v = &mut self.view;
        v.current_service = Some(cid.to_string());
        v.current_category = None;
        v.categories.clear();
        v.rows = Arc::new(Vec::new());
        v.live_titles.clear();
        v.row_patch.clear();
        v.rows_rev += 1;
        v.search_text.clear();
        v.notice.clear();
        v.can_retry = false;
        v.categories_loading = true;
        v.extra_columns = self.d.host.columns_for(cid);
        self.reset_sort();
        let svc = self.svc_gen;
        let cgen = self.cache_gen;
        let cached = self.cat_mem.get(cid).cloned();
        let direct = cid == FAVORITES || cid == LOCAL;
        if direct {
            self.spawn_categories(svc, cid, Method::UpdateCategories);
        } else if let Some((names, stamp)) = cached {
            self.show_categories(cid, &names);
            self.ensure_category();
            if !stamp.is_fresh() {
                self.spawn_categories(svc, cid, Method::UpdateCategories);
            }
        } else {
            let tx = self.tx.clone();
            let disk = self.d.disk.clone();
            let cid_s = cid.to_string();
            let stop = self.disk_cancel.clone();
            if self.cache.submit(0, move || {
                if stop.is_cancelled() {
                    return;
                }
                let hit = disk.load(&cid_s, CATEGORIES_KEY).and_then(|(p, age)| match p {
                    Payload::Categories(c) => Some((c, age)),
                    _ => None,
                });
                if stop.is_cancelled() {
                    return;
                }
                let _ = tx.send(Event::CatsDisk { cgen, svc, cid: cid_s, hit });
            }).is_err() {
                self.spawn_categories(svc, cid, Method::UpdateCategories);
            }
        }
    }

    fn spawn_categories(&mut self, svc: u64, cid: &str, method: Method) {
        let host = self.d.host.clone();
        let tx = self.tx.clone();
        let cid_s = cid.to_string();
        let fresh = method == Method::RefreshCategories;
        let cancel = self.cat_cancel.clone();
        let cgen = self.cache_gen;
        let job = move || {
            let mut call = Call::new(&cid_s, Method::UpdateCategories);
            call.timeout = LOAD_TIMEOUT;
            call.cancel = Some(cancel.clone());
            let result = call_asking_again(&host, &call, &cancel);
            if cancel.is_cancelled() {
                return;
            }
            let _ = tx.send(Event::Cats { cgen, svc, cid: cid_s, result, fresh });
        };
        if self.work.submit(0, job).is_err() {
            self.view.categories_loading = false;
            self.view.can_retry = true;
            self.view.notice = crate::pool::QUEUE_FULL.into();
            self.set_status(crate::pool::QUEUE_FULL, true, None);
        }
    }

    fn record_nav(&mut self) {
        let (Some(s), Some(c)) = (self.view.current_service.clone(), self.view.current_category.clone()) else { return };
        let entry = (s, c);
        // landing on the list Back or Forward asked for is that stop, not a new one
        if self.nav_target.as_ref() == Some(&entry) {
            self.nav_target = None;
            self.want_category = None;
            return;
        }
        self.nav_target = None;
        if self.nav.get(self.nav_pos) == Some(&entry) {
            return;
        }
        if !self.nav.is_empty() {
            self.nav.truncate(self.nav_pos + 1);
        }
        self.nav.push(entry);
        if self.nav.len() > NAV_LIMIT {
            self.nav.remove(0);
        }
        self.nav_pos = self.nav.len() - 1;
    }

    /// Favorites and Local stay reachable. Any other service has to be in the sidebar.
    fn service_reachable(&self, cid: &str) -> bool {
        cid == FAVORITES || cid == LOCAL || (self.d.host.meta(cid).is_some() && self.d.host.is_enabled(cid) && self.d.host.is_visible(cid))
    }

    fn navigate_to(&mut self, (service, category): (String, String)) {
        self.nav_target = Some((service.clone(), category.clone()));
        if self.view.current_service.as_deref() == Some(service.as_str()) && self.view.categories.contains(&category) {
            self.select_category(&category);
            return;
        }
        // the list is loaded and this category is not in it: say so, and stay where we are
        if self.view.current_service.as_deref() == Some(service.as_str()) && !self.view.categories_loading && !self.view.categories.is_empty() {
            self.nav_target = None;
            self.want_category = None;
            self.set_status_for(&format!("{category} is no longer in this service"), false, Some(Duration::from_millis(2500)));
            return;
        }
        self.want_category = Some(category);
        self.select_service(&service);
    }

    /// Back leaves a search view first. Otherwise it opens the earlier list.
    pub fn nav_back(&mut self) {
        if self.view.in_search {
            self.back_to_category();
            return;
        }
        self.nav_step(-1);
    }

    /// Forward opens the list that was ahead.
    pub fn nav_forward(&mut self) {
        self.nav_step(1);
    }

    /// True during a search, and when an earlier list is still in the sidebar.
    pub fn can_back(&self) -> bool {
        self.view.in_search || self.nav_find(-1).is_some()
    }

    /// True when a later list is still in the sidebar.
    pub fn can_forward(&self) -> bool {
        self.nav_find(1).is_some()
    }

    fn nav_find(&self, delta: isize) -> Option<usize> {
        if self.nav.is_empty() || delta == 0 {
            return None;
        }
        let mut pos = self.nav_pos as isize + delta;
        while pos >= 0 && (pos as usize) < self.nav.len() {
            if self.service_reachable(&self.nav[pos as usize].0) {
                return Some(pos as usize);
            }
            pos += delta;
        }
        None
    }

    fn nav_step(&mut self, delta: isize) {
        let Some(pos) = self.nav_find(delta) else {
            let text = if delta < 0 { "No earlier list" } else { "No later list" };
            self.set_status_for(text, false, Some(Duration::from_millis(1500)));
            return;
        };
        self.nav_pos = pos;
        let entry = self.nav[pos].clone();
        self.navigate_to(entry);
    }

    /// A filled category list selects its first row when nothing valid is selected, so a service opens on its channels
    /// (plan 4.7; the original's `setCurrentRow(0)`). A list Back or Forward asked for is preferred.
    fn ensure_category(&mut self) {
        let valid = self.view.current_category.as_ref().is_some_and(|c| self.view.categories.contains(c));
        if !valid && !self.view.categories_loading {
            if let Some(name) = self.want_category.take() {
                if self.view.categories.contains(&name) {
                    self.select_category(&name);
                    return;
                }
                // the stop cannot be opened: forget the aim, so the list we do open is recorded
                self.nav_target = None;
                if let Some(first) = self.view.categories.first().cloned() {
                    self.select_category(&first);
                    // after the open, so its "Loading" line does not cover this
                    self.set_status_for(&format!("{name} is no longer in this service"), false, Some(Duration::from_millis(2500)));
                }
            } else if let Some(first) = self.view.categories.first().cloned() {
                self.select_category(&first);
            }
        }
    }

    fn show_categories(&mut self, cid: &str, names: &[String]) {
        let meta = self.meta(cid);
        let arranged = match &meta {
            Some(m) => arrange_categories(m, names),
            None => names.to_vec(),
        };
        self.view.categories = arranged;
        self.view.categories_loading = false;
    }

    // ------------------------------------------------------------------ selecting a category

    fn next_token(&mut self) -> Token {
        self.job_seq += 1;
        Token { cgen: self.cache_gen, svc: self.svc_gen, view: self.view_gen, job: self.job_seq }
    }

    pub fn select_category(&mut self, cat: &str) {
        let Some(cid) = self.view.current_service.clone() else { return };
        self.cancel_load();
        self.view_gen += 1;
        self.retain_buf.clear();
        self.live_buf.clear();
        self.view.current_category = Some(cat.to_string());
        self.record_nav();
        self.view.search_text.clear();
        self.view.notice.clear();
        self.view.can_retry = false;
        self.view.rows = Arc::new(Vec::new());
        self.view.live_titles.clear();
        self.view.row_patch.clear();
        self.view.rows_rev += 1;
        let meta = self.meta(&cid);
        let title = self.title_of(&cid);
        let direct = cid == FAVORITES || cid == LOCAL;
        // the derived listeners view
        if meta.as_ref().and_then(|m| m.listeners_category.as_deref()) == Some(cat) {
            let all = meta.as_ref().and_then(|m| m.all_category.clone()).unwrap_or_default();
            if self.mem.peek_stamp(&cid, &all).is_some() {
                let parts = self.mem.parts_for_all(&cid, &all);
                self.prepare_listeners(parts);
            } else {
                self.set_status("Loading the full list to find stations with listeners\u{2026}", false, None);
                self.view.notice = "Loading the full list to find stations with listeners\u{2026}".into();
                // the pages stay off screen: only the filtered list is shown, when the load has ended (see `on_page`)
                self.start_load(&cid, &all, None, true, true);
            }
            return;
        }
        if direct {
            self.set_status(&format!("Loading {cat}\u{2026}"), false, None);
            self.start_load(&cid, cat, None, false, false);
            return;
        }
        // memory hit: served at once, refreshed in the background when old
        if let Some((rows, stamp)) = self.mem.get(&cid, cat) {
            self.view.rows = rows.clone();
            self.view.rows_rev += 1;
            self.set_status(&format!("Loaded {} stations from {title}", n(rows.len())), false, None);
            if !stamp.is_fresh() {
                self.start_load(&cid, cat, None, true, true);
            }
            return;
        }
        self.view.notice = format!("Loading {cat}\u{2026}");
        self.view.loading = true;
        self.set_status(&format!("Loading {cat}\u{2026}"), false, None);
        let token = self.next_token();
        let tx = self.tx.clone();
        let disk = self.d.disk.clone();
        let (cid_s, cat_s) = (cid.clone(), cat.to_string());
        let stop = self.disk_cancel.clone();
        if self.cache.submit(0, move || {
            if stop.is_cancelled() {
                return;
            }
            let hit = disk.load(&cid_s, &cat_s).and_then(|(p, age)| match p {
                Payload::Rows(r) => {
                    let cost = r.iter().map(row_cost).sum();
                    Some((r, age, cost))
                }
                _ => None,
            });
            if stop.is_cancelled() {
                return;
            }
            let _ = tx.send(Event::RowsDisk { token, cid: cid_s, cat: cat_s, hit });
        }).is_err() {
            self.start_load(&cid, cat, None, false, true);
        }
    }

    /// What an empty list says (plan 4.8): Favorites, History and Local have their own texts.
    pub fn empty_message(&self) -> String {
        match (self.view.current_service.as_deref(), self.view.current_category.as_deref()) {
            (Some(FAVORITES), Some("History")) => "Your recently played stations will appear here".into(),
            (Some(FAVORITES), _) => "No favorites yet \u{2014} choose a station and click Favorite".into(),
            (Some(LOCAL), _) => "Add a station with File \u{2192} Add station\u{2026}".into(),
            _ => "No stations returned \u{2014} try another category or Retry".into(),
        }
    }

    fn prepare_listeners(&mut self, parts: Vec<Arc<Vec<Row>>>) {
        let token = self.next_token();
        let tx = self.tx.clone();
        if self.cache.submit(0, move || {
            let views = if parts.len() == 1 { parts[0].iter().collect() } else { MemCache::merge_parts(&parts) };
            let mut rows: Vec<Row> = views.into_iter().filter(|r| r.listeners > 0).cloned().collect();
            rows.sort_by(|a, b| b.listeners.cmp(&a.listeners));
            let _ = tx.send(Event::ListenerRows { token, rows });
        }).is_err() {
            self.view.loading = false;
            self.view.can_retry = true;
            self.view.notice = crate::pool::QUEUE_FULL.into();
            return;
        }
        self.listeners_job = Some(token);
        self.view.loading = true;
        self.view.can_cancel = true;
    }

    /// Start a live paged load. `retain` keeps the old rows on screen until the whole fresh load completes.
    fn start_load(&mut self, cid: &str, cat: &str, search: Option<&str>, retain: bool, cacheable: bool) {
        self.cancel_load();
        let token = self.next_token();
        let cancel = CancelToken::new();
        let meta = self.meta(cid);
        let stop_on_repeat = search.is_none() && !meta.as_ref().is_some_and(|m| m.overlapping_pages);
        let (ps, pb) = meta.as_ref().map_or((None, None), |m| (m.page_size, m.page_batch_size));
        self.load = Some(LoadHandle { token, cancel: cancel.clone(), cid: cid.into(), category: cat.into(), search: search.map(str::to_string), retain, cacheable: cacheable && search.is_none(), partial: false, errors: Vec::new(), capped: false, note: String::new(), cost: 0 });
        self.view.loading = true;
        self.view.can_cancel = true;
        self.view.can_retry = false;
        if !retain {
            self.view.live_titles.clear();
            self.view.row_patch.clear();
            self.view.rows = Arc::new(Vec::new());
            self.view.rows_rev += 1;
            self.view.notice = match search {
                Some(q) => format!("Searching {} for \u{201c}{q}\u{201d}\u{2026}", self.title_of(cid)),
                None => format!("Loading {cat}\u{2026}"),
            };
        }
        self.retain_buf.clear();
        self.live_buf.clear();
        let host = self.d.host.clone();
        let tx = self.tx.clone();
        let (cid_s, cat_s, search_s) = (cid.to_string(), cat.to_string(), search.map(str::to_string));
        let job = move || {
            let inf = usize::MAX;
            let mut offset = 0usize;
            let mut limit = ps.filter(|p| *p > 0);
            let mut failed_once = false;
            let mut sent_any = false;
            let mut seen: HashSet<String> = HashSet::new();
            let mut requests = 0usize;
            loop {
                if cancel.is_cancelled() {
                    return;
                }
                let mut call = Call::new(&cid_s, Method::UpdateStreamsPage);
                call.category = cat_s.clone();
                call.offset = offset;
                call.limit = limit;
                call.search = search_s.clone();
                call.timeout = LOAD_TIMEOUT;
                call.cancel = Some(cancel.clone());
                requests += 1;
                let r = call_asking_again(&host, &call, &cancel);
                if cancel.is_cancelled() {
                    return;
                }
                if !r.ok() {
                    // a failed continuation page is retried once after a second
                    if sent_any && !failed_once {
                        failed_once = true;
                        let _ = tx.send(Event::Page { token, cid: cid_s.clone(), rows: Vec::new(), cost: 0, status: r.status, message: r.message.clone(), errors: Vec::new(), complete: false, last: false, retrying: true, repeated: false });
                        for _ in 0..20 {
                            if cancel.is_cancelled() {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        limit = pb.or(Some(inf)).filter(|l| *l != inf);
                        continue;
                    }
                    let _ = tx.send(Event::Page { token, cid: cid_s.clone(), rows: Vec::new(), cost: 0, status: r.status, message: r.message.clone(), errors: Vec::new(), complete: false, last: true, retrying: false, repeated: false });
                    return;
                }
                sent_any = true;
                let mut rows = match r.data {
                    Some(CallData::Rows(rows)) => rows,
                    _ => Vec::new(),
                };
                let mut more = r.has_more == Some(true) && r.next_offset.is_some_and(|nx| nx as usize > offset);
                let had_rows = !rows.is_empty();
                let mut capped = false;
                rows.retain(|row| {
                    if seen.len() >= DISPLAY_CAP && !seen.contains(&row.url) {
                        capped = true;
                        return false;
                    }
                    seen.insert(row.url.clone())
                });
                capped |= more && (seen.len() >= DISPLAY_CAP || requests >= MAX_PAGE_REQUESTS);
                let repeated = stop_on_repeat && more && offset > 0 && had_rows && rows.is_empty() && !capped;
                more &= !repeated && !capped;
                let mut errors = r.errors;
                if capped {
                    errors.insert(0, "Display or paging limit reached; narrow the category or search".into());
                }
                if repeated {
                    errors.insert(0, "Paging stopped: a page repeated stations already listed".into());
                }
                let mut rest = rows.into_iter();
                loop {
                    let slice: Vec<Row> = rest.by_ref().take(SLICE).collect();
                    let end = rest.len() == 0;
                    let cost = slice.iter().map(row_cost).sum();
                    let _ = tx.send(Event::Page { token, cid: cid_s.clone(), rows: slice, cost, status: r.status, message: r.message.clone(), errors: std::mem::take(&mut errors), complete: r.complete && !capped && !repeated, last: end && !more, retrying: false, repeated: end && repeated });
                    if end {
                        break;
                    }
                    if cancel.is_cancelled() {
                        return;
                    }
                }
                if !more {
                    return;
                }
                offset = r.next_offset.unwrap_or(0) as usize;
                limit = pb.or(ps).filter(|l| *l > 0);
            }
        };
        if self.work.submit(if retain { 10 } else { 0 }, job).is_err() {
            self.cancel_load();
            self.view.in_search = search.is_some();
            self.view.can_retry = true;
            self.view.notice = crate::pool::QUEUE_FULL.into();
            self.set_status(crate::pool::QUEUE_FULL, true, None);
        }
    }

    pub fn cancel_loading(&mut self) {
        // an all-sources search keeps its record after it has finished, so only one with services still pending counts
        if self.load.is_some() || self.listeners_job.is_some() || self.all.as_ref().is_some_and(|a| !a.pending.is_empty()) {
            self.cancel_load();
            self.view_gen += 1;
            self.view.notice.clear();
            self.set_status("Loading cancelled \u{2014} displayed stations remain usable", false, Some(3));
        }
        // a Reload all run says so last: it covers the open list's load too
        self.cancel_reload_all();
    }

    /// Reload (toolbar, F5): re-enable an auto-disabled service, keep the old rows, replace them only on success.
    pub fn reload(&mut self) {
        let (Some(cid), cat) = (self.view.current_service.clone(), self.view.current_category.clone()) else { return };
        let title = self.title_of(&cid);
        self.replace_category_fetch();
        self.d.host.reenable_if_auto_disabled(&cid);
        *self.epochs.entry(cid.clone()).or_insert(0) += 1;
        for ((c, _), job) in self.bg.iter() {
            if *c == cid {
                job.cancel.cancel();
            }
        }
        self.bg.retain(|(c, _), _| *c != cid);
        self.mem.mark_stale(&cid);
        if let Some(e) = self.cat_mem.get_mut(&cid) {
            e.1 = Stamp::Stale;
        }
        self.refresh_services();
        let direct = cid == FAVORITES || cid == LOCAL;
        if direct {
            self.hunt.wanted = cid == FAVORITES && self.d.settings.get_bool("reload_favorites_song", true);
            if let Some(c) = cat {
                self.select_category(&c);
            }
            return;
        }
        self.set_status(&format!("Refreshing {title} \u{2014} saved stations remain available"), false, None);
        // the provider's snapshot goes stale before either job starts: whichever runs first must fetch, not be handed
        // the old list (which would then be saved as fresh)
        self.d.host.invalidate_cache(&cid);
        let svc = self.svc_gen;
        self.spawn_categories(svc, &cid, Method::RefreshCategories);
        if let Some(c) = cat {
            let derived = self.meta(&cid).and_then(|m| m.listeners_category) == Some(c.clone());
            if !derived {
                self.view_gen += 1;
                self.start_load(&cid, &c, None, true, true);
            } else if let Some(all) = self.meta(&cid).and_then(|m| m.all_category) {
                self.start_load(&cid, &all, None, true, true);
            }
        }
    }

    pub fn retry(&mut self) {
        if self.all.is_some() {
            self.retry_all_failed();
        } else if self.view.in_search && !self.view.search_text.is_empty() {
            let (q, scope) = (self.view.search_text.clone(), self.view.search_scope);
            self.set_search(&q, scope);
        } else {
            self.reload();
        }
    }

    // ------------------------------------------------------------------ search

    pub fn set_search(&mut self, text: &str, scope: SearchScope) {
        self.view.search_scope = scope;
        let text = text.trim().to_string();
        self.view.search_text = text.clone();
        if text.is_empty() {
            self.back_to_category();
            return;
        }
        if scope == SearchScope::AllSources {
            self.start_all_search(&text);
            return;
        }
        let Some(cid) = self.view.current_service.clone() else { return };
        let Some(meta) = self.meta(&cid) else { return };
        if scope == SearchScope::ThisSource && meta.has_search {
            let cat = self.view.current_category.clone().or(meta.all_category.clone()).unwrap_or_default();
            self.view_gen += 1;
            self.set_status(&format!("Searching {} for \u{201c}{text}\u{201d}\u{2026}", meta.title), false, None);
            self.start_load(&cid, &cat, Some(&text), false, false);
            self.view.in_search = true;
        }
    }

    /// Leave a search view: the selected category comes back (Back to category, or the box emptied).
    pub fn back_to_category(&mut self) {
        let was_search = self.view.in_search || self.all.is_some() || self.load.as_ref().is_some_and(|l| l.search.is_some());
        if !was_search {
            return;
        }
        self.cancel_load();
        self.view.search_text.clear();
        match self.view.current_category.clone() {
            Some(c) => self.select_category(&c),
            None => {
                self.view.rows = Arc::new(Vec::new());
                self.view.rows_rev += 1;
                self.view.notice.clear();
            }
        }
    }

    fn all_search_candidates(&self) -> Vec<String> {
        self.d.host.ids().into_iter().filter(|id| id != FAVORITES && id != LOCAL).filter(|id| self.d.host.is_enabled(id) && self.meta(id).is_some_and(|m| m.has_search)).collect()
    }

    fn start_all_search(&mut self, query: &str) {
        self.cancel_load();
        self.view_gen += 1;
        self.retain_buf.clear();
        self.live_buf.clear();
        let ids = self.all_search_candidates();
        self.view.live_titles.clear();
        self.view.row_patch.clear();
        self.view.rows = Arc::new(Vec::new());
        self.view.rows_rev += 1;
        self.view.in_search = true;
        self.view.can_retry = false;
        if ids.is_empty() {
            self.view.notice = "No searchable services are enabled".into();
            self.set_status("No searchable services are enabled", false, None);
            return;
        }
        let cancel = CancelToken::new();
        let msg = format!("Searching {} services\u{2026}", ids.len());
        self.view.loading = true;
        self.view.can_cancel = true;
        self.view.notice = msg.clone();
        self.set_status(&msg, false, None);
        self.all = Some(AllSearch { view: self.view_gen, query: query.to_string(), cancel, pending: ids.clone(), failures: Vec::new(), seen: HashSet::new(), rows: Vec::new(), last_publish: Instant::now(), capped: false });
        for cid in ids {
            self.spawn_all_pages(&cid);
        }
    }

    /// One worker per service: pages of the provider's All category with the query (no retry-after-1s here).
    fn spawn_all_pages(&mut self, cid: &str) {
        let Some(a) = &self.all else { return };
        let (view, query, cancel) = (a.view, a.query.clone(), a.cancel.clone());
        let meta = self.meta(cid);
        let (ps, pb) = meta.as_ref().map_or((None, None), |m| (m.page_size, m.page_batch_size));
        let category = meta.as_ref().and_then(|m| m.all_category.clone()).unwrap_or_default();
        let host = self.d.host.clone();
        let tx = self.tx.clone();
        let cid_s = cid.to_string();
        let job = move || {
            let mut offset = 0usize;
            let mut limit = ps.filter(|p| *p > 0);
            let mut seen = HashSet::new();
            let mut pages = 0;
            loop {
                if cancel.is_cancelled() {
                    return;
                }
                pages += 1;
                let mut call = Call::new(&cid_s, Method::UpdateStreamsPage);
                call.category = category.clone();
                call.offset = offset;
                call.limit = limit;
                call.search = Some(query.clone());
                call.timeout = LOAD_TIMEOUT;
                call.cancel = Some(cancel.clone());
                let r = call_asking_again(&host, &call, &cancel);
                if cancel.is_cancelled() {
                    return;
                }
                if !r.ok() {
                    let _ = tx.send(Event::AllPage { view, cid: cid_s, rows: Vec::new(), status: r.status, message: r.message.clone(), errors: Vec::new(), complete: false, last: true });
                    return;
                }
                let mut rows = match r.data {
                    Some(CallData::Rows(rows)) => rows,
                    _ => Vec::new(),
                };
                let mut more = r.has_more == Some(true) && r.next_offset.is_some_and(|nx| nx as usize > offset);
                let mut capped = false;
                rows.retain(|row| {
                    if seen.len() >= DISPLAY_CAP && !seen.contains(&row.url) {
                        capped = true;
                        return false;
                    }
                    seen.insert(row.url.clone())
                });
                capped |= more && (seen.len() >= DISPLAY_CAP || pages >= MAX_PAGE_REQUESTS);
                more &= !capped;
                let mut errors = r.errors;
                if capped {
                    errors.push("Result or paging limit reached; refine the search".into());
                }
                let mut rest = rows.into_iter();
                loop {
                    if cancel.is_cancelled() {
                        return;
                    }
                    let slice = rest.by_ref().take(SLICE).collect();
                    let end = rest.len() == 0;
                    if tx.send(Event::AllPage { view, cid: cid_s.clone(), rows: slice, status: r.status, message: r.message.clone(), errors: std::mem::take(&mut errors), complete: r.complete && !capped, last: end && !more }).is_err() {
                        return;
                    }
                    if end {
                        break;
                    }
                }
                if !more {
                    return;
                }
                offset = r.next_offset.unwrap_or(0) as usize;
                limit = pb.or(ps).filter(|l| *l > 0);
            }
        };
        if self.work.submit(0, job).is_err() {
            self.on_all_page(view, cid.to_string(), Vec::new(), Status::Busy, crate::pool::QUEUE_FULL.into(), Vec::new(), false, true);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn on_all_page(&mut self, view: u64, cid: String, rows: Vec<Row>, status: Status, message: String, errors: Vec<String>, complete: bool, last: bool) {
        if view != self.view_gen {
            return;
        }
        let Some(a) = &mut self.all else { return };
        if a.cancel.is_cancelled() {
            return;
        }
        let redacted = |t: &str| redact_text(t, &[]);
        let ok = matches!(status, Status::Ok | Status::Empty | Status::Partial);
        if !ok {
            let why = if message.is_empty() { "Unavailable".to_string() } else { redacted(&message) };
            a.failures.retain(|(c, _)| *c != cid);
            a.failures.push((cid.clone(), why));
            a.pending.retain(|c| *c != cid);
        } else {
            let mut hit_cap = false;
            for mut r in rows {
                if a.rows.len() >= DISPLAY_CAP {
                    hit_cap = true;
                    break;
                }
                if !a.seen.insert(r.url.clone()) {
                    continue;
                }
                if r.source.is_none() {
                    r.source = Some(cid.clone()).filter(|s| st_core::security::valid_id(s));
                }
                a.rows.push(r);
            }
            if !errors.is_empty() || !complete {
                let why = if errors.is_empty() { "Partial results".to_string() } else { redacted(&errors.join("; ")) };
                a.failures.retain(|(c, _)| *c != cid);
                a.failures.push((cid.clone(), why));
            }
            if last {
                a.pending.retain(|c| *c != cid);
            }
            if hit_cap || (a.rows.len() >= DISPLAY_CAP && !a.pending.is_empty()) {
                a.capped = true;
                a.cancel.cancel();
                a.pending.clear();
            }
        }
        // summary
        let total = a.rows.len();
        let pending = a.pending.len();
        let titles: Vec<String> = a.failures.iter().map(|(c, _)| self.d.host.meta(c).map_or_else(|| c.clone(), |m| m.title)).collect();
        let tip: Vec<String> = a.failures.iter().zip(titles.iter()).map(|((_, why), t)| format!("{t}: {why}")).collect();
        let mut text = format!("{} results", n(total));
        if pending > 0 {
            text.push_str(&format!("; {pending} services searching\u{2026}"));
        }
        if !titles.is_empty() {
            text.push_str(&format!("; {} services unavailable or partial: {}", titles.len(), titles.join(", ")));
        } else if pending == 0 && total == 0 {
            text = "No matching stations \u{2014} try a different search".into();
        }
        if a.capped {
            text.push_str(" — result limit reached; refine the search");
        }
        let (failed, still) = (!a.capped && !a.failures.is_empty(), pending > 0);
        self.view.notice = text.clone();
        self.view.notice_tip = tip.join("\n");
        self.view.can_cancel = still;
        self.view.can_retry = failed && !still;
        self.view.loading = still;
        self.set_status(&text, false, None);
    }

    /// Give the window the all-sources results so far. They only ever grow at the end, so the table extends its list.
    fn publish_all_rows(&mut self) {
        let Some(a) = self.all.as_mut() else { return };
        let base = self.view.rows.len();
        let chained = self.view.rows_append_rev == self.view.rows_rev && self.view.rows_rev > self.pump_rows_rev;
        self.view.rows = Arc::new(if a.pending.is_empty() { std::mem::take(&mut a.rows) } else { a.rows.clone() });
        a.last_publish = Instant::now();
        if !chained {
            self.view.rows_append_base = base;
        }
        self.view.rows_rev += 1;
        self.view.rows_append_rev = self.view.rows_rev;
    }

    /// Retry re-runs only the failed services of an all-sources search (re-enabling auto-disabled ones).
    fn retry_all_failed(&mut self) {
        let Some(a) = &mut self.all else { return };
        if a.capped || !a.pending.is_empty() || a.failures.is_empty() {
            return;
        }
        let failed: Vec<String> = a.failures.iter().map(|(c, _)| c.clone()).collect();
        a.failures.clear();
        a.pending = failed.clone();
        a.rows = (*self.view.rows).clone();
        let msg = format!("Retrying {} services; keeping previous results\u{2026}", failed.len());
        self.view.can_retry = false;
        self.view.can_cancel = true;
        self.view.loading = true;
        self.view.notice = msg.clone();
        self.view.notice_tip.clear();
        self.set_status(&msg, false, None);
        for cid in failed {
            self.d.host.reenable_if_auto_disabled(&cid);
            self.spawn_all_pages(&cid);
        }
    }

    // ------------------------------------------------------------------ background refresh

    /// Refresh the visible category quietly: fresh categories first, then every page, de-duplicated by URL.
    /// Skipped for Favorites/Local, an empty category, a search or derived view, a key already in flight and the key
    /// being loaded in the foreground.
    pub fn background_refresh(&mut self) {
        let (Some(cid), Some(cat)) = (self.view.current_service.clone(), self.view.current_category.clone()) else { return };
        if cid == FAVORITES || cid == LOCAL || cat.is_empty() || self.view.in_search || self.view.rows.is_empty() {
            return;
        }
        // All, and a list too big to fetch quietly, wait for the 6-hour rule (a shown stale snapshot loads then).
        let all = self.meta(&cid).is_some_and(|m| m.all_category.as_deref() == Some(cat.as_str()));
        if all || self.view.rows.len() > REFRESH_MAX_ROWS {
            return;
        }
        self.bg_refresh_pair(&cid, &cat, true, 0);
    }

    /// Refresh one saved list in the background (`with_categories`: the feed's category list too; `run`: the Reload all run
    /// it belongs to, 0 for none). Returns false when nothing was started: a derived view, the same key already in
    /// flight, or the key being loaded in the foreground.
    fn bg_refresh_pair(&mut self, cid: &str, cat: &str, with_categories: bool, run: u64) -> bool {
        let (cid, cat) = (cid.to_string(), cat.to_string());
        let Some(meta) = self.meta(&cid) else { return false };
        if meta.listeners_category.as_deref() == Some(cat.as_str()) {
            return false;
        }
        let key = (cid.clone(), cat.clone());
        let stop_on_repeat = !meta.overlapping_pages;
        if self.bg.contains_key(&key) || self.load.as_ref().is_some_and(|l| l.cid == cid && l.category == cat) {
            return false;
        }
        let epoch = *self.epochs.get(&cid).unwrap_or(&0);
        let cgen = self.cache_gen;
        let cancel = CancelToken::new();
        self.job_seq += 1;
        let job_id = self.job_seq;
        self.bg.insert(key.clone(), BgJob { cancel: cancel.clone(), id: job_id });
        let host = self.d.host.clone();
        let tx = self.tx.clone();
        let (ps, pb) = (meta.page_size, meta.page_batch_size);
        let previous = self.mem.peek_rows(&cid, &cat);
        let job = move || {
            let done = |cats: Option<Vec<String>>, rows: Vec<Row>, complete: bool, error: &str| {
                let prepared = CatalogWork {
                    cost: rows.iter().map(row_cost).sum(),
                    identical_to: previous.as_ref().filter(|old| old.as_slice() == rows.as_slice()).cloned(),
                };
                let rows = prepared.identical_to.clone().unwrap_or_else(|| Arc::new(rows));
                let _ = tx.send(Event::BgDone { job: job_id, run, cid: cid.clone(), cat: cat.clone(), epoch, cgen, cats, rows, prepared, complete, error: error.to_string() });
            };
            let mut cats = None;
            if with_categories {
                let mut call = Call::new(&cid, Method::RefreshCategories);
                call.timeout = LOAD_TIMEOUT;
                call.background = true;
                call.cancel = Some(cancel.clone());
                let r = call_asking_again(&host, &call, &cancel);
                if cancel.is_cancelled() {
                    return done(None, Vec::new(), false, "Refresh cancelled");
                }
                if !r.ok() {
                    return done(None, Vec::new(), false, &r.message);
                }
                cats = match r.data {
                    Some(CallData::Categories(c)) if !c.is_empty() => Some(c),
                    _ => None,
                };
            }
            let mut rows: Vec<Row> = Vec::new();
            let mut seen: HashSet<String> = HashSet::new();
            let (mut offset, mut limit, mut complete, mut error) = (0usize, ps.filter(|p| *p > 0), true, String::new());
            let mut requests = 0;
            loop {
                if cancel.is_cancelled() {
                    return done(cats, Vec::new(), false, "Refresh cancelled");
                }
                let mut call = Call::new(&cid, Method::UpdateStreamsPage);
                call.category = cat.clone();
                call.offset = offset;
                call.limit = limit;
                call.timeout = LOAD_TIMEOUT;
                call.background = true;
                call.cancel = Some(cancel.clone());
                let r = call_asking_again(&host, &call, &cancel);
                if cancel.is_cancelled() {
                    return done(cats, Vec::new(), false, "Refresh cancelled");
                }
                if !r.ok() {
                    return done(cats, Vec::new(), false, &r.message);
                }
                if !r.complete || !r.errors.is_empty() {
                    complete = false;
                    error = r.errors.join("; ");
                }
                requests += 1;
                let (before, mut had_rows) = (rows.len(), false);
                if let Some(CallData::Rows(page)) = r.data {
                    had_rows = !page.is_empty();
                    for row in page {
                        if seen.contains(&row.url) {
                            continue;
                        }
                        if rows.len() >= DISPLAY_CAP {
                            complete = false;
                            error = "Catalog limit reached".into();
                            break;
                        }
                        seen.insert(row.url.clone());
                        rows.push(row);
                    }
                }
                let more = r.has_more == Some(true) && r.next_offset.is_some_and(|nx| nx as usize > offset);
                if !more {
                    break;
                }
                if rows.len() >= DISPLAY_CAP || requests >= MAX_PAGE_REQUESTS
                    || (stop_on_repeat && offset > 0 && had_rows && rows.len() == before)
                {
                    complete = false;
                    error = "Catalog paging stopped before the end".into();
                    break;
                }
                offset = r.next_offset.unwrap_or(0) as usize;
                limit = pb.or(ps).filter(|l| *l > 0);
            }
            done(cats, rows, complete, &error)
        };
        if self.work.submit(10, job).is_err() {
            self.bg.remove(&key);
            return false;
        }
        true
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

    // ------------------------------------------------------------------ reload all

    /// View → Reload all: the open list is reloaded the way F5 does it, then every saved list of every enabled feed is
    /// fetched again in the background, two at a time, and each feed's categories with its first list. What is shown
    /// stays usable throughout; Cancel stops the run.
    pub fn reload_all(&mut self) {
        if self.ra.is_some() || self.ra_index.is_some() {
            self.set_status("Reload all is already running \u{2014} Cancel stops it", false, Some(4));
            return;
        }
        let current = (self.view.current_service.clone(), self.view.current_category.clone());
        let opened = current.0.is_some();
        self.reload();
        // the saved lists are found by the cache worker: the disk cache may hold hundreds of files, and the window keeps
        // handling input meanwhile; the run itself starts when the answer arrives (`start_reload_all`)
        self.job_seq += 1;
        let id = self.job_seq;
        let (tx, disk, current_c) = (self.tx.clone(), self.d.disk.clone(), current.clone());
        let job = move || {
            let mut pairs = disk.entries();
            pairs.sort();
            let _ = tx.send(Event::ReloadIndex { id, current: current_c, pairs });
        };
        if self.cache.submit(2, job).is_err() {
            self.set_status(crate::pool::QUEUE_FULL, true, None);
            return;
        }
        self.ra_index = Some(id);
        self.view.reload_all = true;
        if !opened {
            // with a list open, its own loading line is already on the status bar
            self.set_status("Reload all: reading the saved lists\u{2026}", false, None);
        }
    }

    /// The second half of Reload all, once the saved lists are known: queue them and start.
    fn start_reload_all(&mut self, id: u64, current: (Option<String>, Option<String>), pairs: Vec<(String, String)>) {
        let opened = current.0.is_some();
        let mut queue: VecDeque<(String, String, bool)> = VecDeque::new();
        let mut seen_feed: HashSet<String> = HashSet::new();
        for (cid, cat) in pairs {
            if cid == FAVORITES || cid == LOCAL || !self.d.host.is_enabled(&cid) || self.meta(&cid).is_none() {
                continue;
            }
            if Some(&cid) == current.0.as_ref() && Some(&cat) == current.1.as_ref() {
                continue;
            }
            let is_current_feed = Some(&cid) == current.0.as_ref();
            if seen_feed.insert(cid.clone()) && !is_current_feed {
                // an older answer must not land over this run, and what is in memory is old now
                self.d.host.reenable_if_auto_disabled(&cid);
                *self.epochs.entry(cid.clone()).or_insert(0) += 1;
                for ((c, _), job) in self.bg.iter() {
                    if *c == cid {
                        job.cancel.cancel();
                    }
                }
                self.bg.retain(|(c, _), _| *c != cid);
                self.mem.mark_stale(&cid);
                if let Some(e) = self.cat_mem.get_mut(&cid) {
                    e.1 = Stamp::Stale;
                }
                queue.push_back((cid, cat, true));
            } else {
                queue.push_back((cid, cat, false));
            }
        }
        if queue.is_empty() {
            self.view.reload_all = false;
            if !opened {
                self.set_status("Nothing saved to reload yet \u{2014} open a feed first", false, Some(4));
            }
            return;
        }
        // feeds take turns, so two lists of one feed (the heaviest to ask for) are not under way together
        let mut groups: Vec<VecDeque<(String, String, bool)>> = Vec::new();
        for item in queue {
            match groups.iter_mut().find(|g| g.front().is_some_and(|f| f.0 == item.0)) {
                Some(g) => g.push_back(item),
                None => groups.push(VecDeque::from([item])),
            }
        }
        let mut queue: VecDeque<(String, String, bool)> = VecDeque::new();
        while groups.iter().any(|g| !g.is_empty()) {
            for g in groups.iter_mut() {
                if let Some(item) = g.pop_front() {
                    queue.push_back(item);
                }
            }
        }
        let waiting = queue.iter().map(|(c, k, _)| (c.clone(), k.clone())).collect();
        let total = queue.len();
        if let Some(h) = &self.http {
            h.reset_peak();
        }
        self.ra = Some(ReloadAll { id, queue, waiting, total, done: 0, failed: 0, pause_until: None });
        self.view.reload_all = true;
        self.pump_reload_all();
    }

    /// Start queued lists of a Reload all run: two at a time, one while music plays (with a pause between lists), and
    /// never a list of a feed that already has one under way.
    fn pump_reload_all(&mut self) {
        let width = if self.view.playing.is_some() { 1 } else { RELOAD_ALL_PARALLEL };
        loop {
            let Some(r) = self.ra.as_ref() else { break };
            // the open list loading counts as one of the lists under way
            if self.bg.len() + usize::from(self.load.is_some()) >= width || r.pause_until.is_some_and(|t| Instant::now() < t) {
                break;
            }
            let pick = {
                // a feed with a list under way (in the background, or the open list loading) is left alone
                let mut busy: HashSet<&str> = self.bg.keys().map(|(c, _)| c.as_str()).collect();
                if let Some(l) = &self.load {
                    busy.insert(l.cid.as_str());
                }
                r.queue.iter().position(|(c, _, _)| !busy.contains(c.as_str())).or_else(|| (self.bg.is_empty() && self.load.is_none() && !r.queue.is_empty()).then_some(0))
            };
            let Some(i) = pick else { break };
            let Some((cid, cat, with_categories)) = self.ra.as_mut().and_then(|r| r.queue.remove(i)) else { break };
            let run = self.ra.as_ref().map_or(0, |r| r.id);
            if !self.bg_refresh_pair(&cid, &cat, with_categories, run) {
                if let Some(r) = self.ra.as_mut() {
                    r.waiting.remove(&(cid, cat));
                    r.done += 1;
                }
            }
        }
        self.ra_status();
    }

    /// One list came back (or was skipped): when it is one of the run's, count it; start the next, report.
    fn ra_step(&mut self, key: &(String, String), failed: bool, in_run: bool) {
        let Some(r) = self.ra.as_mut() else { return };
        if in_run && r.waiting.remove(key) {
            r.done += 1;
            if failed {
                r.failed += 1;
            }
            if self.view.playing.is_some() {
                r.pause_until = Some(Instant::now() + RELOAD_ALL_PAUSE);
            }
        }
        self.pump_reload_all();
    }

    fn ra_status(&mut self) {
        let Some(r) = &self.ra else { return };
        let (now, peak) = self.http.as_ref().map_or((0, 0), |h| h.connections());
        let conns = |c: usize| format!("{c} connection{}", if c == 1 { "" } else { "s" });
        if r.waiting.is_empty() && r.queue.is_empty() && self.load.is_none() {
            let failed_any = r.failed > 0;
            let text = if r.failed == 0 {
                format!("Reload all finished \u{2014} {} lists refreshed (at most {} at once)", n(r.total), conns(peak))
            } else {
                format!("Reload all finished \u{2014} {} of {} lists refreshed, {} could not be (saved copies kept); at most {} at once", n(r.total - r.failed), n(r.total), n(r.failed), conns(peak))
            };
            self.ra = None;
            self.view.reload_all = false;
            self.set_status(&text, failed_any, Some(15));
        } else {
            let tail = if self.view.playing.is_some() { "; one list at a time while music plays" } else { "" };
            let text = format!("Reload all: {} of {} lists done\u{2026} ({} now, at most {}{tail})", n(r.done), n(r.total), conns(now), conns(peak));
            self.set_status(&text, false, None);
        }
    }

    /// Stop a Reload all run: queued lists are dropped and the ones in flight are cancelled (saved copies stay).
    fn cancel_reload_all(&mut self) {
        if self.ra_index.take().is_some() {
            // still reading the saved lists: nothing has started, and the answer is dropped when it arrives
            self.view.reload_all = false;
            self.set_status("Reload all cancelled", false, Some(6));
            return;
        }
        let Some(r) = self.ra.take() else { return };
        for ((c, k), job) in self.bg.iter() {
            if r.waiting.contains(&(c.clone(), k.clone())) {
                job.cancel.cancel();
            }
        }
        self.view.reload_all = false;
        self.set_status(&format!("Reload all cancelled \u{2014} {} of {} lists were done", n(r.done), n(r.total)), false, Some(6));
    }

    #[allow(clippy::too_many_arguments)]
    fn on_bg_done(&mut self, job: u64, run: u64, cid: String, cat: String, epoch: u64, cgen: u64, cats: Option<Vec<String>>, rows: Arc<Vec<Row>>, prepared: CatalogWork, complete: bool, error: String) {
        let failed = !complete || rows.is_empty();
        let key = (cid.clone(), cat.clone());
        // only the refresh that holds the key frees it; a cancelled one finishing late finds a newer one there
        if self.bg.get(&key).is_some_and(|b| b.id == job) {
            self.bg.remove(&key);
        }
        self.apply_bg_result(cid, cat, epoch, cgen, cats, rows, prepared, complete, error);
        let in_run = self.ra.as_ref().is_some_and(|r| r.id == run);
        self.ra_step(&key, failed, in_run);
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_bg_result(&mut self, cid: String, cat: String, epoch: u64, cgen: u64, cats: Option<Vec<String>>, rows: Arc<Vec<Row>>, prepared: CatalogWork, complete: bool, error: String) {
        if epoch != *self.epochs.get(&cid).unwrap_or(&0) || cgen != self.cache_gen {
            return;
        }
        let looking = self.view.current_service.as_deref() == Some(cid.as_str()) && self.view.current_category.as_deref() == Some(cat.as_str());
        let quiet = looking && !self.view.loading && !self.view.in_search;
        if !complete || rows.is_empty() {
            // A second background call was refused so the user's click keeps a slot. That is not a failed list.
            if error == st_host::messages::BACKGROUND_ALREADY {
                return;
            }
            let _ = error;
            if quiet {
                self.view.notice = "Showing saved stations \u{2014} refresh incomplete; use Retry".into();
                self.view.can_retry = true;
            }
            return;
        }
        if let Some(names) = cats {
            self.cat_mem.insert(cid.clone(), (Arc::new(names.clone()), Stamp::At(Instant::now())));
            self.save_categories(cid.clone(), names);
        }
        // Compare with the saved snapshot, not the screen: the screen's Now Playing text is filled in live.
        let unchanged = prepared.identical_to.as_ref().zip(self.mem.peek_rows(&cid, &cat)).is_some_and(|(old, current)| Arc::ptr_eq(old, &current));
        let arc = rows;
        self.mem.put_prepared(&cid, &cat, arc.clone(), Stamp::At(Instant::now()), prepared.cost);
        self.save_station_rows(cid, cat.clone(), arc.clone());
        if quiet {
            self.view.can_retry = false;
            self.view.notice.clear();
            if unchanged {
                self.set_status(&format!("{cat}: up to date ({} stations)", n(arc.len())), false, Some(5));
            } else {
                self.view.rows = arc.clone();
                self.view.rows_rev += 1;
                self.set_status(&format!("{cat}: refreshed ({} stations)", n(arc.len())), false, Some(5));
            }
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
            rows.extend(new.iter().skip(usize::from(first_is_repeat)).cloned());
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

    /// Options: Clear icon cache. Every regular file directly inside `icons/` goes except `.nobackup`.
    pub fn clear_icon_cache(&mut self) -> usize {
        let dir = self.d.files.root().join("icons");
        let mut count = 0;
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.filter_map(Result::ok) {
                let is_file = e.file_type().is_ok_and(|t| t.is_file());
                if is_file && e.file_name() != ".nobackup" && std::fs::remove_file(e.path()).is_ok() {
                    count += 1;
                }
            }
        }
        count
    }

    /// Options: Clear station cache. Memory and disk snapshots go, running background refreshes are discarded.
    pub fn clear_station_cache(&mut self) -> usize {
        self.cache_gen += 1;
        for (_, j) in self.bg.drain() {
            j.cancel.cancel();
        }
        self.mem.clear();
        self.cat_mem.clear();
        self.d.disk.clear_disk()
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
                    || a.last_publish.elapsed() >= ALL_PUBLISH_STALE)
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
            if lv != self.view.levels {
                self.view.levels = lv;
                changed = true;
            }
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
            Event::RowsDisk { hit: Some((rows, _, _)), .. } | Event::ListenerRows { rows, .. } => rows.len().max(1),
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
                            self.spawn_categories(svc, &cid, Method::UpdateCategories);
                        }
                    }
                    None => self.spawn_categories(svc, &cid, Method::UpdateCategories),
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
                        if self.view.categories.is_empty() {
                            self.view.categories_loading = false;
                            let msg = if result.message.is_empty() { "No categories returned".to_string() } else { result.message.clone() };
                            self.view.notice = format!("Unable to load {cid}: {}", self.redact(&msg));
                            self.view.can_retry = true;
                            let text = self.view.notice.clone();
                            self.set_status(&text, false, None);
                        }
                    }
                }
            }
            Event::RowsDisk { token, cid, cat, hit } => {
                if token.svc != self.svc_gen || token.view != self.view_gen {
                    return;
                }
                let title = self.title_of(&cid);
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
                        if !stamp.is_fresh() {
                            self.start_load(&cid, &cat, None, true, true);
                        }
                    }
                    None => {
                        let _ = title;
                        self.start_load(&cid, &cat, None, false, true);
                    }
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
            Event::Page { token, cid, rows, cost, status, message, errors, complete, last, retrying, repeated } => {
                self.pages_applied += 1;
                self.on_page(token, cid, rows, cost, status, message, errors, complete, last, retrying, repeated);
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
            Event::Resolved { lookup, row, result } => {
                if lookup == self.pb.lookup_gen {
                    self.on_resolved(row, result);
                }
            }
        }
    }

    fn publish_foreground(&mut self, last: bool) {
        let base = self.view.rows.len();
        self.view.rows = Arc::new(if last { std::mem::take(&mut self.live_buf) } else { self.live_buf.clone() });
        self.view.rows_append_base = base;
        self.view.rows_rev += 1;
        self.view.rows_append_rev = self.view.rows_rev;
        self.view.notice.clear();
    }

    #[allow(clippy::too_many_arguments)]
    fn on_page(&mut self, token: Token, cid: String, mut rows: Vec<Row>, cost: usize, status: Status, message: String, errors: Vec<String>, complete: bool, last: bool, retrying: bool, repeated: bool) {
        let Some(l) = &self.load else { return };
        if l.token.job != token.job || token.svc != self.svc_gen || token.view != self.view_gen {
            return;
        }
        let (retain, cacheable, category, search) = (l.retain, l.cacheable, l.category.clone(), l.search.clone());
        if let Some(l) = self.load.as_mut() {
            if repeated {
                l.note = "Paging stopped: a page repeated stations already listed".into();
            }
        }
        if cid == FAVORITES {
            self.overlay_songs(&mut rows);
        }
        let title = self.title_of(&cid);
        self.refresh_services();
        if retrying {
            let have = if retain { self.retain_buf.len() } else { self.view.rows.len() };
            self.set_status(&format!("Loaded {} stations; retrying next batch\u{2026}", n(have)), false, None);
            return;
        }
        if let Some(l) = self.load.as_mut() {
            l.cost += cost;
            l.partial |= !complete || !errors.is_empty();
            let room = 3usize.saturating_sub(l.errors.len());
            l.errors.extend(errors.iter().take(room).cloned());
        }
        let mut capped = false;
        // the last page may hold only stations already listed: the list collected so far still has to be shown
        if !rows.is_empty() || (last && !retain && self.live_buf.len() != self.view.rows.len()) {
            if retain {
                self.retain_buf.extend(rows);
                if self.retain_buf.len() > DISPLAY_CAP {
                    self.retain_buf.truncate(DISPLAY_CAP);
                    capped = true;
                }
            } else {
                // rows pile up in the live buffer; the window gets a new list when it has grown by an eighth (at least
                // 1,000) and at the end, so a catalog of 100,000 stations costs a few copies, not one per page
                self.live_buf.extend(rows);
                if self.live_buf.len() > DISPLAY_CAP {
                    self.live_buf.truncate(DISPLAY_CAP);
                    capped = true;
                }
                if last {
                    self.publish_foreground(true);
                }
            }
        }
        if capped {
            if let Some(l) = self.load.as_mut() {
                l.capped = true;
            }
        }
        if !last {
            let shown = if retain { self.retain_buf.len() } else { self.live_buf.len() };
            self.set_status(&format!("Loading {category}\u{2026} {} stations", n(shown)), false, None);
            return;
        }
        // completion: the job's own record goes first, then the payload is judged by every page, not only the last
        let Some(done) = self.load.take() else { return };
        self.view.loading = false;
        self.view.can_cancel = false;
        self.live_buf = Vec::new();
        let ok = matches!(status, Status::Ok | Status::Empty | Status::Partial);
        let incomplete = done.partial || done.capped || !ok;
        let errors = done.errors;
        let derived = self.meta(&cid).and_then(|m| m.listeners_category)
            .is_some_and(|cat| search.is_none() && self.view.current_category.as_deref() == Some(cat.as_str()));
        let final_rows: Arc<Vec<Row>> = if retain && ok && !incomplete {
            let v = Arc::new(std::mem::take(&mut self.retain_buf));
            if !derived {
                self.view.rows = v.clone();
                self.view.rows_rev += 1;
            }
            v
        } else {
            self.view.rows.clone()
        };
        if !ok {
            let m = self.redact(&message);
            if !self.view.rows.is_empty() {
                self.view.notice = format!("Showing saved stations \u{2014} {cid}: {m}");
            } else {
                self.view.notice = format!("Unable to load {cid}: {m}");
            }
            self.view.can_retry = true;
            self.set_status(&format!("\u{26a0} {}", self.view.notice.clone()), true, None);
            return;
        }
        if incomplete {
            let first: Vec<String> = errors.iter().take(3).cloned().collect();
            let listeners = self.meta(&cid).and_then(|m| m.listeners_category);
            let derived = search.is_none() && listeners.is_some() && self.view.current_category == listeners;
            let txt = if derived && final_rows.is_empty() {
                // nothing is on screen: the listeners view cannot be made from a part of the list
                format!("Partial list: {} stations loaded, so the stations with listeners cannot be listed. {}", n(self.retain_buf.len()), first.join(" "))
            } else {
                format!("Partial list: {} stations. Saved complete list retained. {}", n(final_rows.len()), first.join(" "))
            };
            self.view.can_retry = true;
            self.view.notice = txt.clone();
            self.set_status(&txt, false, None);
            return;
        }
        if final_rows.is_empty() {
            self.view.notice = if message.is_empty() || message == "no results" { self.empty_message() } else { message.clone() };
        }
        let status_text = match &search {
            Some(q) => format!("{} results \u{2014} {title}: \u{201c}{q}\u{201d}", n(final_rows.len())),
            None => {
                let mut t = format!("Loaded {} stations from {title}", n(final_rows.len()));
                if !message.is_empty() && message != "no results" {
                    t.push_str(&format!(" ({message})"));
                }
                if !done.note.is_empty() {
                    t.push(' ');
                    t.push_str(&done.note);
                }
                t
            }
        };
        self.set_status(&status_text, false, None);
        if cid == FAVORITES && self.hunt.wanted {
            self.start_song_hunt();
        }
        if cacheable && cid != FAVORITES && cid != LOCAL && search.is_none() {
            if token.cgen == self.cache_gen {
                self.mem.put_prepared(&cid, &category, final_rows.clone(), Stamp::At(Instant::now()), done.cost);
                self.save_station_rows(cid.clone(), category, final_rows.clone());
            }
            if derived {
                self.prepare_listeners(vec![final_rows]);
            }
        }
    }

    // ------------------------------------------------------------------ presence and notifications

    /// Tests supply their own connection to a fake Discord.
    pub fn set_discord_connector(&mut self, f: Arc<dyn Fn() -> discord::Connector + Send + Sync>) {
        self.discord_connector = Some(f);
    }

    /// Follow the `discord_rpc` setting: build the presence when it is on, close it when it is off.
    fn sync_discord(&mut self, announce: bool) {
        let on = self.d.settings.get_bool("discord_rpc", false);
        match (on, self.discord.is_some()) {
            (true, false) => {
                let conn = match &self.discord_connector {
                    Some(f) => f(),
                    None => discord::system_connector(),
                };
                self.discord = Some(DiscordPresence::new(discord::APP_ID, conn));
                // turning it on while something plays shows it at once
                if let Some(p) = self.view.playing.clone().filter(|_| announce) {
                    let details = if p.row.playing.is_empty() { p.row.title.clone() } else { p.row.playing.clone() };
                    self.discord_queue(DiscordAction::Update { details, state: p.row.title.clone(), reset: true });
                }
            }
            (false, true) => {
                if let Some(d) = self.discord.take() {
                    d.close();
                }
                self.discord_throttle.drop_pending();
            }
            _ => {}
        }
    }

    fn discord_queue(&mut self, action: DiscordAction) {
        if self.discord.is_none() {
            self.discord_throttle.drop_pending();
            return;
        }
        if let Some(a) = self.discord_throttle.queue(action, Instant::now()) {
            self.discord_write(a);
        }
    }

    fn discord_write(&self, a: DiscordAction) {
        if let Some(d) = &self.discord {
            match a {
                DiscordAction::Update { details, state, reset } => d.update(&details, &state, reset),
                DiscordAction::Clear => d.clear(),
            }
        }
    }

    fn discord_tick(&mut self) {
        self.sync_discord(true);
        if let Some(a) = self.discord_throttle.due(Instant::now()) {
            self.discord_write(a);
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
        self.discord_tick();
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

    fn apply_now_playing(&mut self, title: &str) {
        let t = self.redact(title);
        let station = self.view.playing.as_ref().map(|p| p.row.title.clone()).unwrap_or_default();
        if self.last_notified != t {
            self.last_notified = t.clone();
            self.notify(&t, &station);
        }
        self.discord_queue(DiscordAction::Update { details: t.clone(), state: station, reset: false });
        if let Some(p) = self.view.playing.as_ref() {
            let entry = crate::songlog::SongEntry {
                song: t.clone(),
                station: p.row.title.clone(),
                source: self.title_of(&p.source),
                cid: p.source.clone(),
                url: p.row.url.clone(),
                listformat: p.row.listformat.clone(),
                at: crate::songlog::now_secs(),
            };
            // a new entry is dropped only when both the song and the station equal the newest entry
            if !self.song_history.first().is_some_and(|f| f.song == entry.song && f.station == entry.station) {
                self.song_history.push(entry);
                self.song_rev += 1;
                self.save_songs();
            }
        }
        if let Some(p) = &mut self.view.playing {
            p.row.playing = t.clone();
        }
        // the playing row's Now Playing cell
        if let Some(url) = self.view.playing.as_ref().map(|p| p.row.url.clone()) {
            self.patch_rows_playing(&[(url, t)]);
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
                let in_favs = self.view.current_service.as_deref() == Some(FAVORITES) && self.view.current_category.as_deref() == Some("Favorites");
                if !now && in_favs {
                    if !self.drop_row_in_place(&row.url) {
                        let rows = self.d.bookmarks.list("Favorites", None);
                        self.view.rows = Arc::new(rows);
                        self.view.rows_rev += 1;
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
        if let Some(d) = self.discord.take() {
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

    #[cfg(feature = "desktop")]
    pub(crate) fn retry_saves(&mut self) {
        // songs heard while the saved history could not be read: one more try before the program ends
        if self.history_unread && !self.history_loading && self.song_rev != 0 {
            let loaded = crate::songlog::load(self.d.files.root());
            self.take_history(loaded);
        }
        self.d.files.retry_failed();
        self.songs_saver.retry_failed(&self.cache);
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn unsaved_work(&self) -> bool {
        // queues the settings.json that no longer holds a moved credential, so that a close waits for it too
        let _ = self.d.settings.finish_moves();
        self.transfer_pending != 0 || (self.history_loading && self.song_rev != 0)
            || self.d.files.unsaved() || self.songs_saver.unsaved()
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn begin_shutdown(&mut self) -> Receiver<()> {
        self.cancel_for_shutdown();
        self.shut_down_pools();
        let player = self.d.player.clone();
        let (tx, rx) = sync_channel(1);
        let _ = std::thread::Builder::new().name("audio-shutdown".into()).spawn(move || {
            player.shutdown();
            let _ = tx.send(());
        });
        rx
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn cache_idle(&self) -> bool {
        self.cache.wait_idle(Duration::ZERO)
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
                let _ = crate::songlog::save(self.d.files.root(), &self.song_history.snapshot(), self.song_rev);
            }
        }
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

    /// Test hook: a job on the cache pool, the one the song history is saved on (`Err` when its queue is full).
    #[doc(hidden)]
    pub fn cache_pool_submit(&self, job: impl FnOnce() + Send + 'static) -> Result<(), &'static str> {
        self.cache.submit(0, job)
    }
}

/// A list that could not be cached is said with the other save failures (plan 6.3, A-183). A write refused because
/// the cache was cleared meanwhile is not one.
// ------------------------------------------------------------------ playback

/// Where the station on the player line stands (plan 5.5).
enum Phase {
    Stopped,
    /// Its address is being looked up; the engine has not been given it. `retry`: this is a try after a drop (D57).
    Resolving { retry: bool },
    /// The engine has been given it and has not opened it yet. `original` is the row as picked, which History records.
    Connecting { original: Row, since: Instant },
    /// The engine opened it. `since` is when it was given to the engine.
    Playing { since: Instant },
    /// It dropped after it had sound and is started again at `due`.
    Waiting { due: Instant },
}

/// A station the engine holds while another one has the player line: it gets the line back when the other one never
/// replaces it in the engine.
struct Held {
    station: Playing,
    text: String,
    /// `Connecting` or `Playing`.
    phase: Phase,
    heard: bool,
    retries: u8,
}

/// The playback state. Two numbers tell late answers apart: `lookup_gen` names the newest request (a lookup answers
/// with the one it was started under), `engine_gen` is the one the engine was last given a station under (its
/// snapshot carries it). A pick that is still being looked up moves only the first, so the station the engine holds
/// can still open, be recorded and take the line back.
struct Playback {
    phase: Phase,
    lookup_gen: u64,
    engine_gen: u64,
    /// While `Resolving`: the station the engine holds. While `Connecting`: the opened station a refused switch
    /// leaves playing (D53). Otherwise none.
    held: Option<Held>,
    /// The station on the line has produced sound, so a drop may be tried again.
    heard: bool,
    /// How many times the current drop has been tried again (0 to 5).
    retries: u8,
    /// The audio engine was still starting when last looked at; `sync_engine` watches until it is up or has failed.
    engine_starting: bool,
}

impl Playback {
    fn new(engine_starting: bool) -> Playback {
        Playback { phase: Phase::Stopped, lookup_gen: 0, engine_gen: 0, held: None, heard: false, retries: 0, engine_starting }
    }
}

/// Seconds a dropped stream waits before each of its five tries (D57).
const RETRY_DELAYS_MS: [u64; 5] = [2_000, 4_000, 8_000, 15_000, 30_000];

fn retriable_stream(url: &str) -> bool {
    let u = url.to_ascii_lowercase();
    u.starts_with("http://") || u.starts_with("https://") || u.starts_with("icy://") || u.starts_with("mmsh://")
}

/// What the status line says when a station has ended for good; the flag is "this is an error" (plan 5.5, D57).
fn end_text(reason: &str, exhausted: bool) -> (String, bool) {
    if reason.is_empty() {
        return ("Playback ended".into(), false);
    }
    let extra = if exhausted { " - press Play to try again" } else { "" };
    (format!("\u{26a0} Stream unavailable: {reason}{extra}"), true)
}

/// Why the engine is not playing: its own failure when it has gone, else the stream's error.
fn stream_error(snap: &st_player::Snapshot) -> &str {
    if snap.state == EngineState::Failed { &snap.engine_error } else { &snap.error }
}

impl Controller {
    /// While the audio engine starts, watch for its answer. When it has failed: show the label and the status once, and
    /// a station that was queued behind the start fails like any failed play. True when something on screen changed.
    fn sync_engine(&mut self) -> bool {
        if !self.pb.engine_starting {
            return false;
        }
        let snap = self.d.player.snapshot();
        match snap.state {
            EngineState::Starting => false,
            EngineState::Ready => {
                self.pb.engine_starting = false;
                false
            }
            EngineState::Failed => {
                self.pb.engine_starting = false;
                self.view.no_engine = Some(snap.engine_error.clone());
                // a station still being looked up reaches `start_playback` later, which then fails on its own
                let queued = !matches!(self.pb.phase, Phase::Stopped | Phase::Resolving { .. });
                self.set_status(&no_engine_text(&snap.engine_error), queued, None);
                if queued {
                    self.pb.held = None;
                    self.pb.phase = Phase::Stopped;
                    self.view.playing = None;
                    self.view.player_text = "Connection failed".into();
                    self.view.stream_info.clear();
                    self.discord_queue(DiscordAction::Clear);
                }
                true
            }
        }
    }

    /// The station that has opened in the engine, whatever the player line is asking for now.
    #[cfg(feature = "desktop")]
    pub(crate) fn accepted_station(&self) -> Option<&Playing> {
        match self.pb.phase {
            Phase::Playing { .. } | Phase::Waiting { .. } => self.view.playing.as_ref(),
            Phase::Stopped => None,
            Phase::Resolving { .. } | Phase::Connecting { .. } => self.pb.held.as_ref().filter(|h| matches!(h.phase, Phase::Playing { .. })).map(|h| &h.station),
        }
    }

    fn source_of(&self, row: &Row) -> String {
        if row.url.starts_with("audioaddict://") {
            return "audioaddict".into();
        }
        if let Some(s) = &row.source {
            if self.d.host.meta(s).is_some() {
                return s.clone();
            }
        }
        if row.url.contains("radiotime.com") && self.d.host.meta("tunein").is_some() {
            return "tunein".into();
        }
        self.view.current_service.clone().unwrap_or_default()
    }

    pub fn play(&mut self, row: &Row) {
        self.request(row, false);
    }

    /// A station is asked for: by the user, or (`retry`) as a try after a drop.
    fn request(&mut self, row: &Row, retry: bool) {
        let Some(mut row) = station_row(&row.to_value(), false, None).or_else(|| station_row(&row.to_value(), true, None)) else {
            // a try that cannot start is abandoned; a click on a bad row leaves whatever is playing
            if retry {
                self.stop();
            }
            self.set_status("\u{26a0} Unsupported station URL", true, None);
            return;
        };
        let source = self.source_of(&row);
        // the row keeps where it came from: a try, Play with nothing selected and History must not ask the service
        // that happens to be on screen later
        if row.source.is_none() && st_core::security::valid_id(&source) {
            row.source = Some(source.clone());
        }
        self.supersede(retry);
        let needs = self.meta(&source).is_some_and(|m| m.needs_resolve);
        self.view.playing = Some(Playing { row: row.clone(), source: source.clone() });
        if needs {
            self.look_up(row, source, retry);
        } else {
            self.start_playback(row.clone(), &row, retry);
        }
    }

    /// Play an Open Location URL (syntax and scheme checked only, no address gate).
    pub fn open_location(&mut self, url: &str) -> Result<(), String> {
        let url = url.trim();
        if !valid_url(url, false, false, false) {
            return Err("Enter a valid stream URL (http, https, icy or mmsh)".into());
        }
        let mut row = Row::make(&redact_url(url), url);
        row.source = self.view.current_service.clone().filter(|s| st_core::security::valid_id(s));
        self.supersede(false);
        self.view.playing = Some(Playing { row: row.clone(), source: self.view.current_service.clone().unwrap_or_default() });
        self.start_playback(row.clone(), &row, false);
        Ok(())
    }

    /// A new request takes the player line: a running lookup is dropped, and the station the engine holds (playing, or
    /// still connecting) is kept so that a request which never reaches the engine can give the line back to it. A
    /// station that waits for a try is not playing, so it is not kept. A request by the user starts the try count anew.
    fn supersede(&mut self, retry: bool) {
        self.cancel_lookup();
        match std::mem::replace(&mut self.pb.phase, Phase::Stopped) {
            phase @ (Phase::Connecting { .. } | Phase::Playing { .. }) => {
                // an opened station under a connecting one has left the engine already; only the newer one is kept
                let text = self.view.player_text.clone();
                self.pb.held = self.view.playing.clone().map(|station| Held { station, text, phase, heard: self.pb.heard, retries: self.pb.retries });
            }
            // the station the engine holds was kept when that lookup began
            Phase::Resolving { .. } => {}
            Phase::Waiting { .. } | Phase::Stopped => self.pb.held = None,
        }
        if !retry {
            self.pb.heard = false;
            self.pb.retries = 0;
        }
    }

    fn cancel_lookup(&mut self) {
        self.resolve_cancel.cancel();
        self.playback.discard_pending();
        self.resolve_cancel = CancelToken::new();
        self.pb.lookup_gen += 1;
    }

    fn look_up(&mut self, row: Row, source: String, retry: bool) {
        self.pb.phase = Phase::Resolving { retry };
        self.view.player_text = format!("Resolving {}\u{2026}", row.title);
        self.set_status(&format!("Resolving {}\u{2026}", row.title), false, None);
        let host = self.d.host.clone();
        let tx = self.resolve_tx.clone();
        let cancel = self.resolve_cancel.clone();
        let lookup = self.pb.lookup_gen;
        let job = move || {
            if cancel.is_cancelled() {
                return;
            }
            let mut call = Call::new(&source, Method::ResolveUrl);
            call.row = Some(row.clone());
            call.timeout = RESOLVE_TIMEOUT;
            call.cancel = Some(cancel.clone());
            let result = call_asking_again(&host, &call, &cancel);
            if !cancel.is_cancelled() {
                let _ = tx.send(Event::Resolved { lookup, row, result });
            }
        };
        if self.playback.submit(0, job).is_err() {
            // nothing is looking the station up, so nothing may keep waiting for it
            self.not_started(retry, crate::pool::QUEUE_FULL, "Stopped");
        }
    }

    /// The answer of the lookup that is waited for.
    fn on_resolved(&mut self, row: Row, result: st_core::CallResult<CallData>) {
        let Phase::Resolving { retry } = self.pb.phase else { return };
        self.refresh_services();
        match result.data {
            Some(CallData::Resolved(r)) if result.ok() => {
                let mut played = row.clone();
                played.url = r.url.clone();
                self.start_playback(played, &row, retry);
            }
            _ => {
                let msg = if result.message.is_empty() { "Unable to resolve station".to_string() } else { self.redact(&result.message) };
                self.not_started(retry, &format!("\u{26a0} {msg}"), "Connection failed");
            }
        }
    }

    /// Hand the station to the engine. `original` is the row as picked; `to_play` carries the address to open.
    fn start_playback(&mut self, to_play: Row, original: &Row, retry: bool) {
        let local = self.view.playing.as_ref().and_then(|p| self.meta(&p.source)).is_some_and(|m| m.local_files);
        if !valid_url(&to_play.url, false, false, local) {
            self.not_started(retry, "\u{26a0} This station did not resolve to a supported network stream", "Connection failed");
            return;
        }
        let generation = self.pb.lookup_gen;
        if !self.d.player.play(&to_play.url, local, generation) {
            let e = self.d.player.error();
            let msg = self.redact(if e.is_empty() { "Audio playback is unavailable" } else { &e });
            // an engine that has gone cannot be tried again
            let retry = retry && self.d.player.snapshot().state != EngineState::Failed;
            self.not_started(retry, &format!("\u{26a0} {msg}"), "Connection failed");
            return;
        }
        self.pb.engine_gen = generation;
        // the engine has dropped a station that was still connecting; one that plays stays until this one opens
        if !matches!(self.pb.held, Some(Held { phase: Phase::Playing { .. }, .. })) {
            self.pb.held = None;
        }
        self.pb.phase = Phase::Connecting { original: original.clone(), since: Instant::now() };
        self.view.player_text = format!("Connecting — {}", original.title);
        self.set_status(&format!("Connecting to {}", original.title), false, None);
        self.sync_play_start();
    }

    /// The request did not reach the engine (`status` says why). A try waits for its next one (D57) and after the
    /// fifth ends for good; a pick gives the line back to the station the engine holds, or leaves `line` on it.
    fn not_started(&mut self, retry: bool, status: &str, line: &str) {
        if retry {
            if !self.schedule_retry() {
                self.end_stream(status.trim_start_matches("\u{26a0} "), line);
            }
            return;
        }
        self.set_status(status, true, None);
        if !self.give_back() {
            self.view.player_text = line.into();
            self.view.stream_info.clear();
        }
    }

    /// The station the engine holds takes the player line back; true when there was one.
    fn give_back(&mut self) -> bool {
        match self.pb.held.take() {
            Some(held) => {
                self.view.playing = Some(held.station);
                self.view.player_text = held.text;
                self.pb.phase = held.phase;
                self.pb.heard = held.heard;
                self.pb.retries = held.retries;
                true
            }
            None => {
                self.view.playing = None;
                self.pb.phase = Phase::Stopped;
                false
            }
        }
    }

    /// Follow the engine while a station connects: opened, refused, or not opened. True when something changed.
    fn sync_play_start(&mut self) -> bool {
        let snap = self.d.player.snapshot();
        if snap.generation != self.pb.engine_gen {
            return false;
        }
        let opened = snap.accepted && !snap.retained_playback;
        match &self.pb.phase {
            Phase::Resolving { .. } => opened && self.held_opened(),
            Phase::Connecting { original, since } => {
                let (original, since) = (original.clone(), *since);
                if opened {
                    self.pb.held = None;
                    self.pb.phase = Phase::Playing { since };
                    self.accept_playback(&original);
                    return true;
                }
                let failed = !snap.error.is_empty() && (snap.retained_playback || !snap.playing) || (!snap.playing && since.elapsed() > Duration::from_secs(1));
                if failed {
                    self.connect_failed(&snap);
                }
                failed
            }
            _ => false,
        }
    }

    /// The station that was connecting when another one was picked has opened while that one is looked up: it is what
    /// sounds now, so History, the pop-up and presence get it, and the line stays with the pick.
    fn held_opened(&mut self) -> bool {
        let Some(held) = &mut self.pb.held else { return false };
        let Phase::Connecting { original, since } = &held.phase else { return false };
        let (original, since) = (original.clone(), *since);
        held.phase = Phase::Playing { since };
        let source = held.station.source.clone();
        self.last_np.clear();
        self.record_start(&original, &source);
        true
    }

    /// The engine did not open the station on the line. A refused switch leaves the earlier station playing, so it
    /// takes the line back (D53); a stream that had sound is tried again (D57); anything else ends.
    fn connect_failed(&mut self, snap: &st_player::Snapshot) {
        if snap.retained_playback && self.pb.held.is_some() {
            self.give_back();
            let error = if snap.error.is_empty() { "Audio playback is unavailable" } else { &snap.error };
            self.set_status(&format!("\u{26a0} {}", self.redact(error)), true, None);
            return;
        }
        self.pb.held = None;
        if !self.schedule_retry() {
            self.end_stream(stream_error(snap), "Connection failed");
        }
    }

    fn accept_playback(&mut self, original: &Row) {
        self.last_np.clear();
        let source = self.view.playing.as_ref().map(|p| p.source.clone()).unwrap_or_default();
        self.record_start(original, &source);
    }

    /// A station has opened: History, the pop-up and presence (plan 5.5).
    fn record_start(&mut self, original: &Row, source: &str) {
        let mut hist = original.clone();
        hist.playing.clear();
        if hist.source.is_none() {
            hist.source = Some(source.to_string()).filter(|s| st_core::security::valid_id(s));
        }
        if let Err(e) = self.d.bookmarks.add_history(&hist) {
            let m = self.redact(&e.to_string());
            self.set_status(&format!("\u{26a0} {m}"), true, None);
        }
        self.last_notified.clear();
        let blurb = [original.genre.as_str(), original.description.as_str()].into_iter().find(|t| !t.is_empty()).unwrap_or("Now playing").to_string();
        self.notify(&original.title, &blurb);
        self.sync_discord(false);
        let state = if original.genre.is_empty() { "Internet radio".to_string() } else { original.genre.clone() };
        self.discord_queue(DiscordAction::Update { details: original.title.clone(), state, reset: true });
        if self.view.current_category.as_deref() == Some("History") && self.view.current_service.as_deref() == Some(FAVORITES) {
            // History refreshes on play
            let rows = self.d.bookmarks.list("History", None);
            self.view.rows = Arc::new(rows);
            self.view.rows_rev += 1;
        }
    }

    pub fn stop(&mut self) {
        self.cancel_lookup();
        // nothing the engine still reports belongs to a station from here on
        self.pb.engine_gen = self.pb.lookup_gen;
        self.pb.phase = Phase::Stopped;
        self.pb.held = None;
        self.pb.heard = false;
        self.pb.retries = 0;
        self.d.player.stop();
        self.view.player_text = "Stopped".into();
        self.view.stream_info.clear();
        self.view.playing = None;
        self.last_np.clear();
        self.set_status("Stopped", false, None);
        self.discord_queue(DiscordAction::Clear);
    }

    /// The app is closing: no lookup answer, try or engine report is acted on any more. The engine is stopped by the caller.
    fn forget_playback(&mut self) {
        self.pb.engine_starting = false; // the player reports itself stopped from here on; that is not a failed start
        self.cancel_lookup();
        self.pb.engine_gen = self.pb.lookup_gen;
        self.pb.phase = Phase::Stopped;
        self.pb.held = None;
    }

    /// A network stream that had sound is started again after 2, 4, 8, 15 and 30 s and stays the current station
    /// while it waits. A station that never played is not. True when a try is now waiting.
    fn schedule_retry(&mut self) -> bool {
        let Some(playing) = self.view.playing.as_ref() else { return false };
        if !self.pb.heard || !retriable_stream(&playing.row.url) || self.pb.retries >= 5 {
            return false;
        }
        let title = playing.row.title.clone();
        let n = self.pb.retries;
        self.pb.retries += 1;
        self.pb.held = None;
        self.pb.phase = Phase::Waiting { due: Instant::now() + Duration::from_millis(RETRY_DELAYS_MS[n as usize]) };
        self.view.player_text = format!("Reconnecting - {title}");
        self.set_status(&format!("Stream interrupted - trying again ({} of 5)...", n + 1), false, Some(6));
        true
    }

    /// Make a waiting try due now (test hook).
    pub fn hurry_retry(&mut self) {
        if let Phase::Waiting { due } = &mut self.pb.phase {
            *due = Instant::now();
        }
    }

    /// The station on the line has ended and is not tried again: stop the engine, clear the line (`line` stays on
    /// it) and say why.
    fn end_stream(&mut self, reason: &str, line: &str) {
        let exhausted = self.pb.heard && self.pb.retries >= 5;
        self.view.playing = None;
        self.d.player.stop();
        self.view.player_text = line.into();
        self.view.stream_info.clear();
        self.pb.phase = Phase::Stopped;
        self.pb.held = None;
        self.pb.heard = false;
        self.pb.retries = 0;
        self.discord_queue(DiscordAction::Clear);
        let (text, error) = end_text(&self.redact(reason), exhausted);
        self.set_status(&text, error, None);
    }

    /// The playback part of the 1 s poll: start a try that is due, then follow the station that plays. Only values of
    /// the generation the engine was given this station under are read, so another station's titles never land here.
    fn poll_playback(&mut self) {
        if let Phase::Waiting { due } = self.pb.phase {
            if Instant::now() >= due {
                if let Some(row) = self.view.playing.as_ref().map(|p| p.row.clone()) {
                    self.request(&row, true);
                }
            }
        }
        let Phase::Playing { since } = self.pb.phase else { return };
        let snap = self.d.player.snapshot();
        if snap.generation != self.pb.engine_gen {
            return;
        }
        if snap.heard {
            self.pb.heard = true;
        }
        if snap.playing {
            self.show_stream(&snap);
            if self.pb.retries > 0 && since.elapsed() > Duration::from_secs(20) {
                self.pb.retries = 0;
            }
        } else if since.elapsed() > Duration::from_secs(1) && !self.schedule_retry() {
            self.end_stream(stream_error(&snap), "Stopped");
        }
    }

    /// The player line and the stream label of a station that plays, and its song when that changed.
    fn show_stream(&mut self, snap: &st_player::Snapshot) {
        let np = snap.icy_title.clone();
        let title = self.view.playing.as_ref().map(|p| p.row.title.clone()).unwrap_or_default();
        let codec = snap.codec.replace("mpeg", "mp3").replace("float", "");
        let codec = codec.trim().to_string();
        let meta = [if snap.bitrate_kbps > 0 { format!("{}k", snap.bitrate_kbps) } else { String::new() }, codec].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" / ");
        let shown = if np.is_empty() { title } else { np.clone() };
        self.view.player_text = match snap.buffer_percent {
            Some(b) if b < 100 => format!("Buffering \u{2014} {shown}"),
            _ if !meta.is_empty() => format!("{shown}   -   {meta}"),
            _ => format!("Connecting \u{2014} {shown}"),
        };
        self.view.stream_info = match snap.buffer_percent {
            Some(b) if b < 100 && !meta.is_empty() => format!("\u{25b6} {meta} \u{b7} buffer {b}%"),
            Some(b) if b < 100 => format!("\u{25b6} buffer {b}%"),
            _ if !meta.is_empty() => format!("\u{25b6} {meta}"),
            _ => "\u{25b6}".into(),
        };
        if np != self.last_np {
            self.last_np = np.clone();
            if !np.is_empty() {
                self.apply_now_playing(&np);
            }
        }
    }
}

fn note_cache_save(files: &st_store::files::Files, cid: &str, saved: st_store::Result<()>) {
    if let Err(e) = saved {
        let why = e.to_string();
        if why != st_store::cache::CLEARED {
            files.record_error(format!("Cache save for {cid} failed: {why}"));
        }
    }
}

#[allow(dead_code)]
fn _unused(_: &Bookmarks) {}
