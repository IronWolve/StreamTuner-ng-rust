//! Browsing (plan 5.2, 5.4): services, categories and Back and Forward, opening a list, Reload, Retry and Cancel.

use super::*;

impl Controller {
    // ------------------------------------------------------------------ selecting a service

    pub(super) fn cancel_load(&mut self) {
        self.listeners_job = None;
        self.hunt.wanted = false;
        if let Some(l) = self.load.take() {
            l.cancel.cancel();
        }
        if let Some(a) = self.all.take() {
            a.cancel.cancel();
        }
        // a list the view has passed is not parsed
        self.disk_cancel.cancel();
        self.disk_cancel = CancelToken::new();
        self.retain_buf = Vec::new();
        self.live_buf = Vec::new();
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
        self.retain_buf = Vec::new();
        self.live_buf = Vec::new();
        let v = &mut self.view;
        v.current_service = Some(cid.to_string());
        v.current_category = None;
        if !v.categories.is_empty() {
            v.categories.clear();
            v.categories_rev += 1;
        }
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
            let stop = self.cat_cancel.clone();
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
            if self.view.in_search {
                if let Some(name) = self.want_category.take().filter(|n| self.view.categories.contains(n)) {
                    self.view.current_category = Some(name);
                } else if let Some(first) = self.view.categories.first().cloned() {
                    self.view.current_category = Some(first);
                }
                self.nav_target = None;
                return;
            }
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

    pub(super) fn arranged_categories(&self, cid: &str, names: &[String]) -> Vec<String> {
        match self.meta(cid) {
            Some(m) => arrange_categories(&m, names),
            None => names.to_vec(),
        }
    }

    pub(super) fn apply_categories(&mut self, arranged: Vec<String>) {
        self.view.categories = arranged;
        self.view.categories_rev += 1;
        self.view.categories_loading = false;
    }

    pub(super) fn show_categories(&mut self, cid: &str, names: &[String]) {
        let arranged = self.arranged_categories(cid, names);
        self.apply_categories(arranged);
    }
}
