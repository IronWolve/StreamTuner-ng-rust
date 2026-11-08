//! The application controller (plan 5, 9.3): state, commands and the result messages of the background jobs.
//! Only the UI thread mutates it; workers post `Event`s on one channel that `pump` drains. Every message carries the
//! token of its own operation, so a stale completion can never replace a newer view.

use crate::list_providers::{BookmarksProvider, LocalProvider, FAVORITES, LOCAL};
use crate::memcache::{MemCache, Stamp};
use crate::pool::Pool;
use serde_json::Value;
use st_core::compat::thousands;
use st_core::security::{redact_text, redact_url, valid_url};
use st_core::{station_row, Row, Status};
use st_host::{Call, CallData, Method, OptionSource, PluginHost, PluginState, ProviderMeta};
use st_net::{CancelToken, HttpService};
use st_player::Player;
use st_store::cache::{DiskCache, Payload, CATEGORIES_KEY};
use st_store::files::Files;
use st_store::lists::{Bookmarks, LocalStations};
use st_store::secrets::Secrets;
use st_store::settings::Settings;
use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const LISTENERS_CATEGORY: &str = "\u{2605} With Listeners";
const DISPLAY_CAP: usize = 100_000;
const LOAD_TIMEOUT: Duration = Duration::from_secs(45);
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(12);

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
    pub status: StatusLine,
    pub search_text: String,
    pub search_scope: SearchScope,
    pub playing: Option<Playing>,
    pub player_text: String,
    pub stream_info: String,
    pub volume: u8,
    pub normalize: bool,
    pub no_engine: Option<String>,
    pub levels: Option<[f32; 4]>,
    pub visualization: String,
    pub extra_columns: Vec<st_core::ExtraColumn>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Token {
    svc: u64,
    view: u64,
    job: u64,
}

enum Event {
    CatsDisk { svc: u64, cid: String, hit: Option<(Vec<String>, f64)> },
    Cats { svc: u64, cid: String, result: st_core::CallResult<CallData>, fresh: bool },
    RowsDisk { token: Token, cid: String, cat: String, hit: Option<(Vec<Row>, f64)> },
    Page { token: Token, cid: String, rows: Vec<Row>, status: Status, message: String, errors: Vec<String>, complete: bool, last: bool, retrying: bool },
    Resolved { play_gen: u64, row: Row, result: st_core::CallResult<CallData> },
}

struct LoadHandle {
    token: Token,
    cancel: CancelToken,
    cid: String,
    category: String,
    search: Option<String>,
    retain: bool,
    cacheable: bool,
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
    tx: Sender<Event>,
    rx: Receiver<Event>,
    work: Pool,
    playback: Pool,
    cache: Pool,
    io: Pool,
    mem: MemCache,
    cat_mem: HashMap<String, (Arc<Vec<String>>, Stamp)>,
    svc_gen: u64,
    view_gen: u64,
    play_gen: u64,
    job_seq: u64,
    load: Option<LoadHandle>,
    retain_buf: Vec<Row>,
    play_started: Option<Instant>,
    pending_play: bool,
    last_np: String,
    pub song_history: Vec<(String, String)>,
    meter_on: bool,
    status_expires: Option<Instant>,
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

fn n(x: usize) -> String {
    thousands(x as u64)
}

impl Controller {
    pub fn new(d: Deps) -> Controller {
        let (tx, rx) = channel();
        let io_threads = d.settings.get_int("io_threads", 4).clamp(1, 32) as usize;
        let volume = d.settings.get_int("volume", 70).clamp(0, 100) as u8;
        let normalize = d.settings.get_bool("normalize", false);
        d.player.set_volume(volume as i32);
        d.player.set_normalize(normalize);
        let visualization = d.settings.get_str("visualization", "vu");
        let no_engine = if d.player.available() { None } else { Some(d.player.error()) };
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
            status: StatusLine::default(),
            search_text: String::new(),
            search_scope: SearchScope::ThisSource,
            playing: None,
            player_text: "Stopped".into(),
            stream_info: String::new(),
            volume,
            normalize,
            no_engine: no_engine.clone(),
            levels: None,
            visualization,
            extra_columns: Vec::new(),
        };
        let mut c = Controller {
            d,
            tx,
            rx,
            work: Pool::new("work", 8),
            playback: Pool::new("playback", 2),
            cache: Pool::new("cache", 1),
            io: Pool::new("io", io_threads),
            mem: MemCache::new(),
            cat_mem: HashMap::new(),
            svc_gen: 0,
            view_gen: 0,
            play_gen: 0,
            job_seq: 0,
            load: None,
            retain_buf: Vec::new(),
            play_started: None,
            pending_play: false,
            last_np: String::new(),
            song_history: Vec::new(),
            meter_on: false,
            status_expires: None,
            view,
        };
        c.refresh_services();
        if let Some(e) = no_engine {
            c.set_status(&format!("No audio engine \u{2014} {}", if e.is_empty() { "libmpv not found".to_string() } else { e }), false, None);
        }
        c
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
        self.view.status = StatusLine { text: text.to_string(), error, seq: self.view.status.seq + 1 };
        self.status_expires = secs.map(|s| Instant::now() + Duration::from_secs(s));
    }

