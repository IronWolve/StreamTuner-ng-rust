//! Background refresh and Reload all (plan 5.4, D47).

use super::*;

impl Controller {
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
    /// it belongs to, 0 for none).
    pub(super) fn bg_refresh_pair(&mut self, cid: &str, cat: &str, with_categories: bool, run: u64) -> BgStart {
        let (cid, cat) = (cid.to_string(), cat.to_string());
        let Some(meta) = self.meta(&cid) else { return BgStart::Skipped };
        if meta.listeners_category.as_deref() == Some(cat.as_str()) {
            return BgStart::Skipped;
        }
        let key = (cid.clone(), cat.clone());
        let stop_on_repeat = !meta.overlapping_pages;
        if self.bg.contains_key(&key) || self.load.as_ref().is_some_and(|l| l.cid == cid && l.category == cat) {
            return BgStart::Skipped;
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
            let done = |cats: Option<Vec<String>>, rows: Vec<Row>, complete: bool, cancelled: bool, error: &str| {
                let (prepared, rows) = if complete && !cancelled {
                    let prepared = CatalogWork {
                        cost: rows.iter().map(row_cost).sum(),
                        identical_to: previous.as_ref().filter(|old| old.as_slice() == rows.as_slice()).cloned(),
                    };
                    let rows = prepared.identical_to.clone().unwrap_or_else(|| Arc::new(rows));
                    (prepared, rows)
                } else {
                    (CatalogWork { cost: 0, identical_to: None }, Arc::new(Vec::new()))
                };
                let _ = tx.send(Event::BgDone { job: job_id, run, cid: cid.clone(), cat: cat.clone(), epoch, cgen, cats, rows, prepared, complete, cancelled, error: error.to_string() });
            };
            let mut cats = None;
            if with_categories {
                let mut call = Call::new(&cid, Method::RefreshCategories);
                call.timeout = LOAD_TIMEOUT;
                call.background = true;
                call.cancel = Some(cancel.clone());
                let r = call_asking_again(&host, &call, &cancel);
                if cancel.is_cancelled() {
                    return done(None, Vec::new(), false, true, "Refresh cancelled");
                }
                if !r.ok() {
                    return done(None, Vec::new(), false, false, &r.message);
                }
                cats = match r.data {
                    Some(CallData::Categories(c)) if !c.is_empty() => Some(c),
                    _ => None,
                };
            }
            let mut rows: Vec<Row> = Vec::new();
            let mut seen: HashSet<String> = HashSet::new();
            let (mut offset, mut limit) = (0usize, ps.filter(|p| *p > 0));
            let mut requests = 0;
            loop {
                if cancel.is_cancelled() {
                    return done(cats, Vec::new(), false, true, "Refresh cancelled");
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
                    return done(cats, Vec::new(), false, true, "Refresh cancelled");
                }
                if !r.ok() {
                    return done(cats, Vec::new(), false, false, &r.message);
                }
                if !r.complete || !r.errors.is_empty() {
                    return done(cats, Vec::new(), false, false, &r.errors.join("; "));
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
                            return done(cats, Vec::new(), false, false, "Catalog limit reached");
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
                    return done(cats, Vec::new(), false, false, "Catalog paging stopped before the end");
                }
                offset = r.next_offset.unwrap_or(0) as usize;
                limit = pb.or(ps).filter(|l| *l > 0);
            }
            done(cats, rows, true, false, "")
        };
        if self.work.submit(10, job).is_err() {
            self.bg.remove(&key);
            return BgStart::Refused;
        }
        BgStart::Started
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
    pub(super) fn start_reload_all(&mut self, id: u64, current: (Option<String>, Option<String>), pairs: Vec<(String, String)>) {
        let opened = current.0.is_some();
        let mut queue: VecDeque<(String, String, bool)> = VecDeque::new();
        let mut seen_feed: HashSet<String> = HashSet::new();
        let mut reenabled_any = false;
        for (cid, cat) in pairs {
            let usable = self.d.host.is_enabled(&cid) || self.d.host.health(&cid).auto_disabled;
            if cid == FAVORITES || cid == LOCAL || !usable || self.meta(&cid).is_none() {
                continue;
            }
            if Some(&cid) == current.0.as_ref() && Some(&cat) == current.1.as_ref() {
                continue;
            }
            let is_current_feed = Some(&cid) == current.0.as_ref();
            if seen_feed.insert(cid.clone()) && !is_current_feed {
                // an older answer must not land over this run, and what is in memory is old now
                reenabled_any |= self.d.host.reenable_if_auto_disabled(&cid);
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
        if reenabled_any {
            self.refresh_services();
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
    pub(super) fn pump_reload_all(&mut self) {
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
            match self.bg_refresh_pair(&cid, &cat, with_categories, run) {
                BgStart::Started => {}
                BgStart::Skipped => {
                    if let Some(r) = self.ra.as_mut() {
                        r.waiting.remove(&(cid, cat));
                        r.done += 1;
                    }
                }
                // no room now: the list waits for the next second
                BgStart::Refused => {
                    if let Some(r) = self.ra.as_mut() {
                        r.queue.insert(i, (cid, cat, with_categories));
                    }
                    break;
                }
            }
        }
        self.ra_status();
    }

    /// One list came back (or was skipped): when it is one of the run's, count it; start the next, report.
    pub(super) fn ra_step(&mut self, key: &(String, String), failed: bool, in_run: bool) {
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

    pub(super) fn ra_status(&mut self) {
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
        } else if !self.view.status.error && self.status_expires.is_none() {
            // progress never covers an error, or a timed message that is still up
            let tail = if self.view.playing.is_some() { "; one list at a time while music plays" } else { "" };
            let text = format!("Reload all: {} of {} lists done\u{2026} ({} now, at most {}{tail})", n(r.done), n(r.total), conns(now), conns(peak));
            if self.view.status.text != text {
                self.set_status(&text, false, None);
            }
        }
    }

    /// Stop a Reload all run: queued lists are dropped and the ones in flight are cancelled (saved copies stay).
    pub(super) fn cancel_reload_all(&mut self) {
        if self.ra_index.take().is_some() {
            // still reading the saved lists: nothing has started, and the answer is dropped when it arrives
            self.view.reload_all = false;
            self.set_status("Reload all cancelled", false, Some(6));
            return;
        }
        let Some(r) = self.ra.take() else { return };
        for (key, job) in self.bg.iter() {
            if r.waiting.contains(key) {
                job.cancel.cancel();
            }
        }
        self.bg.retain(|k, _| !r.waiting.contains(k));
        self.view.reload_all = false;
        self.set_status(&format!("Reload all cancelled \u{2014} {} of {} lists were done", n(r.done), n(r.total)), false, Some(6));
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_bg_done(&mut self, job: u64, run: u64, cid: String, cat: String, epoch: u64, cgen: u64, cats: Option<Vec<String>>, rows: Arc<Vec<Row>>, prepared: CatalogWork, complete: bool, cancelled: bool, error: String) {
        let failed = !complete || rows.is_empty();
        let key = (cid.clone(), cat.clone());
        // only the refresh that holds the key frees it; a cancelled one finishing late finds a newer one there
        if self.bg.get(&key).is_some_and(|b| b.id == job) {
            self.bg.remove(&key);
        }
        self.apply_bg_result(cid, cat, epoch, cgen, cats, rows, prepared, complete, cancelled, error);
        let in_run = self.ra.as_ref().is_some_and(|r| r.id == run);
        self.ra_step(&key, failed, in_run);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_bg_result(&mut self, cid: String, cat: String, epoch: u64, cgen: u64, cats: Option<Vec<String>>, rows: Arc<Vec<Row>>, prepared: CatalogWork, complete: bool, cancelled: bool, error: String) {
        if cancelled || epoch != *self.epochs.get(&cid).unwrap_or(&0) || cgen != self.cache_gen {
            return;
        }
        let looking = self.view.current_service.as_deref() == Some(cid.as_str()) && self.view.current_category.as_deref() == Some(cat.as_str());
        let quiet = looking && !self.view.loading && !self.view.in_search;
        if !complete || rows.is_empty() {
            // A second background call was refused so the user's click keeps a slot. That is not a failed list.
            if error == st_host::messages::BACKGROUND_ALREADY {
                return;
            }
            if quiet {
                self.view.notice = "Showing saved stations \u{2014} refresh incomplete; use Retry".into();
                self.view.can_retry = true;
            }
            return;
        }
        if let Some(names) = cats {
            self.cat_mem.insert(cid.clone(), (Arc::new(names.clone()), Stamp::At(Instant::now())));
            if self.view.current_service.as_deref() == Some(cid.as_str()) {
                let arranged = self.arranged_categories(&cid, &names);
                if self.view.categories != arranged {
                    self.apply_categories(arranged);
                }
            }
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
                self.drop_old_titles();
                self.view.rows = arc.clone();
                self.view.rows_rev += 1;
                self.set_status(&format!("{cat}: refreshed ({} stations)", n(arc.len())), false, Some(5));
            }
        }
    }
}
