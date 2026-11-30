//! What the window does when asked: play, favorite, volume, mouse Back and Forward, the table's events and the tray.

use super::{integration, RootView};
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_core::Row;
use st_ui::table::TableEvent;
use std::sync::Arc;
use std::time::Duration;

impl RootView {
    /// Toggle a favourite; a newly added one without an icon gets the derived icon's URL stamped on it later.
    pub(crate) fn toggle_favorite_row(&mut self, row: &Row, cx: &mut Context<Self>) {
        let was = self.app.controller.is_favorite(&row.url);
        self.app.controller.toggle_favorite(row);
        if !was && row.favicon.is_empty() && self.app.controller.is_favorite(&row.url) {
            self.icons.derive_for_favorite(row, self.app.controller.deps().bookmarks.clone());
        }
        // the table is drawn from a saved paint and paints the star from the store: tell it
        self.table.update(cx, |_, cx| cx.notify());
    }

    pub(super) fn on_integration(&mut self, ev: integration::UiEvent, window: &mut Window, cx: &mut Context<Self>) {
        use integration::{MediaKey, UiEvent};
        match ev {
            UiEvent::ToggleWindow => {
                // the window's own state decides, not only our flag: a minimise from the title bar never touched the flag
                let hide = integration::click_hides_window(self.window_hidden, window.is_visible());
                if hide {
                    self.was_maximized = matches!(window.window_bounds(), WindowBounds::Maximized(_));
                    self.save_layout(window, cx);
                }
                self.window_hidden = hide;
                integration::set_window_visible(window, !self.window_hidden);
            }
            UiEvent::ShowWindow => {
                self.window_hidden = false;
                integration::set_window_visible(window, true);
            }
            UiEvent::PlayStop | UiEvent::Media(MediaKey::PlayPause) => self.toggle_play(cx),
            UiEvent::PlayLast => {
                if self.app.controller.view.playing.is_none() {
                    self.play_last_or_selected(cx);
                }
            }
            intent @ (UiEvent::Play | UiEvent::Pause) => match integration::explicit_act(&intent, self.app.controller.view.playing.is_some()) {
                Some(integration::Act::Start) => self.play_selected_or_last(cx),
                Some(integration::Act::Stop) => self.app.controller.stop(),
                None => {}
            },
            UiEvent::ToggleMute => self.set_mute_from_ui(cx),
            UiEvent::SetVolume(percent) => {
                self.app.controller.set_volume(i32::from(percent));
                self.volume.update(cx, |s, cx| s.set_value(f32::from(percent), window, cx));
                self.sync_integration();
            }
            UiEvent::Stop | UiEvent::Media(MediaKey::Stop) => self.app.controller.stop(),
            UiEvent::FavoritePlaying => {
                if let Some(p) = self.app.controller.view.playing.clone() {
                    self.toggle_favorite_row(&p.row, cx);
                }
            }
            UiEvent::Favorite(url) => {
                let favs = self.app.controller.deps().bookmarks.favorites();
                if let Some(row) = favs.iter().find(|r| r.url == url) {
                    self.app.controller.play(row);
                } else {
                    self.app.controller.set_status("That station is no longer in Favorites", false, Some(4));
                }
            }
            UiEvent::Media(MediaKey::Next) => self.play_relative(1, cx),
            UiEvent::Media(MediaKey::Prev) => self.play_relative(-1, cx),
            UiEvent::Quit => self.quit_app(window, cx),
            UiEvent::TrayMenu { x, y } => self.open_tray_menu(x, y, window, cx),
        }
        cx.notify();
    }

    /// Next or previous visible row, without wrapping: selects it and plays it.
    pub(super) fn play_relative(&mut self, delta: isize, cx: &mut Context<Self>) {
        let row = self.table.update(cx, |t, cx| t.select_relative(delta, cx));
        if let Some(r) = row {
            self.app.controller.play(&r);
        }
    }

