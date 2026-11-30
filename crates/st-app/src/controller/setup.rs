//! Building the controller: the option source, the category order, the starting state and the plugin host.

use super::*;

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
        rest.sort_by_cached_key(|n| n.to_lowercase());
    }
    out.extend(rest);
    if let (Some(all), Some(lc)) = (&meta.all_category, &meta.listeners_category) {
        if let Some(i) = out.iter().position(|n| n == all) {
            out.insert(i + 1, lc.clone());
        }
    }
    out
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
            categories_rev: 0,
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
}
