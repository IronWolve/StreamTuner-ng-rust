//! The tray menu drawn by the app, because a desktop menu cannot follow the theme. It is the card from the owner's
//! picture: a rounded panel, a wrapping header (the song, the station and the stream, or "Not playing"), then the
//! transport row, mute, Favorites, Show and Quit. While a station plays, Stop stays highlighted and "Favorite this
//! station" is offered. While it is stopped, the transport row is Play or "Play last station", and a muted stream
//! says Unmute in red. A second popup lists the first 25 favourites. A popup stays on the usable area of the screen
//! that was clicked and scrolls when it is taller than that. It closes when it and its sibling lose the focus, on
//! Escape and after a pick. `--tray-menu-demo` holds both cards open so a capture can show them together.

use super::integration::{self, clip60, FavoriteEntry, Queue, UiEvent};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_core::identity::APP_NAME;
use st_ui::menuicons::{ink, menu_icon, submenu_arrow, MenuIcon};
use st_ui::wallpaper::to_render_image;
use st_ui::{color, Tokens};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

mod card;
mod layout;
pub(crate) use card::*;
pub(crate) use layout::*;

/// The card, measured from the picture: 396 px wide, 12 px corners.
const CARD_W: f32 = 396.0;
const PAD_X: f32 = 14.0;
const PAD_Y: f32 = 12.0;
const BORDER_W: f32 = 1.0;
const RADIUS: f32 = 12.0;
const ITEM_H: f32 = 36.0;
/// A separator is a 1 px line with 8 px of air on each side.
const SEP_H: f32 = 17.0;
const ICON: f32 = 16.0;
const ROW_L: f32 = 8.0;
const ICON_GAP: f32 = 12.0;
const FAVORITES_SHOWN: usize = 25;
const TITLE_LINES: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Text,
    Blue,
    Red,
}

#[derive(Clone)]
enum Action {
    Disabled,
    Event(UiEvent),
    Favorites,
}

#[derive(Clone)]
enum Row {
    Sep,
    Item { icon: Option<MenuIcon>, text: String, action: Action, tone: Tone, lit: bool },
}

fn item(icon: Option<MenuIcon>, text: &str, action: Action, tone: Tone, lit: bool) -> Row {
    Row::Item { icon, text: text.to_string(), action, tone, lit }
}

/// What the card is showing. The header strings are already composed.
#[derive(Clone)]
pub(crate) struct TrayFacts {
    pub playing: bool,
    pub title: String,
    pub subtitle: String,
    pub info: String,
    pub can_resume: bool,
    pub is_favorite: bool,
    pub muted: bool,
}

/// `(title, subtitle, info)` for the header. A station that has not announced a song uses its name as the title.
pub(crate) fn compose_header(playing: bool, song: &str, station: &str, service: &str, bitrate: u32, codec: &str) -> (String, String, String) {
    if !playing {
        return ("Not playing".into(), "Pick a station to start".into(), String::new());
    }
    let codec = codec_label(codec);
    let br = if bitrate > 0 { format!("{bitrate}k") } else { String::new() };
    let quality = [br, codec].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
    if !song.is_empty() {
        let info = [quality.as_str(), service].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" \u{b7} ");
        (song.to_string(), station.to_string(), info)
    } else {
        (if station.is_empty() { "Playing".into() } else { station.to_string() }, service.to_string(), quality)
    }
}

/// `audio/mpeg` and `mp3` both read as MP3. Anything else is the codec in capitals, without an `audio/` prefix.
fn codec_label(raw: &str) -> String {
    let t = raw.trim();
    let t = t.strip_prefix("audio/").or_else(|| t.strip_prefix("AUDIO/")).unwrap_or(t).trim();
    if t.is_empty() {
        return String::new();
    }
    t.to_ascii_lowercase().replace("mpeg", "mp3").to_ascii_uppercase()
}

fn show_label() -> String {
    format!("Show {APP_NAME}")
}

/// The rows under the header. Playing offers Stop (held highlighted) and Favorite this station. Stopped offers Play
/// or Play last station, and no favourite row.
fn main_rows(facts: &TrayFacts) -> Vec<Row> {
    let transport = if facts.playing {
        item(Some(MenuIcon::Stop), "Stop", Action::Event(UiEvent::Stop), Tone::Text, true)
    } else if facts.can_resume {
        item(Some(MenuIcon::Play), "Play last station", Action::Event(UiEvent::PlayLast), Tone::Text, false)
    } else {
        item(Some(MenuIcon::Play), "Play", Action::Event(UiEvent::Play), Tone::Text, false)
    };
    let mute = if facts.muted {
        item(Some(MenuIcon::Muted), "Unmute", Action::Event(UiEvent::ToggleMute), Tone::Red, false)
    } else {
        item(Some(MenuIcon::Speaker), "Mute", Action::Event(UiEvent::ToggleMute), Tone::Text, false)
    };
    let mut rows = vec![transport, mute, Row::Sep];
    if facts.playing {
        let label = if facts.is_favorite { "Remove favorite" } else { "Favorite this station" };
        rows.push(item(Some(MenuIcon::Favorite), label, Action::Event(UiEvent::FavoritePlaying), Tone::Text, false));
    }
    rows.push(item(Some(MenuIcon::Stars), "Favorites", Action::Favorites, Tone::Text, false));
    rows.push(Row::Sep);
    rows.push(item(Some(MenuIcon::Window), &show_label(), Action::Event(UiEvent::ShowWindow), Tone::Blue, false));
    rows.push(Row::Sep);
    rows.push(item(Some(MenuIcon::Quit), "Quit", Action::Event(UiEvent::Quit), Tone::Text, false));
    rows
}

