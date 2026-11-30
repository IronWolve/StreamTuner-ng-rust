//! The songs of the favorites and the saved song history.

use super::*;

impl Controller {
    // ------------------------------------------------------------------ the songs of the favorites

    /// The stream lookup needs the HTTP service the providers use.
    pub fn set_http(&mut self, http: Arc<HttpService>) {
        self.http = Some(http);
    }

    /// Put the songs found so far into Favorites rows.
    pub(super) fn overlay_songs(&self, rows: &mut [Row]) {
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
    pub(super) fn start_song_hunt(&mut self) {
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

    pub(super) fn on_song_found(&mut self, round: u64, url: String, title: Option<String>) {
        if round != self.hunt.round {
            return;
        }
        self.hunt.answered += 1;
        if let Some(t) = title.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) {
            let t = self.redact(&t);
            self.hunt.found += 1;
            self.hunt.new_titles.push((url.clone(), t.clone()));
            self.fav_songs.insert(url, t);
        } else if self.fav_songs.remove(&url).is_some() {
            self.hunt.new_titles.push((url, String::new()));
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
    pub(super) fn save_songs(&self) {
        if !self.history_loading && !self.history_unread {
            self.songs_saver.submit(&self.cache, self.song_history.snapshot(), self.song_rev);
        }
    }

    /// Read the saved history on the cache pool; false when the job could not be queued.
    pub(super) fn load_history_in_background(&mut self) -> bool {
        let path = self.d.files.root().to_path_buf();
        let tx = self.tx.clone();
        self.history_loading = self.cache.submit(0, move || {
            let _ = tx.send(Event::SongsLoaded(crate::songlog::load(&path)));
        }).is_ok();
        self.history_loading
    }

    /// Put a loaded history under the songs heard since the start, and save the two together when there are any.
    pub(super) fn take_history(&mut self, loaded: crate::songlog::Loaded) {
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
}
