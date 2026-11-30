//! Search (plan 5.7): the source's own search and the search of all sources at once.

use super::*;

impl Controller {
    // ------------------------------------------------------------------ search

    pub fn set_search(&mut self, text: &str, scope: SearchScope) {
        self.view.search_scope = scope;
        let text = text.trim().to_string();
        self.view.search_text = text.clone();
        if text.is_empty() {
            self.back_to_category();
            return;
        }
        if scope == SearchScope::AllSources {
            self.start_all_search(&text);
            return;
        }
        let Some(cid) = self.view.current_service.clone() else { return };
        let Some(meta) = self.meta(&cid) else { return };
        if scope == SearchScope::ThisSource && meta.has_search {
            let cat = self.view.current_category.clone().or(meta.all_category.clone()).unwrap_or_default();
            self.view_gen += 1;
            self.set_status(&format!("Searching {} for \u{201c}{text}\u{201d}\u{2026}", meta.title), false, None);
            self.start_load(&cid, &cat, Some(&text), false, false);
            self.view.in_search = true;
        }
    }

    /// Leave a search view: the selected category comes back (Back to category, or the box emptied).
    pub fn back_to_category(&mut self) {
        let was_search = self.view.in_search || self.all.is_some() || self.load.as_ref().is_some_and(|l| l.search.is_some());
        if !was_search {
            return;
        }
        self.cancel_load();
        self.view.search_text.clear();
        self.view.in_search = false;
        match self.view.current_category.clone() {
            Some(c) => self.select_category(&c),
            None => {
                self.view.rows = Arc::new(Vec::new());
                self.view.rows_rev += 1;
                self.view.notice.clear();
            }
        }
    }

    pub(super) fn all_search_candidates(&self) -> Vec<String> {
        self.d.host.ids().into_iter().filter(|id| id != FAVORITES && id != LOCAL).filter(|id| self.d.host.is_enabled(id) && self.meta(id).is_some_and(|m| m.has_search)).collect()
    }

    pub(super) fn start_all_search(&mut self, query: &str) {
        self.cancel_load();
        self.view_gen += 1;
        self.retain_buf = Vec::new();
        self.live_buf = Vec::new();
        let ids = self.all_search_candidates();
        self.view.live_titles.clear();
        self.view.row_patch.clear();
        self.view.rows = Arc::new(Vec::new());
        self.view.rows_rev += 1;
        self.view.in_search = true;
        self.view.can_retry = false;
        if ids.is_empty() {
            self.view.notice = "No searchable services are enabled".into();
            self.set_status("No searchable services are enabled", false, None);
            return;
        }
        let cancel = CancelToken::new();
        let msg = format!("Searching {} services\u{2026}", ids.len());
        self.view.loading = true;
        self.view.can_cancel = true;
        self.view.notice = msg.clone();
        self.set_status(&msg, false, None);
        self.all = Some(AllSearch { view: self.view_gen, query: query.to_string(), cancel, pending: ids.clone(), failures: Vec::new(), seen: HashSet::new(), rows: Vec::new(), last_publish: Instant::now(), shown_rev: self.view.rows_rev, capped: false });
        for cid in ids {
            self.spawn_all_pages(&cid);
        }
    }