/// The Favorites submenu: the first 25 titles, a question mark for a blank one, or one disabled row.
fn favorite_rows(titles: &[FavoriteEntry]) -> Vec<Row> {
    if titles.is_empty() {
        return vec![item(None, "(none yet)", Action::Disabled, Tone::Text, false)];
    }
    titles
        .iter()
        .take(FAVORITES_SHOWN)
        .map(|favorite| item(None, &if favorite.title.is_empty() { "?".to_string() } else { clip60(&favorite.title) }, Action::Event(UiEvent::Favorite(favorite.url.clone())), Tone::Text, false))
        .collect()
}

fn row_h(row: &Row) -> f32 {
    if matches!(row, Row::Sep) { SEP_H } else { ITEM_H }
}

fn rows_h(rows: &[Row]) -> f32 {
    rows.iter().map(row_h).sum()
}

/// `--tray-menu-demo` (development): open both cards once at start, so a headless capture can show them.
static DEMO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_demo(on: bool) {
    DEMO.store(on, std::sync::atomic::Ordering::SeqCst);
}

pub(crate) fn demo() -> bool {
    DEMO.load(std::sync::atomic::Ordering::SeqCst)
}

/// A physical screen point in the units of a screen with this scale.
fn logical(x: i32, y: i32, scale: f32) -> Point<Pixels> {
    point(px(x as f32 / scale), px(y as f32 / scale))
}

impl super::RootView {
    fn tray_look(&self, window: &Window, cx: &App) -> Look {
        let ratio = window.scale_factor();
        let family = self.app.controller.deps().settings.get_str("app_font_family", "");
        Look { t: st_ui::tokens(cx).clone(), family, font_px: self.font_px, ratio, queue: self.integration.queue(), screen: None }
    }

    /// The card for what is playing now.
    fn tray_facts(&self) -> TrayFacts {
        let view = &self.app.controller.view;
        let Some(playing) = view.playing.as_ref() else {
            return TrayFacts { playing: false, title: "Not playing".into(), subtitle: "Pick a station to start".into(), info: String::new(), can_resume: self.last_row.is_some(), is_favorite: false, muted: view.muted };
        };
        let station = playing.row.title.clone();
        let song = st_player::clean_icy_title(&self.app.controller.shown_track_title());
        let song = if song == station { String::new() } else { song };
        let snap = self.app.controller.deps().player.snapshot();
        let bitrate = if snap.bitrate_kbps > 0 { snap.bitrate_kbps } else { playing.row.bitrate };
        let codec_raw = if snap.codec.is_empty() { playing.row.format.as_str() } else { snap.codec.as_str() };
        let service = self.app.controller.deps().host.meta(&playing.source).map(|m| m.title).unwrap_or_default();
        let (title, subtitle, info) = compose_header(true, &song, &station, &service, bitrate, codec_raw);
        TrayFacts { playing: true, title, subtitle, info, can_resume: self.last_row.is_some(), is_favorite: self.app.controller.is_favorite(&playing.row.url), muted: view.muted }
    }

    /// Open the tray card for a click at a physical screen position (a second click replaces the first card).
    pub(crate) fn open_tray_menu(&mut self, x: i32, y: i32, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(old) = self.tray_menu.take() {
            old.close_all(cx);
        }
        let mut look = self.tray_look(window, cx);
        let facts = self.tray_facts();
        let favs = self.tray_favorites();
        // the screen under the click, with its own scale: the main window may be on another screen with another one
        let (screen, scale) = match integration::monitor_at(x, y) {
            Some((id, scale)) => (Some(DisplayId::new(id)), scale),
            None => (None, window.scale_factor()),
        };
        look.screen = screen;
        if screen.is_some() {
            look.ratio = scale;
        }
        let anchor = logical(x, y, scale);
        self.tray_menu = Some(open_main(window, cx, &facts, &favs, look, anchor, false));
    }

    /// Both cards from the picture, held open: playing on the left, stopped and muted on the right.
    pub(crate) fn open_tray_samples(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let look = self.tray_look(window, cx);
        let playing = TrayFacts {
            playing: true,
            title: "Stephen Miller Just Pledged Absolute Loyalty to President Trump | 11/9/26".into(),
            subtitle: "Pat Gray Unleashed".into(),
            info: "128k MP3 \u{b7} SomaFM".into(),
            can_resume: true,
            is_favorite: false,
            muted: false,
        };
        let stopped = TrayFacts { playing: false, title: "Not playing".into(), subtitle: "Pick a station to start".into(), info: String::new(), can_resume: true, is_favorite: false, muted: true };
        let favs = self.tray_favorites();
        let _ = open_main(window, cx, &playing, &favs, look.clone(), point(px(36.0), px(28.0)), true);
        let _ = open_main(window, cx, &stopped, &favs, look, point(px(460.0), px(28.0)), true);
    }
}

#[cfg(test)]
include!("traymenu.tests.rs");
