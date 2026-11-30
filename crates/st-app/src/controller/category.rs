//! Opening a category: its list from memory or disk, the empty texts, cancel, Reload and Retry.

use super::*;

impl Controller {
    // ------------------------------------------------------------------ selecting a category

    pub(super) fn next_token(&mut self) -> Token {
        self.job_seq += 1;
        Token { cgen: self.cache_gen, svc: self.svc_gen, view: self.view_gen, job: self.job_seq }
    }

    pub fn select_category(&mut self, cat: &str) {
        let Some(cid) = self.view.current_service.clone() else { return };
        self.cancel_load();
        self.view_gen += 1;
        self.retain_buf = Vec::new();
        self.live_buf = Vec::new();
        self.view.current_category = Some(cat.to_string());
        self.record_nav();
        self.view.search_text.clear();
        self.view.in_search = false;
        self.view.notice.clear();
        self.view.can_retry = false;
        self.view.rows = Arc::new(Vec::new());
        self.view.live_titles.clear();
        self.view.row_patch.clear();
        self.view.rows_rev += 1;
        let meta = self.meta(&cid);
        let local = meta.as_ref().is_some_and(|m| m.local_files);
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
                self.view.loading = true;
                self.view.can_cancel = true;
                let token = self.next_token();
                let tx = self.tx.clone();
                let disk = self.d.disk.clone();
                let (cid_s, all_s) = (cid.clone(), all.clone());
                let stop = self.disk_cancel.clone();
                if self.cache.submit(0, move || {
                    if stop.is_cancelled() {
                        return;
                    }
                    let hit = disk.load_with_local(&cid_s, &all_s, local).and_then(|(p, age)| match p {
                        Payload::Rows(r) => {
                            let cost = r.iter().map(row_cost).sum();
                            Some((r, age, cost))
                        }
                        _ => None,
                    });
                    if stop.is_cancelled() {
                        return;
                    }
                    let _ = tx.send(Event::RowsDisk { token, cid: cid_s, cat: all_s, for_listeners: true, hit });
                }).is_ok() {
                    self.listeners_job = Some(token);
                } else {
                    // the pages stay off screen: only the filtered list is shown, when the load has ended (see `on_page`)
                    self.start_load(&cid, &all, None, true, true);
                }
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
            self.after_cached_rows(&cid, cat, stamp, format!("Loaded {{n}} stations from {title}"));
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
            let hit = disk.load_with_local(&cid_s, &cat_s, local).and_then(|(p, age)| match p {
                Payload::Rows(r) => {
                    let cost = r.iter().map(row_cost).sum();
                    Some((r, age, cost))
                }
                _ => None,
            });
            if stop.is_cancelled() {
                return;
            }
            let _ = tx.send(Event::RowsDisk { token, cid: cid_s, cat: cat_s, for_listeners: false, hit });
        }).is_err() {
            self.start_load(&cid, cat, None, false, true);
        }
    }

    /// A list was just shown from a cache: an old one is fetched again quietly (plan 5.2 step 2), and the All category
    /// takes in what newer category snapshots hold (plan 5.2 item 5). `said` is the status line, `{n}` the count.
    pub(super) fn after_cached_rows(&mut self, cid: &str, cat: &str, stamp: Stamp, said: String) {
        if self.meta(cid).and_then(|m| m.all_category).as_deref() == Some(cat) {
            self.show_union_for_all(cid, cat, said);
        }
        if !stamp.is_fresh() {
            self.bg_refresh_pair(cid, cat, true, 0);
        }
    }

    pub(super) fn show_union_for_all(&mut self, cid: &str, all: &str, said: String) {
        let parts = self.mem.parts_for_all(cid, all);
        if parts.len() < 2 {
            return;
        }
        let token = self.next_token();
        let tx = self.tx.clone();
        let base = self.view.rows.clone();
        let stop = self.disk_cancel.clone();
        // a full queue leaves the All snapshot alone on screen
        let _ = self.cache.submit(0, move || {
            if stop.is_cancelled() {
                return;
            }
            let rows: Vec<Row> = MemCache::merge_parts(&parts).into_iter().take(DISPLAY_CAP).cloned().collect();
            if stop.is_cancelled() {
                return;
            }
            if rows != *base {
                let _ = tx.send(Event::AllUnion { token, base, rows, said });
            }
        });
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

    pub(super) fn prepare_listeners(&mut self, parts: Vec<Arc<Vec<Row>>>) {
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
            let hunt = cid == FAVORITES && self.d.settings.get_bool("reload_favorites_song", true);
            if let Some(c) = cat {
                self.select_category(&c);
                self.hunt.wanted = hunt && self.load.is_some();
            }
            return;
        }
        // results are never shown as the category: Reload on a search view goes back to the category first
        if self.view.in_search {
            self.leave_search_for_reload(&cid, cat.as_deref());
        }
        self.view.notice.clear();
        self.view.can_retry = false;
        self.set_status(&format!("Refreshing {title} \u{2014} saved stations remain available"), false, None);
        // the provider's snapshot goes stale before either job starts: whichever runs first must fetch, not be handed
        // the old list (which would then be saved as fresh)
        self.d.host.invalidate_cache(&cid);
        let svc = self.svc_gen;
        self.spawn_categories(svc, &cid, true);
        if let Some(c) = cat {
            let derived = self.meta(&cid).and_then(|m| m.listeners_category) == Some(c.clone());
            if !derived {
                self.view_gen += 1;
                // old rows are kept only when there are some: after a failed first load the pages show as they come
                let retain = !self.view.rows.is_empty();
                self.start_load(&cid, &c, None, retain, true);
            } else if let Some(all) = self.meta(&cid).and_then(|m| m.all_category) {
                self.start_load(&cid, &all, None, true, true);
            }
        }
    }

    /// The search view gives way to what is saved of its category (nothing for the derived view).
    pub(super) fn leave_search_for_reload(&mut self, cid: &str, cat: Option<&str>) {
        self.cancel_load();
        self.view.in_search = false;
        self.view.search_text.clear();
        self.view.rows = cat.and_then(|c| self.mem.peek_rows(cid, c)).unwrap_or_default();
        self.view.live_titles.clear();
        self.view.row_patch.clear();
        self.view.rows_rev += 1;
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
}