    /// Volume ±5 with the status text for 1.5 s. A change also un-mutes.
    pub(super) fn nudge_volume(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        let was = self.app.controller.view.muted;
        let v = (self.app.controller.view.volume as i32 + delta).clamp(0, 100);
        self.app.controller.set_volume(v);
        self.volume.update(cx, |s, cx| s.set_value(v as f32, window, cx));
        self.app.controller.set_status_for(&format!("Volume {v}%"), false, Some(Duration::from_millis(1500)));
        if was {
            self.sync_integration();
        }
        cx.notify();
    }

    pub(super) fn on_table(&mut self, ev: &TableEvent, cx: &mut Context<Self>) {
        match ev {
            TableEvent::Activate(r) => {
                self.app.controller.play(r);
                cx.notify();
            }
            TableEvent::ColumnsChanged => self.save_column_widths(cx),
            TableEvent::Clicked(r) => {
                let text = selected_row_text(r);
                self.app.controller.set_status(&text, false, None);
                cx.notify();
            }
            TableEvent::Context(_, _) | TableEvent::Selected(_) => cx.notify(),
            TableEvent::Space => self.space_pressed(true, cx),
            TableEvent::Delete => self.delete_selected(cx),
            TableEvent::Narrowed => {
                self.report_matches(cx);
                cx.notify();
            }
        }
    }

    /// Delete removes the selected station from Local, or from the Favorites list. History and other feeds are left alone.
    pub(super) fn delete_selected(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.table.read(cx).selected_row() else { return };
        let view = &self.app.controller.view;
        match delete_from(view.current_service.as_deref(), view.current_category.as_deref(), view.in_search) {
            Some(DeleteFrom::Local) => self.app.controller.remove_local(&row.url),
            Some(DeleteFrom::Favorites) if self.app.controller.is_favorite(&row.url) => self.toggle_favorite_row(&row, cx),
            _ => return,
        }
        cx.notify();
    }

