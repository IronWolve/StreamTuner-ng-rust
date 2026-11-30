//! Applying the results of the background jobs on the UI thread.

use super::*;

impl Controller {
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
        }
        if self.all.as_ref().is_some_and(|s| s.pending.is_empty() && (s.failures.is_empty() || s.capped)) {
            self.all = None;
        } else if let Some(search) = self.all.as_mut().filter(|search| search.pending.is_empty()) {
            search.rows = Vec::new();
            search.seen = HashSet::new();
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
            let lv = self.d.player.levels();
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
            Event::AllUnion { token, base, .. } => token.svc != self.svc_gen || token.view != self.view_gen || !Arc::ptr_eq(&self.view.rows, base),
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
                        let arranged = self.arranged_categories(&cid, &names);
                        if self.view.categories != arranged || fresh {
                            self.apply_categories(arranged);
                        } else {
                            self.view.categories_loading = false;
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
            Event::RowsDisk { token, cid, cat, for_listeners, hit } => {
                if token.svc != self.svc_gen || token.view != self.view_gen {
                    return;
                }
                if for_listeners {
                    self.listeners_job = None;
                    match hit.filter(|_| token.cgen == self.cache_gen) {
                        Some((rows, age, cost)) => {
                            let stamp = Stamp::aged(age);
                            let arc = Arc::new(rows);
                            let cached = self.mem.put_prepared(&cid, &cat, arc.clone(), stamp, cost);
                            let parts = if cached {
                                self.mem.parts_for_all(&cid, &cat)
                            } else {
                                let mut extra: Vec<(Instant, Arc<Vec<Row>>)> = self
                                    .view
                                    .categories
                                    .iter()
                                    .filter(|c| !c.starts_with('\u{2605}'))
                                    .filter_map(|c| {
                                        let s = self.mem.peek_stamp(&cid, c)?;
                                        let newer = match (stamp, s) {
                                            (Stamp::At(a), Stamp::At(t)) => (t >= a).then_some(t),
                                            (Stamp::Stale, Stamp::At(t)) => Some(t),
                                            _ => None,
                                        }?;
                                        Some((newer, self.mem.peek_rows(&cid, c)?))
                                    })
                                    .collect();
                                extra.sort_by_key(|(t, _)| *t);
                                let mut parts = Vec::with_capacity(1 + extra.len());
                                parts.push(arc);
                                parts.extend(extra.into_iter().map(|(_, r)| r));
                                parts
                            };
                            self.prepare_listeners(parts);
                            if !stamp.is_fresh() {
                                self.bg_refresh_pair(&cid, &cat, true, 0);
                            }
                        }
                        None => self.start_load(&cid, &cat, None, true, true),
                    }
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
            Event::BgDone { job, run, cid, cat, epoch, cgen, cats, rows, prepared, complete, cancelled, error } => self.on_bg_done(job, run, cid, cat, epoch, cgen, cats, rows, prepared, complete, cancelled, error),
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
}

#[cfg(test)]
include!("events.tests.rs");