    fn redact(&self, text: &str) -> String {
        redact_text(text, &[])
    }

    /// Rebuild the sidebar: Favorites, Local, then the enabled providers by lower-cased title.
    pub fn refresh_services(&mut self) {
        let host = &self.d.host;
        let mut list: Vec<ServiceEntry> = Vec::new();
        for id in [FAVORITES, LOCAL] {
            if let Some(m) = host.meta(id) {
                list.push(ServiceEntry { id: id.into(), title: m.title, icon: m.icon_emoji, status: host.health(id).status });
            }
        }
        let mut others: Vec<ServiceEntry> = host
            .ids()
            .into_iter()
            .filter(|id| id != FAVORITES && id != LOCAL)
            .filter(|id| host.is_enabled(id) && host.is_visible(id))
            .filter_map(|id| host.meta(&id).map(|m| ServiceEntry { id: id.clone(), title: m.title, icon: m.icon_emoji, status: host.health(&id).status }))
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
        if let Some(l) = self.load.take() {
            l.cancel.cancel();
        }
        self.view.loading = false;
        self.view.can_cancel = false;
    }

    pub fn select_service(&mut self, cid: &str) {
        self.cancel_load();
        self.svc_gen += 1;
        self.view_gen += 1;
        self.retain_buf.clear();
        let v = &mut self.view;
        v.current_service = Some(cid.to_string());
        v.current_category = None;
        v.categories.clear();
        v.rows = Arc::new(Vec::new());
        v.rows_rev += 1;
        v.search_text.clear();
        v.notice.clear();
        v.can_retry = false;
        v.categories_loading = true;
        v.extra_columns = self.d.host.columns_for(cid);
        let svc = self.svc_gen;
        let cached = self.cat_mem.get(cid).cloned();
        let direct = cid == FAVORITES || cid == LOCAL;
        if direct {
            self.spawn_categories(svc, cid, Method::UpdateCategories);
        } else if let Some((names, stamp)) = cached {
            self.show_categories(cid, &names);
            if !stamp.is_fresh() {
                self.spawn_categories(svc, cid, Method::UpdateCategories);
            }
        } else {
            let tx = self.tx.clone();
            let disk = self.d.disk.clone();
            let cid_s = cid.to_string();
            let _ = self.cache.submit(0, move || {
                let hit = disk.load(&cid_s, CATEGORIES_KEY).and_then(|(p, age)| match p {
                    Payload::Categories(c) => Some((c, age)),
                    _ => None,
                });
                let _ = tx.send(Event::CatsDisk { svc, cid: cid_s, hit });
            });
        }
    }

