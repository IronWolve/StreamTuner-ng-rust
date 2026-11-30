//! The paged load of the open list (plan 5.2 item 3, 5.3): the worker that asks for the pages and what each page does.

use super::*;

impl Controller {
    /// Start a live paged load. `retain` keeps the old rows on screen until the whole fresh load completes.
    pub(super) fn start_load(&mut self, cid: &str, cat: &str, search: Option<&str>, retain: bool, cacheable: bool) {
        self.cancel_load();
        let token = self.next_token();
        let cancel = CancelToken::new();
        let meta = self.meta(cid);
        let stop_on_repeat = search.is_none() && !meta.as_ref().is_some_and(|m| m.overlapping_pages);
        let (ps, pb) = meta.as_ref().map_or((None, None), |m| (m.page_size, m.page_batch_size));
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
        } else if !self.view.rows.is_empty() {
            self.view.notice = format!("Refreshing {cat} \u{2014} showing saved stations");
        } else if self.view.notice.is_empty() {
            self.view.notice = format!("Loading {cat}\u{2026}");
        }
        self.load = Some(LoadHandle {
            token,
            cancel: cancel.clone(),
            cid: cid.into(),
            category: cat.into(),
            search: search.map(str::to_string),
            retain,
            cacheable: cacheable && search.is_none(),
            partial: false,
            errors: Vec::new(),
            capped: false,
            notes: Vec::new(),
            cost: 0,
            shown_rev: self.view.rows_rev,
        });
        self.retain_buf = Vec::new();
        self.live_buf = Vec::new();
        let host = self.d.host.clone();
        let tx = self.tx.clone();
        let (cid_s, cat_s, search_s) = (cid.to_string(), cat.to_string(), search.map(str::to_string));
        let job = move || {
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
                        let _ = tx.send(Event::Page { token, cid: cid_s.clone(), rows: Vec::new(), cost: 0, status: r.status, message: r.message.clone(), errors: Vec::new(), complete: false, last: false, retrying: true });
                        for _ in 0..20 {
                            if cancel.is_cancelled() {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        limit = pb.or(ps).filter(|l| *l > 0);
                        continue;
                    }
                    let _ = tx.send(Event::Page { token, cid: cid_s.clone(), rows: Vec::new(), cost: 0, status: r.status, message: r.message.clone(), errors: Vec::new(), complete: false, last: true, retrying: false });
                    return;
                }
                sent_any = true;
                // every page has its own retry
                failed_once = false;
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
                    let _ = tx.send(Event::Page { token, cid: cid_s.clone(), rows: slice, cost, status: r.status, message: r.message.clone(), errors: std::mem::take(&mut errors), complete: r.complete && !capped && !repeated, last: end && !more, retrying: false });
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


    /// A category list could not be fetched: said whether or not an older one is listed (plan 5.2 item 6).
    pub(super) fn categories_failed(&mut self, cid: &str, message: &str) {
        let msg = self.redact(if message.is_empty() { "No categories returned" } else { message });
        let text = if self.view.rows.is_empty() {
            format!("Unable to load {cid}: {msg}")
        } else {
            format!("Showing saved stations \u{2014} {cid}: {msg}")
        };
        // a search view keeps its own notice and Retry
        if !self.view.in_search {
            self.view.notice = text.clone();
            self.view.can_retry = true;
        }
        self.set_status(&text, false, None);
    }

    pub(super) fn publish_foreground(&mut self, last: bool) {
        let base = self.view.rows.len();
        let extends = self.load.as_ref().is_some_and(|l| l.shown_rev == self.view.rows_rev);
        self.view.rows = Arc::new(if last { std::mem::take(&mut self.live_buf) } else { self.live_buf.clone() });
        self.view.rows_rev += 1;
        if extends {
            self.view.rows_append_base = base;
            self.view.rows_append_rev = self.view.rows_rev;
        }
        if let Some(l) = self.load.as_mut() {
            l.shown_rev = self.view.rows_rev;
        }
        self.view.notice.clear();
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_page(&mut self, token: Token, cid: String, mut rows: Vec<Row>, cost: usize, status: Status, message: String, errors: Vec<String>, complete: bool, last: bool, retrying: bool) {
        let Some(l) = &self.load else { return };
        if l.token.job != token.job || token.svc != self.svc_gen || token.view != self.view_gen {
            return;
        }
        let (retain, cacheable, category, search) = (l.retain, l.cacheable, l.category.clone(), l.search.clone());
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
            let said = matches!(status, Status::Ok | Status::Empty | Status::Partial) && !message.is_empty() && message != "no results";
            if said && l.notes.len() < 2 && !l.notes.contains(&message) {
                l.notes.push(message.clone());
            }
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
            self.drop_old_titles();
            if !derived {
                self.view.rows = v.clone();
                self.view.rows_rev += 1;
            }
            v
        } else {
            self.view.rows.clone()
        };
        let retain_count = self.retain_buf.len();
        self.retain_buf = Vec::new();
        if !ok {
            let m = self.redact(&message);
            self.view.notice = if retain && !self.view.rows.is_empty() {
                format!("Refresh failed; saved stations retained. {m}")
            } else {
                format!("Incomplete list: {m}")
            };
            self.view.can_retry = true;
            self.set_status(&format!("\u{26a0} {}", self.view.notice.clone()), true, None);
            return;
        }
        if incomplete {
            let first: Vec<String> = errors.iter().take(3).cloned().collect();
            let listeners = self.meta(&cid).and_then(|m| m.listeners_category);
            let derived = search.is_none() && listeners.is_some() && self.view.current_category == listeners;
            let txt = if let Some(q) = &search {
                format!("{} results \u{2014} {title}: \u{201c}{q}\u{201d} (partial; retry available)", n(final_rows.len()))
            } else if derived && final_rows.is_empty() {
                // nothing is on screen: the listeners view cannot be made from a part of the list
                format!("Partial list: {} stations loaded, so the stations with listeners cannot be listed. {}", n(retain_count), first.join(" "))
            } else {
                format!("Partial list: {} stations. Saved complete list retained. {}", n(final_rows.len()), first.join(" "))
            };
            self.view.can_retry = true;
            self.view.notice = txt.clone();
            self.set_status(&txt, false, None);
            return;
        }
        // a whole load: what an earlier failure or the refresh said no longer applies (the derived view keeps its
        // heading until the filtered list is made)
        if final_rows.is_empty() {
            self.view.notice = if message.is_empty() || message == "no results" { self.empty_message() } else { message.clone() };
        } else if !derived {
            self.view.notice.clear();
        }
        let status_text = match &search {
            Some(q) => format!("{} results \u{2014} {title}: \u{201c}{q}\u{201d}", n(final_rows.len())),
            None => {
                let mut t = format!("Loaded {} stations from {title}", n(final_rows.len()));
                for note in &done.notes {
                    t.push(' ');
                    t.push_str(note);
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
}
