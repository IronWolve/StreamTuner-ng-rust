//! Favorites, the start-up messages shown in the notice and the Local stations.

use super::*;

impl Controller {
    // ------------------------------------------------------------------ favorites, local

    /// Rebuild a bookmark list on screen, with the songs F5 found.
    pub(super) fn show_bookmarks(&mut self, cat: &str) {
        let mut rows = self.d.bookmarks.list(cat, None);
        self.overlay_songs(&mut rows);
        self.view.rows = Arc::new(rows);
        self.view.rows_rev += 1;
    }

    /// Fresh rows say what is playing now: titles laid over the old ones go, except the playing station's.
    pub(super) fn drop_old_titles(&mut self) {
        let keep = self.view.playing.as_ref().map(|p| p.row.url.clone());
        self.view.live_titles.retain(|url, _| Some(url) == keep.as_ref());
        self.view.row_patch.retain(|(url, _)| Some(url) == keep.as_ref());
    }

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
                // search results stay: only the Favorites list itself loses the row
                let in_favs = !self.view.in_search && self.view.current_service.as_deref() == Some(FAVORITES) && self.view.current_category.as_deref() == Some("Favorites");
                if !now && in_favs {
                    if !self.drop_row_in_place(&row.url) {
                        self.show_bookmarks("Favorites");
                    }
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

    /// Messages the stores collected when they kept a data file they could not load (a newer format, an original-app
    /// file): each is shown once, naming the file, one after another, in the notice and the status bar. The notice is held
    /// like `hold_notice`, so the Favorites load that follows the first screen does not replace it.
    pub fn show_startup_notes(&mut self, notes: Vec<String>) {
        self.startup_notes.splice(0..0, notes);
        self.next_startup_note();
    }

    /// Show the next waiting start-up message; false when there is none.
    pub(super) fn next_startup_note(&mut self) -> bool {
        if self.startup_notes.is_empty() {
            return false;
        }
        let text = format!("\u{26a0} {}", self.startup_notes.remove(0));
        self.view.notice = text.clone();
        self.notice_hold = Some((text.clone(), Instant::now() + STARTUP_NOTE_HOLD));
        self.set_status_for(&text, true, Some(STARTUP_NOTE_HOLD));
        true
    }

    /// Show `text` in the notice for 5 s whatever the list loads write meanwhile (plan 13.1 #33).
    pub(crate) fn hold_notice(&mut self, text: &str) {
        self.view.notice = text.to_string();
        self.notice_hold = Some((text.to_string(), Instant::now() + Duration::from_secs(5)));
        self.set_status(text, false, Some(5));
    }

    /// After a Local add: the Local service is selected (its list is re-filled when it already is) and the result stays.
    pub(crate) fn show_local_after_add(&mut self, text: &str) {
        if self.view.current_service.as_deref() == Some(LOCAL) {
            self.select_category("My Stations");
        } else {
            self.select_service(LOCAL);
        }
        self.hold_notice(text);
    }

    pub fn add_local(&mut self, title: &str, url: &str) -> Result<(), String> {
        let url = url.trim();
        let mut row = Row::make(title.trim(), url);
        row.listformat = "pls".into();
        if row.title.is_empty() {
            row.title = redact_url(url);
        }
        let saved = self.d.local.add(&row).map_err(|e| self.redact(&e.to_string()))?;
        self.show_local_after_add(&format!("Saved {} to Local", saved.title));
        Ok(())
    }

    pub fn remove_local(&mut self, url: &str) {
        let title = self.d.local.rows().iter().find(|r| r.url == url).map(|r| r.title.clone()).unwrap_or_default();
        if let Err(e) = self.d.local.remove(url) {
            let m = self.redact(&e.to_string());
            self.set_status(&format!("\u{26a0} {m}"), true, None);
            return;
        }
        let msg = format!("Removed from Local: {title}");
        if !self.view.in_search && self.view.current_service.as_deref() == Some(LOCAL) && self.drop_row_in_place(url) {
            self.hold_notice(&msg);
        } else {
            self.set_status(&msg, false, Some(3));
        }
    }

    /// Take one station out of the list on screen. The sort, the scroll place and the other rows stay.
    fn drop_row_in_place(&mut self, url: &str) -> bool {
        self.live_buf.retain(|r| r.url != url);
        if !self.view.rows.iter().any(|r| r.url == url) {
            return false;
        }
        let rows: Vec<Row> = self.view.rows.iter().filter(|r| r.url != url).cloned().collect();
        self.view.rows = Arc::new(rows);
        self.view.rows_rev += 1;
        self.view.select_after_drop = Some(url.to_string());
        true
    }
}