    /// One worker per service: pages of the provider's All category with the query (no retry-after-1s here).
    pub(super) fn spawn_all_pages(&mut self, cid: &str) {
        let Some(a) = &self.all else { return };
        let (view, query, cancel) = (a.view, a.query.clone(), a.cancel.clone());
        let meta = self.meta(cid);
        let (ps, pb) = meta.as_ref().map_or((None, None), |m| (m.page_size, m.page_batch_size));
        let category = meta.as_ref().and_then(|m| m.all_category.clone()).unwrap_or_default();
        let host = self.d.host.clone();
        let tx = self.tx.clone();
        let cid_s = cid.to_string();
        let job = move || {
            let mut offset = 0usize;
            let mut limit = ps.filter(|p| *p > 0);
            let mut seen = HashSet::new();
            let mut pages = 0;
            loop {
                if cancel.is_cancelled() {
                    return;
                }
                pages += 1;
                let mut call = Call::new(&cid_s, Method::UpdateStreamsPage);
                call.category = category.clone();
                call.offset = offset;
                call.limit = limit;
                call.search = Some(query.clone());
                call.timeout = LOAD_TIMEOUT;
                call.cancel = Some(cancel.clone());
                let r = call_asking_again(&host, &call, &cancel);
                if cancel.is_cancelled() {
                    return;
                }
                if !r.ok() {
                    let _ = tx.send(Event::AllPage { view, cid: cid_s, rows: Vec::new(), status: r.status, message: r.message.clone(), errors: Vec::new(), complete: false, last: true });
                    return;
                }
                let mut rows = match r.data {
                    Some(CallData::Rows(rows)) => rows,
                    _ => Vec::new(),
                };
                let mut more = r.has_more == Some(true) && r.next_offset.is_some_and(|nx| nx as usize > offset);
                let mut capped = false;
                rows.retain(|row| {
                    if seen.len() >= DISPLAY_CAP && !seen.contains(&row.url) {
                        capped = true;
                        return false;
                    }
                    seen.insert(row.url.clone())
                });
                capped |= more && (seen.len() >= DISPLAY_CAP || pages >= MAX_PAGE_REQUESTS);
                more &= !capped;
                let mut errors = r.errors;
                if capped {
                    errors.push("Result or paging limit reached; refine the search".into());
                }
                let mut rest = rows.into_iter();
                // what is wrong with the answer travels on its first slice only, beside the errors
                let mut complete = r.complete && !capped;
                loop {
                    if cancel.is_cancelled() {
                        return;
                    }
                    let slice = rest.by_ref().take(SLICE).collect();
                    let end = rest.len() == 0;
                    if tx.send(Event::AllPage { view, cid: cid_s.clone(), rows: slice, status: r.status, message: r.message.clone(), errors: std::mem::take(&mut errors), complete: std::mem::replace(&mut complete, true), last: end && !more }).is_err() {
                        return;
                    }
                    if end {
                        break;
                    }
                }
                if !more {
                    return;
                }
                offset = r.next_offset.unwrap_or(0) as usize;
                limit = pb.or(ps).filter(|l| *l > 0);
            }
        };
        if self.work.submit(0, job).is_err() {
            self.on_all_page(view, cid.to_string(), Vec::new(), Status::Busy, crate::pool::QUEUE_FULL.into(), Vec::new(), false, true);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_all_page(&mut self, view: u64, cid: String, rows: Vec<Row>, status: Status, message: String, errors: Vec<String>, complete: bool, last: bool) {
        if view != self.view_gen {
            return;
        }
        let Some(a) = &mut self.all else { return };
        if a.cancel.is_cancelled() {
            return;
        }
        let redacted = |t: &str| redact_text(t, &[]);
        let ok = matches!(status, Status::Ok | Status::Empty | Status::Partial);
        if !ok {
            let why = if message.is_empty() { "Unavailable".to_string() } else { redacted(&message) };
            a.failures.retain(|(c, _)| *c != cid);
            a.failures.push((cid.clone(), why));
            a.pending.retain(|c| *c != cid);
        } else {
            let mut hit_cap = false;
            for mut r in rows {
                if a.rows.len() >= DISPLAY_CAP {
                    hit_cap = true;
                    break;
                }
                if !a.seen.insert(r.url.clone()) {
                    continue;
                }
                if r.source.is_none() {
                    r.source = Some(cid.clone()).filter(|s| st_core::security::valid_id(s));
                }
                a.rows.push(r);
            }
            if !errors.is_empty() || !complete {
                let why = if errors.is_empty() { "Partial results".to_string() } else { redacted(&errors.join("; ")) };
                a.failures.retain(|(c, _)| *c != cid);
                a.failures.push((cid.clone(), why));
            }
            if last {
                a.pending.retain(|c| *c != cid);
            }
            if hit_cap || (a.rows.len() >= DISPLAY_CAP && !a.pending.is_empty()) {
                a.capped = true;
                a.cancel.cancel();
                a.pending.clear();
            }
        }
        // summary
        let total = a.rows.len();
        let pending = a.pending.len();
        let titles: Vec<String> = a.failures.iter().map(|(c, _)| self.d.host.meta(c).map_or_else(|| c.clone(), |m| m.title)).collect();
        let tip: Vec<String> = a.failures.iter().zip(titles.iter()).map(|((_, why), t)| format!("{t}: {why}")).collect();
        let mut text = format!("{} results", n(total));
        if pending > 0 {
            text.push_str(&format!("; {pending} services searching\u{2026}"));
        }
        if !titles.is_empty() {
            text.push_str(&format!("; {} services unavailable or partial: {}", titles.len(), titles.join(", ")));
        } else if pending == 0 && total == 0 {
            text = "No matching stations \u{2014} try a different search".into();
        }
        if a.capped {
            text.push_str(" — result limit reached; refine the search");
        }
        let (failed, still) = (!a.capped && !a.failures.is_empty(), pending > 0);
        self.view.notice = text.clone();
        self.view.notice_tip = tip.join("\n");
        self.view.can_cancel = still;
        self.view.can_retry = failed && !still;
        self.view.loading = still;
        self.set_status(&text, false, None);
    }

    /// Give the window the all-sources results so far. They only ever grow at the end, so the table extends its list,
    /// unless something else changed the list on screen meanwhile (a row removed): then it is rebuilt.
    pub(super) fn publish_all_rows(&mut self) {
        let Some(a) = self.all.as_mut() else { return };
        let base = self.view.rows.len();
        let extends = a.shown_rev == self.view.rows_rev;
        let chained = self.view.rows_append_rev == self.view.rows_rev && self.view.rows_rev > self.pump_rows_rev;
        self.view.rows = Arc::new(if a.pending.is_empty() { std::mem::take(&mut a.rows) } else { a.rows.clone() });
        a.last_publish = Instant::now();
        self.view.rows_rev += 1;
        a.shown_rev = self.view.rows_rev;
        if extends {
            if !chained {
                self.view.rows_append_base = base;
            }
            self.view.rows_append_rev = self.view.rows_rev;
        }
    }

    /// Retry re-runs only the failed services of an all-sources search (re-enabling auto-disabled ones).
    pub(super) fn retry_all_failed(&mut self) {
        let Some(a) = &mut self.all else { return };
        if a.capped || !a.pending.is_empty() || a.failures.is_empty() {
            return;
        }
        let failed: Vec<String> = a.failures.iter().map(|(c, _)| c.clone()).collect();
        a.failures.clear();
        a.pending = failed.clone();
        a.rows = (*self.view.rows).clone();
        a.seen = a.rows.iter().map(|r| r.url.clone()).collect();
        let msg = format!("Retrying {} services; keeping previous results\u{2026}", failed.len());
        self.view.can_retry = false;
        self.view.can_cancel = true;
        self.view.loading = true;
        self.view.notice = msg.clone();
        self.view.notice_tip.clear();
        self.set_status(&msg, false, None);
        for cid in failed {
            self.d.host.reenable_if_auto_disabled(&cid);
            self.spawn_all_pages(&cid);
        }
    }
}

#[cfg(test)]
include!("search.tests.rs");