    pub(super) fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if self.app.controller.view.playing.is_some() {
            self.app.controller.stop();
        } else {
            self.play_selected_or_last(cx);
        }
        cx.notify();
    }

    /// Play the selected row, or the last station that played, or say that nothing is selected.
    pub(crate) fn play_selected_or_last(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = pick_play_target(self.table.read(cx).selected_row(), self.last_row.clone(), false) {
            self.app.controller.play(&r);
        } else {
            self.app.controller.set_status("Select a station to play", false, Some(4));
        }
    }

    /// Play the last station that played, falling back to the selected row.
    pub(crate) fn play_last_or_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = pick_play_target(self.table.read(cx).selected_row(), self.last_row.clone(), true) {
            self.app.controller.play(&r);
        } else {
            self.app.controller.set_status("Select a station to play", false, Some(4));
        }
    }

    /// Mouse Back and Forward. A press steps; the release is swallowed too, so a list never sees the button.
    pub(super) fn side_button(&mut self, button: &MouseButton, press: bool, window: &Window, cx: &mut Context<Self>) {
        let back = match button {
            MouseButton::Navigate(NavigationDirection::Back) => true,
            MouseButton::Navigate(NavigationDirection::Forward) => false,
            _ => return,
        };
        if self.tray_menu.as_ref().is_some_and(|menu| !menu.is_open(cx)) {
            self.tray_menu = None;
        }
        if !window.is_window_active() || self.open_menu.is_some() || self.tray_menu.is_some() {
            return;
        }
        if press {
            if back {
                self.app.controller.nav_back();
            } else {
                self.app.controller.nav_forward();
            }
            cx.notify();
        }
        cx.stop_propagation();
    }

    /// Whether Play has something to start (a selected station, or the last one that played) and Stop something to end.
    pub(crate) fn play_and_stop(&self, cx: &gpui_kit::App) -> (bool, bool) {
        let playing = self.app.controller.view.playing.is_some();
        (self.last_row.is_some() || self.table.read(cx).selected_row().is_some(), playing)
    }

    /// Space: with the station list focused and a different row selected, switch to it; otherwise play or stop.
    pub(crate) fn space_pressed(&mut self, table_focused: bool, cx: &mut Context<Self>) {
        if table_focused {
            if let Some(r) = self.table.read(cx).selected_row() {
                let same = self.app.controller.view.playing.as_ref().is_some_and(|p| p.row.url == r.url);
                if !same {
                    self.app.controller.play(&r);
                    cx.notify();
                    return;
                }
            }
        }
        self.toggle_play(cx);
    }

    /// Mute from the label, the menu, a key or the tray. The tray picture follows at once.
    pub(crate) fn set_mute_from_ui(&mut self, cx: &mut Context<Self>) {
        self.app.controller.toggle_mute();
        self.sync_integration();
        cx.notify();
    }

    pub(super) fn favorites_for_tray(favs: &[Row]) -> Vec<integration::FavoriteEntry> {
        favs.iter().take(25).map(|row| integration::FavoriteEntry { title: row.title.clone(), url: row.url.clone() }).collect()
    }

    pub(super) fn tray_favorites(&self) -> Vec<integration::FavoriteEntry> {
        let favs = self.app.controller.deps().bookmarks.favorites();
        if Arc::ptr_eq(&favs, &self.favs_seen) {
            self.tray_favs_cache.clone()
        } else {
            Self::favorites_for_tray(&favs)
        }
    }

    /// The tray icon, its tooltip and the media-player line. Cheap when nothing changed.
    pub(super) fn sync_integration(&mut self) {
        let s = self.app.controller.deps().settings.clone();
        let np = if self.app.controller.view.playing.is_some() { self.app.controller.tray_now_playing() } else { "Stopped".to_string() };
        // the tooltip and the media player name the announced song only, with any credential in it hidden
        let song = if self.app.controller.view.playing.is_some() { self.app.controller.shown_track_title() } else { String::new() };
        self.integration.sync(s.get_bool("tray_enabled", true), &s.get_str("tray_icon", "note"), &np, &song, &self.tray_favs_cache, self.app.controller.view.muted);
        let playing = self.app.controller.view.playing.as_ref();
        self.integration.set_playback(integration::Playback {
            playing: playing.is_some(),
            station: playing.map(|p| p.row.title.clone()).unwrap_or_default(),
            track: song,
            volume: self.app.controller.view.volume,
        });
    }
}

/// Pick which station to start: `prefer_last` tries `last` first ("Play last station"),
/// otherwise the table selection first ("Play").
fn pick_play_target(selected: Option<Row>, last: Option<Row>, prefer_last: bool) -> Option<Row> {
    if prefer_last { last.or(selected) } else { selected.or(last) }
}

/// What the status bar says when a station is clicked: `{title}  ·  {bitrate}k {codec}  ·  {url}`, the bitrate part only
/// when it is known. The path and an ordinary query stay. A user:password is dropped and a credential value is hidden.
/// Copy URL still copies the working address.
fn selected_row_text(r: &Row) -> String {
    let codec = r.format.replace("audio/", "");
    let bc = if r.bitrate > 0 { format!("{}k {}", r.bitrate, codec).trim().to_string() } else { String::new() };
    let url = st_core::security::display_url(&st_ui::address::shown(&r.url));
    [r.title.clone(), bc, url].iter().filter(|p| !p.is_empty()).cloned().collect::<Vec<_>>().join("  \u{b7}  ")
}

/// The saved list the Delete key takes a station out of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DeleteFrom {
    Local,
    Favorites,
}

/// Delete acts only while the saved list itself is on screen: Local, or the Favorites category. The results of a
/// search started from there are stations of other lists, and History is left alone.
pub(super) fn delete_from(service: Option<&str>, category: Option<&str>, in_search: bool) -> Option<DeleteFrom> {
    if in_search {
        return None;
    }
    match (service, category) {
        (Some(crate::list_providers::LOCAL), _) => Some(DeleteFrom::Local),
        (Some(crate::list_providers::FAVORITES), Some("Favorites")) => Some(DeleteFrom::Favorites),
        _ => None,
    }
}

#[cfg(test)]
include!("actions.tests.rs");