    fn spawn_categories(&mut self, svc: u64, cid: &str, method: Method) {
        let host = self.d.host.clone();
        let tx = self.tx.clone();
        let cid_s = cid.to_string();
        let fresh = method == Method::RefreshCategories;
        let job = move || {
            let mut call = Call::new(&cid_s, method);
            call.timeout = LOAD_TIMEOUT;
            let result = host.call(&call);
            let _ = tx.send(Event::Cats { svc, cid: cid_s, result, fresh });
        };
        if self.work.submit(0, job).is_err() {
            self.set_status(crate::pool::QUEUE_FULL, true, None);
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
        Token { svc: self.svc_gen, view: self.view_gen, job: self.job_seq }
    }

    pub fn select_category(&mut self, cat: &str) {
        let Some(cid) = self.view.current_service.clone() else { return };
        self.cancel_load();
        self.view_gen += 1;
        self.retain_buf.clear();
        self.view.current_category = Some(cat.to_string());
        self.view.search_text.clear();
        self.view.notice.clear();
        self.view.can_retry = false;
        self.view.rows = Arc::new(Vec::new());
        self.view.rows_rev += 1;
        let meta = self.meta(&cid);
        let title = self.title_of(&cid);
        let direct = cid == FAVORITES || cid == LOCAL;
        // the derived listeners view
        if meta.as_ref().and_then(|m| m.listeners_category.as_deref()) == Some(cat) {
            let all = meta.as_ref().and_then(|m| m.all_category.clone()).unwrap_or_default();
            if let Some(rows) = self.mem.union_for_all(&cid, &all).filter(|_| self.mem.peek_stamp(&cid, &all).is_some()) {
                self.show_listeners(rows);
            } else {
                self.set_status("Loading the full list to find stations with listeners\u{2026}", false, None);
                self.view.notice = "Loading the full list to find stations with listeners\u{2026}".into();
                self.start_load(&cid, &all, None, false, true);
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
        let _ = self.cache.submit(0, move || {
            let hit = disk.load(&cid_s, &cat_s).and_then(|(p, age)| match p {
                Payload::Rows(r) => Some((r, age)),
                _ => None,
            });
            let _ = tx.send(Event::RowsDisk { token, cid: cid_s, cat: cat_s, hit });
        });
    }

    fn show_listeners(&mut self, rows: Vec<Row>) {
        let mut v: Vec<Row> = rows.into_iter().filter(|r| r.listeners > 0).collect();
        v.sort_by(|a, b| b.listeners.cmp(&a.listeners));
        let count = v.len();
        self.view.rows = Arc::new(v);
        self.view.rows_rev += 1;
        self.view.notice.clear();
        self.set_status(&format!("{} stations with listeners", n(count)), false, None);
    }

    /// Start a live paged load. `retain` keeps the old rows on screen until the whole fresh load completes.
    fn start_load(&mut self, cid: &str, cat: &str, search: Option<&str>, retain: bool, cacheable: bool) {
        self.cancel_load();
        let token = self.next_token();
        let cancel = CancelToken::new();
        let meta = self.meta(cid);
        let (ps, pb) = meta.as_ref().map_or((None, None), |m| (m.page_size, m.page_batch_size));
        self.load = Some(LoadHandle { token, cancel: cancel.clone(), cid: cid.into(), category: cat.into(), search: search.map(str::to_string), retain, cacheable: cacheable && search.is_none() });
        self.view.loading = true;
        self.view.can_cancel = true;
        self.view.can_retry = false;
        if !retain {
            self.view.rows = Arc::new(Vec::new());
            self.view.rows_rev += 1;
            self.view.notice = match search {
                Some(q) => format!("Searching {} for \u{201c}{q}\u{201d}\u{2026}", self.title_of(cid)),
                None => format!("Loading {cat}\u{2026}"),
            };
        }
        self.retain_buf.clear();
        let host = self.d.host.clone();
        let tx = self.tx.clone();
        let (cid_s, cat_s, search_s) = (cid.to_string(), cat.to_string(), search.map(str::to_string));
        let job = move || {
            let inf = usize::MAX;
            let mut offset = 0usize;
            let mut limit = ps.filter(|p| *p > 0);
            let mut failed_once = false;
            let mut sent_any = false;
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
                let r = host.call(&call);
                if cancel.is_cancelled() {
                    return;
                }
                let rows = match &r.data {
                    Some(CallData::Rows(rows)) => rows.clone(),
                    _ => Vec::new(),
                };
                if !r.ok() {
                    // a failed continuation page is retried once after a second
                    if sent_any && !failed_once {
                        failed_once = true;
                        let _ = tx.send(Event::Page { token, cid: cid_s.clone(), rows: Vec::new(), status: r.status, message: r.message.clone(), errors: Vec::new(), complete: false, last: false, retrying: true });
                        for _ in 0..20 {
                            if cancel.is_cancelled() {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        limit = pb.or(Some(inf)).filter(|l| *l != inf);
                        continue;
                    }
                    let _ = tx.send(Event::Page { token, cid: cid_s.clone(), rows: Vec::new(), status: r.status, message: r.message.clone(), errors: Vec::new(), complete: false, last: true, retrying: false });
                    return;
                }
                sent_any = true;
                let more = r.has_more == Some(true) && r.next_offset.is_some_and(|nx| nx as usize > offset);
                let _ = tx.send(Event::Page { token, cid: cid_s.clone(), rows, status: r.status, message: r.message.clone(), errors: r.errors.clone(), complete: r.complete, last: !more, retrying: false });
                if !more {
                    return;
                }
                offset = r.next_offset.unwrap_or(0) as usize;
                limit = pb.or(ps).filter(|l| *l > 0);
            }
        };
        if self.work.submit(if retain { 10 } else { 0 }, job).is_err() {
            self.view.loading = false;
            self.set_status(crate::pool::QUEUE_FULL, true, None);
        }
    }

    pub fn cancel_loading(&mut self) {
        if self.load.is_some() {
            self.cancel_load();
            self.view_gen += 1;
            self.view.notice.clear();
            self.set_status("Loading cancelled \u{2014} displayed stations remain usable", false, Some(3));
        }
    }

    /// Reload (toolbar, F5): re-enable an auto-disabled service, keep the old rows, replace them only on success.
    pub fn reload(&mut self) {
        let (Some(cid), cat) = (self.view.current_service.clone(), self.view.current_category.clone()) else { return };
        let title = self.title_of(&cid);
        self.d.host.reenable_if_auto_disabled(&cid);
        self.mem.mark_stale(&cid);
        if let Some(e) = self.cat_mem.get_mut(&cid) {
            e.1 = Stamp::Stale;
        }
        self.refresh_services();
        let direct = cid == FAVORITES || cid == LOCAL;
        if direct {
            if let Some(c) = cat {
                self.select_category(&c);
            }
            return;
        }
        self.set_status(&format!("Refreshing {title} \u{2014} saved stations remain available"), false, None);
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
        self.reload();
    }

    // ------------------------------------------------------------------ search

    pub fn set_search(&mut self, text: &str, scope: SearchScope) {
        self.view.search_scope = scope;
        let text = text.trim().to_string();
        self.view.search_text = text.clone();
        let Some(cid) = self.view.current_service.clone() else { return };
        let Some(meta) = self.meta(&cid) else { return };
        if text.is_empty() {
            // leaving a search view restores the category
            if let Some(c) = self.view.current_category.clone() {
                self.select_category(&c);
            }
            return;
        }
        if scope == SearchScope::ThisSource && meta.has_search {
            let cat = self.view.current_category.clone().or(meta.all_category.clone()).unwrap_or_default();
            self.view_gen += 1;
            self.set_status(&format!("Searching {} for \u{201c}{text}\u{201d}\u{2026}", meta.title), false, None);
            self.start_load(&cid, &cat, Some(&text), false, false);
        }
    }

    // ------------------------------------------------------------------ event handling

    /// Drain finished background work; true when anything on screen changed.
    pub fn pump(&mut self) -> bool {
        let mut changed = false;
        if let Some(t) = self.status_expires {
            if Instant::now() >= t {
                self.status_expires = None;
                self.view.status = StatusLine { text: String::new(), error: false, seq: self.view.status.seq + 1 };
                changed = true;
            }
        }
        while let Ok(ev) = self.rx.try_recv() {
            changed = true;
            self.handle(ev);
        }
        // the meter reads the adapter's cached snapshot, only while a visualisation is on and a stream plays
        let want = self.view.playing.is_some() && self.view.visualization != "off";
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

    fn handle(&mut self, ev: Event) {
        match ev {
            Event::CatsDisk { svc, cid, hit } => {
                if svc != self.svc_gen {
                    return;
                }
                match hit {
                    Some((names, age)) => {
                        let stamp = Stamp::aged(age);
                        let arc = Arc::new(names);
                        self.cat_mem.insert(cid.clone(), (arc.clone(), stamp));
                        self.show_categories(&cid, &arc);
                        if !stamp.is_fresh() {
                            self.spawn_categories(svc, &cid, Method::UpdateCategories);
                        }
                    }
                    None => self.spawn_categories(svc, &cid, Method::UpdateCategories),
                }
            }
            Event::Cats { svc, cid, result, fresh } => {
                self.refresh_services();
                if svc != self.svc_gen {
                    return;
                }
                match (&result.data, result.ok()) {
                    (Some(CallData::Categories(names)), true) if !names.is_empty() => {
                        let names = names.clone();
                        self.cat_mem.insert(cid.clone(), (Arc::new(names.clone()), Stamp::At(Instant::now())));
                        let disk = self.d.disk.clone();
                        let (c2, n2) = (cid.clone(), names.clone());
                        if cid != FAVORITES && cid != LOCAL {
                            let _ = self.cache.submit(1, move || {
                                let _ = disk.save(&c2, CATEGORIES_KEY, &Payload::Categories(n2));
                            });
                        }
                        if self.view.categories != arrange_categories(&self.meta(&cid).unwrap_or_else(|| ProviderMeta::new(&cid, &cid)), &names) || fresh {
                            self.show_categories(&cid, &names);
                        }
                        // a service with a single category opens it (Favorites opens its list)
                        if self.view.current_category.is_none() && (cid == FAVORITES || cid == LOCAL) {
                            if let Some(first) = self.view.categories.first().cloned() {
                                self.select_category(&first);
                            }
                        }
                    }
                    _ => {
                        if self.view.categories.is_empty() {
                            self.view.categories_loading = false;
                            let msg = if result.message.is_empty() { "No categories returned".to_string() } else { result.message.clone() };
                            self.view.notice = format!("Unable to load {cid}: {}", self.redact(&msg));
                            self.view.can_retry = true;
                        }
                    }
                }
            }
            Event::RowsDisk { token, cid, cat, hit } => {
                if token.svc != self.svc_gen || token.view != self.view_gen {
                    return;
                }
                let title = self.title_of(&cid);
                match hit {
                    Some((rows, age)) => {
                        let stamp = Stamp::aged(age);
                        let arc = Arc::new(rows);
                        self.mem.put(&cid, &cat, arc.clone(), stamp);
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
            Event::Page { token, cid, rows, status, message, errors, complete, last, retrying } => self.on_page(token, cid, rows, status, message, errors, complete, last, retrying),
            Event::Resolved { play_gen, row, result } => {
                if play_gen != self.play_gen {
                    return;
                }
                self.pending_play = false;
                self.refresh_services();
                match result.data {
                    Some(CallData::Resolved(r)) if result.ok() => {
                        let mut played = row.clone();
                        played.url = r.url.clone();
                        self.start_playback(played, &row);
                    }
                    _ => {
                        let msg = if result.status == Status::Error && result.message.is_empty() { "Unable to resolve station".to_string() } else { result.message.clone() };
                        let msg = if msg.is_empty() { "Unable to resolve station".to_string() } else { msg };
                        let m = self.redact(&msg);
                        self.view.player_text = "Connection failed".into();
                        self.set_status(&format!("\u{26a0} {m}"), true, None);
                        self.view.playing = None;
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn on_page(&mut self, token: Token, cid: String, rows: Vec<Row>, status: Status, message: String, errors: Vec<String>, complete: bool, last: bool, retrying: bool) {
        let Some(l) = &self.load else { return };
        if l.token.job != token.job || token.svc != self.svc_gen || token.view != self.view_gen {
            return;
        }
        let (retain, cacheable, category, search) = (l.retain, l.cacheable, l.category.clone(), l.search.clone());
        let title = self.title_of(&cid);
        self.refresh_services();
        if retrying {
            let have = if retain { self.retain_buf.len() } else { self.view.rows.len() };
            self.set_status(&format!("Loaded {} stations; retrying next batch\u{2026}", n(have)), false, None);
            return;
        }
        let mut capped = false;
        if !rows.is_empty() {
            if retain {
                self.retain_buf.extend(rows);
                if self.retain_buf.len() > DISPLAY_CAP {
                    self.retain_buf.truncate(DISPLAY_CAP);
                    capped = true;
                }
            } else {
                let mut v: Vec<Row> = (*self.view.rows).clone();
                v.extend(rows);
                if v.len() > DISPLAY_CAP {
                    v.truncate(DISPLAY_CAP);
                    capped = true;
                }
                self.view.rows = Arc::new(v);
                self.view.rows_rev += 1;
                self.view.notice.clear();
            }
        }
        if !last {
            let shown = if retain { self.retain_buf.len() } else { self.view.rows.len() };
            self.set_status(&format!("Loading {category}\u{2026} {} stations", n(shown)), false, None);
            return;
        }
        // completion: the job's own record goes first, then the payload is judged
        self.load = None;
        self.view.loading = false;
        self.view.can_cancel = false;
        let ok = matches!(status, Status::Ok | Status::Empty | Status::Partial);
        let incomplete = !complete || capped || !ok;
        let final_rows: Arc<Vec<Row>> = if retain && ok && !incomplete {
            let v = Arc::new(std::mem::take(&mut self.retain_buf));
            self.view.rows = v.clone();
            self.view.rows_rev += 1;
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
            let txt = format!("Partial list: {} stations. Saved complete list retained. {}", n(final_rows.len()), first.join(" "));
            self.view.can_retry = true;
            self.view.notice = txt.clone();
            self.set_status(&txt, false, None);
            return;
        }
        if final_rows.is_empty() {
            self.view.notice = if message.is_empty() { "No stations".into() } else { message.clone() };
        }
        let status_text = match &search {
            Some(q) => format!("{} results \u{2014} {title}: \u{201c}{q}\u{201d}", n(final_rows.len())),
            None => {
                let mut t = format!("Loaded {} stations from {title}", n(final_rows.len()));
                if !message.is_empty() {
                    t.push_str(&format!(" ({message})"));
                }
                t
            }
        };
        self.set_status(&status_text, false, None);
        if cacheable && cid != FAVORITES && cid != LOCAL && search.is_none() {
            self.mem.put(&cid, &category, final_rows.clone(), Stamp::At(Instant::now()));
            let disk = self.d.disk.clone();
            let (c2, k2, r2) = (cid.clone(), category.clone(), final_rows.clone());
            let _ = self.cache.submit(1, move || {
                let _ = disk.save(&c2, &k2, &Payload::Rows((*r2).clone()));
            });
            // the derived view re-renders after its All load
            let meta = self.meta(&cid);
            if meta.as_ref().and_then(|m| m.listeners_category.clone()).is_some() && self.view.current_category == meta.as_ref().and_then(|m| m.listeners_category.clone()) {
                self.show_listeners((*final_rows).clone());
            }
        }
    }

    // ------------------------------------------------------------------ playback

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
        let Some(row) = station_row(&row.to_value(), false, None).or_else(|| station_row(&row.to_value(), true, None)) else {
            self.set_status("\u{26a0} Unsupported station URL", true, None);
            return;
        };
        self.play_gen += 1;
        let pgen = self.play_gen;
        self.pending_play = true;
        let source = self.source_of(&row);
        let needs = self.meta(&source).is_some_and(|m| m.needs_resolve);
        self.view.playing = Some(Playing { row: row.clone(), source: source.clone() });
        if needs {
            self.view.player_text = format!("Resolving {}\u{2026}", row.title);
            self.set_status(&format!("Resolving {}\u{2026}", row.title), false, None);
            let host = self.d.host.clone();
            let tx = self.tx.clone();
            let r2 = row.clone();
            let job = move || {
                let mut call = Call::new(&source, Method::ResolveUrl);
                call.row = Some(r2.clone());
                call.timeout = RESOLVE_TIMEOUT;
                let result = host.call(&call);
                let _ = tx.send(Event::Resolved { play_gen: pgen, row: r2, result });
            };
            if self.playback.submit(0, job).is_err() {
                self.set_status(crate::pool::QUEUE_FULL, true, None);
            }
        } else {
            self.pending_play = false;
            self.start_playback(row.clone(), &row);
        }
    }

    fn start_playback(&mut self, to_play: Row, original: &Row) {
        let local = self.view.playing.as_ref().and_then(|p| self.meta(&p.source)).is_some_and(|m| m.local_files);
        if !valid_url(&to_play.url, false, false, local) {
            self.set_status("\u{26a0} This station did not resolve to a supported network stream", true, None);
            self.view.playing = None;
            return;
        }
        if !self.d.player.play(&to_play.url, local, self.play_gen) {
            let e = self.d.player.error();
            let msg = self.redact(if e.is_empty() { "Audio playback is unavailable" } else { &e });
            self.set_status(&format!("\u{26a0} {msg}"), true, None);
            self.view.playing = None;
            return;
        }
        self.play_started = Some(Instant::now());
        self.last_np.clear();
        let mut hist = original.clone();
        hist.playing.clear();
        if hist.source.is_none() {
            hist.source = Some(self.view.playing.as_ref().map(|p| p.source.clone()).unwrap_or_default()).filter(|s| st_core::security::valid_id(s));
        }
        let _ = self.d.bookmarks.add_history(&hist);
        self.view.player_text = format!("Connecting \u{2014} {}", original.title);
        self.set_status(&format!("Connecting to {}", original.title), false, None);
        if self.view.current_category.as_deref() == Some("History") && self.view.current_service.as_deref() == Some(FAVORITES) {
            // History refreshes on play
            let rows = self.d.bookmarks.list("History", None);
            self.view.rows = Arc::new(rows);
            self.view.rows_rev += 1;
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
        self.play_gen += 1;
        self.view.playing = Some(Playing { row: row.clone(), source: self.view.current_service.clone().unwrap_or_default() });
        self.start_playback(row.clone(), &row);
        Ok(())
    }

    pub fn stop(&mut self) {
        self.play_gen += 1;
        self.pending_play = false;
        self.d.player.stop();
        self.view.player_text = "Stopped".into();
        self.view.stream_info.clear();
        self.view.playing = None;
        self.play_started = None;
        self.set_status("Stopped", false, None);
    }

    pub fn set_visualization(&mut self, mode: &str) {
        self.view.visualization = mode.to_string();
        let _ = self.d.settings.set("visualization", Value::String(mode.to_string()));
    }

    pub fn set_volume(&mut self, v: i32) {
        let v = v.clamp(0, 100);
        self.view.volume = v as u8;
        self.d.player.set_volume(v);
        let _ = self.d.settings.set("volume", Value::Number(v.into()));
    }

    pub fn set_normalize(&mut self, on: bool) {
        self.view.normalize = on;
        self.d.player.set_normalize(on);
        let _ = self.d.settings.set("normalize", Value::Bool(on));
        self.set_status(if on { "Loudness normalization on" } else { "Loudness normalization off" }, false, Some(3));
    }

    /// The 1 s status poll: playback text, the end-of-stream check and the writer's error list.
    pub fn tick_1s(&mut self) {
        let snap = self.d.player.snapshot();
        if self.view.playing.is_some() && !self.pending_play {
            if snap.playing {
                let np = snap.icy_title.clone();
                let title = self.view.playing.as_ref().map(|p| p.row.title.clone()).unwrap_or_default();
                let codec = snap.codec.replace("mpeg", "mp3").replace("float", "");
                let codec = codec.trim().to_string();
                let meta = [if snap.bitrate_kbps > 0 { format!("{}k", snap.bitrate_kbps) } else { String::new() }, codec.clone()].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" / ");
                let shown = if np.is_empty() { title.clone() } else { np.clone() };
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
            } else if self.play_started.is_some_and(|t| t.elapsed() > Duration::from_secs(1)) {
                let failure = snap.error.clone();
                let was = self.view.playing.take();
                self.d.player.stop();
                self.view.player_text = "Stopped".into();
                self.view.stream_info.clear();
                self.play_started = None;
                if !failure.is_empty() {
                    let m = self.redact(&failure);
                    self.set_status(&format!("\u{26a0} Stream unavailable: {m}"), true, None);
                } else {
                    self.set_status("Playback ended", false, None);
                }
                let _ = was;
            }
        }
        let errs = self.d.files.drain_errors();
        if !errs.is_empty() {
            let m = self.redact(&errs.join("; "));
            self.set_status(&format!("\u{26a0} Data could not be saved: {m}"), true, None);
        }
    }

    fn apply_now_playing(&mut self, title: &str) {
        let t = self.redact(title);
        let site = self.view.playing.as_ref().map(|p| self.title_of(&p.source)).unwrap_or_default();
        if self.song_history.first().map(|(s, _)| s.as_str()) != Some(t.as_str()) {
            self.song_history.insert(0, (t.clone(), site));
            self.song_history.truncate(200);
        }
        if let Some(p) = &mut self.view.playing {
            p.row.playing = t.clone();
        }
        // the playing row's Now Playing cell
        if let Some(url) = self.view.playing.as_ref().map(|p| p.row.url.clone()) {
            if self.view.rows.iter().any(|r| r.url == url) {
                let rows: Vec<Row> = self.view.rows.iter().map(|r| if r.url == url { Row { playing: t.clone(), ..r.clone() } } else { r.clone() }).collect();
                self.view.rows = Arc::new(rows);
                self.view.rows_rev += 1;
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
                    let rows = self.d.bookmarks.list("Favorites", None);
                    self.view.rows = Arc::new(rows);
                    self.view.rows_rev += 1;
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

    pub fn add_local(&mut self, title: &str, url: &str) -> Result<(), String> {
        let url = url.trim();
        let mut row = Row::make(title, url);
        row.listformat = "pls".into();
        if row.title.is_empty() {
            row.title = redact_url(url);
        }
        let saved = self.d.local.add(&row).map_err(|e| e.to_string())?;
        self.set_status(&format!("Saved {} to Local", saved.title), false, Some(5));
        if self.view.current_service.as_deref() == Some(LOCAL) {
            self.select_category("My Stations");
        }
        Ok(())
    }

    pub fn remove_local(&mut self, url: &str) {
        if self.d.local.remove(url).is_ok() && self.view.current_service.as_deref() == Some(LOCAL) {
            self.select_category("My Stations");
        }
    }

    pub fn shutdown(&mut self) {
        self.cancel_load();
        self.d.player.stop();
        self.d.player.shutdown();
        self.d.files.retry_failed();
        self.d.files.flush(Duration::from_secs(5));
        self.d.files.shutdown();
        self.work.shutdown();
        self.playback.shutdown();
        self.cache.shutdown();
        self.io.shutdown();
    }

    #[doc(hidden)]
    pub fn io_pool_pending(&self) -> usize {
        self.io.pending()
    }
}

#[allow(dead_code)]
fn _unused(_: &Bookmarks) {}
