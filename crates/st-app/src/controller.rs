//! The application controller (plan 5, 9.3): state, commands and the result messages of the background jobs.
//! Only the UI thread mutates it; workers post `Event`s on one channel that `pump` drains. Every message carries the
//! token of its own operation, so a stale completion can never replace a newer view.

use crate::presence::{self, Action as PresenceAction, Presence, Throttle};
use crate::list_providers::{BookmarksProvider, LocalProvider, FAVORITES, LOCAL};
use crate::memcache::{MemCache, Stamp, row_cost};
use crate::pool::Pool;

mod browse;
mod category;
mod closing;
mod events;
mod favorites;
mod outward;
mod pager;
mod playback;
mod refresh;
mod search;
mod setup;
mod songtitles;
mod stored;
mod transfer;
pub use setup::{arrange_categories, SettingsOptions};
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
    pub categories_rev: u64,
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
    RowsDisk { token: Token, cid: String, cat: String, for_listeners: bool, hit: Option<(Vec<Row>, f64, usize)> },
    ListenerRows { token: Token, rows: Vec<Row> },
    /// The All category with the newer category snapshots merged in, made from `base`.
    AllUnion { token: Token, base: Arc<Vec<Row>>, rows: Vec<Row>, said: String },
    Page { token: Token, cid: String, rows: Vec<Row>, cost: usize, status: Status, message: String, errors: Vec<String>, complete: bool, last: bool, retrying: bool },
    Resolved { lookup: u64, row: Row, result: st_core::CallResult<CallData> },
    Transfer(transfer::TransferKind, transfer::TransferDone),
    AllPage { view: u64, cid: String, rows: Vec<Row>, status: Status, message: String, errors: Vec<String>, complete: bool, last: bool },
    /// The saved lists a Reload all run was waiting for, with the open list at the time of the request.
    ReloadIndex { id: u64, current: (Option<String>, Option<String>), pairs: Vec<(String, String)> },
    BgDone { job: u64, run: u64, cid: String, cat: String, epoch: u64, cgen: u64, cats: Option<Vec<String>>, rows: Arc<Vec<Row>>, prepared: CatalogWork, complete: bool, cancelled: bool, error: String },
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
    /// `view.rows_rev` of the list this load last put on screen: another revision means a row was removed in place.
    shown_rev: u64,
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
        others.sort_by_cached_key(|e| e.title.to_lowercase());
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

    /// The 1 s status poll: playback text, the end-of-stream check and the writer's error list.
    /// True when anything on screen changed.
    pub fn tick_1s(&mut self) -> bool {
        let mut changed = self.sync_engine();
        changed |= self.sync_play_start();
        self.bg_secs += 1;
        if self.ra.is_some() {
            let status_seq = self.view.status.seq;
            let reload_all = self.view.reload_all;
            self.pump_reload_all();
            changed |= self.view.status.seq != status_seq || self.view.reload_all != reload_all;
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
        changed |= self.poll_playback();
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
            changed = true;
        }
        changed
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
}
