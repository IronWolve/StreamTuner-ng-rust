//! The 40 ms tick: finished background work is applied and the parts of the window that follow it are told.

use super::{MatchReport, RootView};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::sync::Arc;
use std::time::Duration;

impl RootView {
    pub(super) fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shut { return; }
        self.ticks = self.ticks.wrapping_add(1);
        // hidden in the tray, or not presented: the 20-minute refresh waits until the window is back
        let shown = !self.window_hidden && window.is_visible();
        self.app.controller.set_window_visible(shown);
        let mut changed = self.app.controller.pump();
        // remember the station that started, without copying it on every tick
        if let Some(p) = self.app.controller.accepted_station() {
            if self.last_row.as_ref().is_none_or(|row| row.url != p.row.url) {
                self.last_row = Some(p.row.clone());
            }
        }
        changed |= self.follow_settings(window, cx);
        changed |= self.follow_list(shown, window, cx);
        changed |= self.follow_icons(window, cx);
        self.update_viz(window, cx);
        for (title, body) in self.app.controller.take_notifications() {
            self.integration.notify(&title, &body);
        }
        if self.ticks % 25 == 2 {
            self.sync_integration();
        }
        for ev in self.integration.poll() {
            self.on_integration(ev, window, cx);
            changed = true;
        }
        changed |= self.follow_rows(cx);
        // after the rows: counts of a feed just entered are said from its own stations
        if self.match_report == Some(MatchReport::Fields) {
            self.report_matches(cx);
        }
        if changed {
            cx.notify();
        }
    }

    /// The wallpaper, the 1 s status tick and the settings a restored backup changed.
    fn follow_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        if self.poll_wallpaper(window, cx) {
            // the picture arrived, or it could not be read: the panels follow whether one is really there
            self.reapply_appearance(cx);
            changed = true;
        }
        if self.ticks % 25 == 0 && self.app.controller.tick_1s() {
            changed = true;
        }
        if self.app.controller.data_rev != self.data_rev_seen {
            // a backup import changed settings: re-read what the window shows
            self.data_rev_seen = self.app.controller.data_rev;
            self.reapply_appearance(cx);
            let volume = self.app.controller.restore_player_settings();
            self.volume.update(cx, |state, cx| state.set_value(volume as f32, window, cx));
            // a restored backup's thread count applies at once (13.1 #17)
            let threads = self.app.controller.deps().settings.get_int("io_threads", 4).clamp(1, 32) as usize;
            self.app.controller.set_io_threads(threads);
            self.icons.set_threads(threads);
            self.apply_columns_from_settings(cx);
            changed = true;
        }
        changed
    }

    /// Favorites, and the service and category on screen: the search box, the lists and the columns.
    fn follow_list(&mut self, shown: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        // the table is drawn from a saved paint: it repaints only when told, and it paints its stars from the store. A change
        // made on a worker thread (an import) reaches no caller here, so the list the stars came from is compared
        let favs = self.app.controller.deps().bookmarks.favorites();
        if !Arc::ptr_eq(&favs, &self.favs_seen) {
            self.tray_favs_cache = Self::favorites_for_tray(&favs);
            self.favs_seen = favs;
            self.table.update(cx, |_, cx| cx.notify());
        }
        // another service or category: the search box and its filter belonged to the list that was left
        let view = &self.app.controller.view;
        let moved = view.current_service != self.list_seen.0 || view.current_category != self.list_seen.1;
        let replaced = view.categories_rev != self.cats_rev_seen;
        if moved || replaced {
            let now = (view.current_service.clone(), view.current_category.clone());
            let was = std::mem::replace(&mut self.list_seen, now);
            if replaced {
                self.cats_rev_seen = view.categories_rev;
                self.widest_category = widest_category_index(&view.categories);
            }
            self.show_selection(was.0 != self.list_seen.0, replaced);
            if left_the_list(&was, &self.list_seen) {
                self.empty_search_box(window, cx);
                changed = true;
            }
        }
        // a search of every service changes what the same sidebar entry offers
        if self.app.controller.view.current_service != self.extra_cid || self.feed_is_mixed() != self.mixed_seen {
            self.extra_cid = self.app.controller.view.current_service.clone();
            self.apply_hidden_extra(cx);
            self.apply_feed_columns(cx);
            self.give_field_filters(cx);
            self.icons.set_current_service(self.extra_cid.as_deref().unwrap_or(""));
        }
        if self.app.controller.view.current_category.as_deref() != self.icon_category.as_deref() {
            self.icon_category = self.app.controller.view.current_category.clone();
            self.icons.drop_pending();
        }
        if self.ticks % 25 == 1 {
            let mode_changed = self.icons.refresh_mode();
            let pending_retries = self.icons.has_pending_retries();
            if should_repaint_table_on_icon_tick(shown, mode_changed, pending_retries) {
                self.table.update(cx, |_, cx| cx.notify());
            }
            if should_request_services_on_icon_tick(self.app.isolated, self.ticks, pending_retries) {
                let host = self.app.controller.deps().host.clone();
                let wanted: Vec<(String, String)> = self
                    .app
                    .controller
                    .view
                    .services
                    .iter()
                    .filter(|s| s.id != "bookmarks" && s.id != "local")
                    .filter_map(|s| host.meta(&s.id).map(|m| (s.id.clone(), m.homepage)))
                    .collect();
                self.icons.request_services(&wanted);
            }
        }
        changed
    }

    /// The artwork, and the icons that arrived or were dropped.
    fn follow_icons(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        let playing_url = self.app.controller.view.playing.as_ref().map(|p| p.row.url.as_str()).unwrap_or("");
        if playing_url != self.art_url {
            self.art_url = playing_url.to_string();
            match self.app.controller.view.playing.as_ref() {
                Some(p) => self.icons.request_art(&p.row),
                None => self.icons.clear_art(),
            }
            changed = true;
        }
        let drained = self.icons.drain();
        // a picture dropped now may still be in the table's saved paint, whose space the atlas can give to another picture
        if !drained.release.is_empty() {
            self.table.update(cx, |_, cx| cx.notify());
        }
        // evicted pictures: the window's texture memory keeps them until they are dropped here, on the UI thread
        for img in drained.release {
            cx.drop_image(img, Some(window));
        }
        for m in drained.messages {
            self.app.controller.set_status(&m, false, Some(5));
            changed = true;
        }
        if drained.repaint && self.icon_repaint_at.is_none() {
            self.icon_repaint_at = Some(std::time::Instant::now() + Duration::from_millis(150));
        }
        if self.icon_repaint_at.is_some_and(|t| std::time::Instant::now() >= t) {
            self.icon_repaint_at = None;
            self.table.update(cx, |_, cx| cx.notify());
            changed = true;
        }
        changed
    }

    /// The table's sort and rows.
    fn follow_rows(&mut self, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        if self.app.controller.view.sort_epoch != self.sort_seen {
            self.sort_seen = self.app.controller.view.sort_epoch;
            let ds = self.app.controller.view.default_sort.clone();
            self.table.update(cx, |t, cx| t.default_sort(ds.as_ref().map(|(c, d)| (c.as_str(), *d)), cx));
        }
        let rev = self.app.controller.view.rows_rev;
        if rev != self.last_rev {
            let dropped = self.app.controller.view.select_after_drop.clone();
            let old_place = dropped.as_deref().and_then(|u| {
                let table = self.table.read(cx);
                (table.selected_url() == Some(u)).then(|| table.displayed_index(u)).flatten()
            });
            self.last_rev = rev;
            let rows = self.app.controller.view.rows.clone();
            let extra = self.feed_extras();
            let append_from = (self.app.controller.view.rows_append_rev == rev).then_some(self.app.controller.view.rows_append_base);
            let titles = self.app.controller.view.live_titles.iter().map(|(url, title)| (url.clone(), title.clone())).collect::<Vec<_>>();
            self.app.controller.view.row_patch.clear();
            self.table.update(cx, |t, cx| {
                t.set_extra_columns(extra, cx);
                match append_from {
                    Some(base) => t.append_rows(rows, base, cx),
                    None => t.set_rows(rows, cx),
                }
                t.set_rows_playing(&titles, cx);
                if let Some(at) = old_place {
                    t.select_displayed_index(at, cx);
                }
            });
            if dropped.is_some() {
                self.app.controller.view.select_after_drop = None;
            }
            changed = true;
        } else if !self.app.controller.view.row_patch.is_empty() {
            // a song changed: only those rows of the table change, nothing is rebuilt
            let patches = std::mem::take(&mut self.app.controller.view.row_patch);
            self.table.update(cx, |t, cx| t.set_rows_playing(&patches, cx));
            changed = true;
        }
        changed
    }
}

/// The service and category on screen.
pub(super) type Shown = (Option<String>, Option<String>);

/// Whether going from `was` to `now` leaves a list. A service's first category arriving does not: what was typed while
/// the categories loaded stays.
fn left_the_list(was: &Shown, now: &Shown) -> bool {
    was.0 != now.0 || (was.1.is_some() && was.1 != now.1)
}

/// Index of the longest category name by character count, cached whenever the category list changes.
fn widest_category_index(categories: &[String]) -> Option<usize> {
    categories.iter().enumerate().max_by_key(|(_, c)| c.chars().count()).map(|(i, _)| i)
}

/// The 1 s icon tick only repaints the table when the window is visible and icon state actually needs it.
fn should_repaint_table_on_icon_tick(shown: bool, mode_changed: bool, has_pending_retries: bool) -> bool {
    shown && (mode_changed || has_pending_retries)
}

/// Service logos are requested at start, during active retries, and periodically rather than every second forever.
fn should_request_services_on_icon_tick(isolated: bool, ticks: u32, has_pending_retries: bool) -> bool {
    !isolated && (ticks == 1 || ticks % 1500 == 1 || has_pending_retries)
}

#[cfg(test)]
include!("tick.tests.rs");
