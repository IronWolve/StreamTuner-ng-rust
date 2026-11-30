//! Browsing (plan 5.2, 5.4): services, categories and Back and Forward, opening a list, Reload, Retry and Cancel.

use super::*;

impl Controller {
    // ------------------------------------------------------------------ selecting a service

    pub(super) fn cancel_load(&mut self) {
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
        self.view.notice_tip.clear();
    }

    /// Drop the category fetch of the previous service. The new token belongs to the service being entered.
    pub(super) fn replace_category_fetch(&mut self) {
        self.cat_cancel.cancel();
        self.cat_cancel = CancelToken::new();
    }

    /// A new service starts from the provider's default sort, or the natural order.
    /// A category of the service already open keeps the sort on the table.
    pub(super) fn reset_sort(&mut self) {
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
        v.in_search = false;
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
            self.spawn_categories(svc, cid, false);
        } else if let Some((names, stamp)) = cached {
            self.show_categories(cid, &names);
            self.ensure_category();
            if !stamp.is_fresh() {
                self.spawn_categories(svc, cid, false);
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
                self.spawn_categories(svc, cid, false);
            }
        }
    }

    /// `fresh`: a Reload asked, so the answer refills the list even when it is the same.
    pub(super) fn spawn_categories(&mut self, svc: u64, cid: &str, fresh: bool) {
        let host = self.d.host.clone();
        let tx = self.tx.clone();
        let cid_s = cid.to_string();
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

    pub(super) fn record_nav(&mut self) {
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
    pub(super) fn service_reachable(&self, cid: &str) -> bool {
        cid == FAVORITES || cid == LOCAL || (self.d.host.meta(cid).is_some() && self.d.host.is_enabled(cid) && self.d.host.is_visible(cid))
    }

    pub(super) fn navigate_to(&mut self, (service, category): (String, String)) {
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

    pub(super) fn nav_find(&self, delta: isize) -> Option<usize> {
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

    pub(super) fn nav_step(&mut self, delta: isize) {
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
    pub(super) fn ensure_category(&mut self) {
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

    pub(super) fn show_categories(&mut self, cid: &str, names: &[String]) {
        let meta = self.meta(cid);
        let arranged = match &meta {
            Some(m) => arrange_categories(m, names),
            None => names.to_vec(),
        };
        self.view.categories = arranged;
        self.view.categories_loading = false;
    }

    // ------------------------------------------------------------------ selecting a category

    pub(super) fn next_token(&mut self) -> Token {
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
        self.view.in_search = false;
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
        // a full queue leaves the All snapshot alone on screen
        let _ = self.cache.submit(0, move || {
            let rows: Vec<Row> = MemCache::merge_parts(&parts).into_iter().take(DISPLAY_CAP).cloned().collect();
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
            self.hunt.wanted = cid == FAVORITES && self.d.settings.get_bool("reload_favorites_song", true);
            if let Some(c) = cat {
                self.select_category(&c);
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
