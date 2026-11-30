//! The desktop shell (feature `desktop`): the main window, its panes and the timers that drive the controller.
//! Sizes are the measured ones of plan 4.18, in logical pixels.

use crate::bootstrap::{self, App};
use crate::controller::{SearchScope, ServiceEntry};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::Disableable as _;
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_core::identity;
use st_core::{Row, Status};
use st_store::paths::DataDir;
use st_theme::Theme;
use st_ui::table::{FieldFilter, StationTable, TableEvent};
use st_ui::{apply_theme, color, tokens};
use std::ops::Range;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

mod dialogs;
mod dialogwin;
mod fields;
mod files;
mod icons_ui;
mod integration;
mod menus;
mod options;
mod panes;
mod prefs;
mod shutdown;
mod sidebar;
mod songs_ui;
mod traymenu;
mod viz_ui;
mod wallpaper;

actions!(streamtuner, [OpenLocation, AddStation, Quit, ReloadCurrent, ReloadAll, OpenOptions, FocusSearch, SearchAllSources, ToggleFavorite, StopPlayback, TogglePlay, SpacePlay, ToggleMute, ClearSearch, VolumeUp, VolumeDown, NavBack, NavForward, MenuFile, MenuView, MenuServices, MenuPlayback, MenuTools, MenuHelp, NextPane, PrevPane]);

const MENU_H: f32 = 22.0;
const TOOLBAR_H: f32 = 44.0;
const PLAYER_H: f32 = 39.0;
const STATUS_H: f32 = 22.0;
const PANE_HEADER_H: f32 = 28.0;
const SERVICE_ROW_H: f32 = 32.0;
const CATEGORY_ROW_H: f32 = 29.0;
const MARGIN: f32 = 6.0;
const HANDLE: f32 = 4.0;
/// A pane drag leaves at least this much of the station list.
const STATION_MIN: f32 = 200.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    Loaded,
    ThisSource,
    AllSources,
}

pub struct RootView {
    pub(crate) app: App,
    pub(crate) table: Entity<StationTable>,
    pub(crate) search: Entity<InputState>,
    pub(crate) volume: Entity<SliderState>,
    favorite_star: Option<(FavoriteStar, Arc<RenderImage>)>,
    pub(crate) themes: Vec<Theme>,
    pub(crate) theme_id: String,
    pub(crate) last_rev: u64,
    pub(crate) ticks: u32,
    pub(crate) services_w: f32,
    pub(crate) categories_w: f32,
    pub(crate) search_scope: Scope,
    pub(crate) filter_seq: u64,
    /// A search or field filter whose counts the status line has yet to say.
    pub(crate) match_report: Option<MatchReport>,
    /// The Fields box's filters by feed (column key, filter); they last for the session.
    pub(crate) field_filters: std::collections::HashMap<String, Vec<(String, FieldFilter)>>,
    pub(crate) font_px: f32,
    /// The level meter or history in the player bar.
    pub(crate) viz: Entity<viz_ui::VizView>,
    /// Scroll positions of the Services and Categories lists.
    pub(crate) svc_scroll: ScrollHandle,
    pub(crate) cats_scroll: UniformListScrollHandle,
    /// Keyboard focus of the two lists, and their type-ahead.
    pub(crate) svc_focus: FocusHandle,
    pub(crate) cat_focus: FocusHandle,
    pub(crate) svc_typed: panes::TypeAhead,
    pub(crate) cat_typed: panes::TypeAhead,
    /// The main window's bounds as of the last frame, for centring dialog windows over it.
    pub(crate) win_bounds: Bounds<Pixels>,
    /// The right-click menu of the player bar is open: its hover tip stays away so it does not cover the first items.
    np_menu: bool,
    data_rev_seen: u64,
    /// The service and category the search box belongs to; leaving them empties it.
    list_seen: Shown,
    /// The categories the list was last drawn with: a new set opens at the top, with the current one in view.
    cats_seen: Vec<String>,
    extra_cid: Option<String>,
    /// Whether the columns now applied are those of a list that mixes services.
    mixed_seen: bool,
    /// The category whose icons are still wanted. Leaving it drops the ones still queued.
    icon_category: Option<String>,
    dragging: Option<u8>,
    pub(crate) closing: Option<std::time::Instant>,
    pub(crate) retry_pending: bool,
    pub(crate) shut: bool,
    pub(crate) closing_engine: Option<std::sync::mpsc::Receiver<()>>,
    /// The last station that started playing. Play with nothing selected resumes it.
    last_row: Option<Row>,
    pub(crate) wp: wallpaper::WallpaperState,
    pub(crate) icons: Arc<icons_ui::IconManager>,
    pub(crate) integration: integration::Integration,
    /// The menu bar: its menus, the built menu of each while it is open, and which one is open.
    pub(crate) menu_defs: Vec<(&'static str, char, menus::MenuBuilder)>,
    pub(crate) menu_slots: Vec<std::rc::Rc<std::cell::RefCell<Option<Entity<PopupMenu>>>>>,
    pub(crate) open_menu: Option<usize>,
    /// Set when a menu was just built: its first frame hands it the keyboard.
    pub(crate) menu_focus: Vec<std::rc::Rc<std::cell::Cell<bool>>>,
    /// The window's own focus: shortcuts work from the first frame and after a menu or dialog closes.
    pub(crate) focus: FocusHandle,
    pub(crate) window_hidden: bool,
    /// The open tray menu, if any.
    pub(crate) tray_menu: Option<std::rc::Rc<traymenu::Session>>,
    icon_repaint_at: Option<std::time::Instant>,
    sort_seen: u64,
    art_url: String,
    /// The favourites list the table last drew its stars from (the store makes a new list for every change).
    favs_seen: Arc<Vec<Row>>,
    /// The open Theme submenu, the ids in its order, and the row the arrow keys are on.
    theme_menu: Option<Entity<PopupMenu>>,
    theme_ids: Vec<String>,
    theme_cursor: usize,
    /// Owns the key hook. Dropping it would unregister the hook, so the field is kept and not read.
    #[allow(dead_code)]
    theme_keys: Subscription,
}

pub(crate) fn dot(status: Option<Status>) -> Hsla {
    let c = status.map_or([120, 120, 120], |s| {
        let (r, g, b) = s.dot_color();
        [r, g, b]
    });
    color(c)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FavoriteStar {
    filled: bool,
    ink: [u8; 3],
    alpha: u8,
    pixels: u32,
}

impl RootView {
    pub fn new(app: App, themes: Vec<Theme>, theme_id: String, window: &mut Window, cx: &mut Context<Self>) -> RootView {
        window.set_window_title(identity::APP_NAME);
        let mut app = app;
        app.controller.start();
        // data files the stores kept but could not load: tell the user once, after the first screen is set
        let notes = std::mem::take(&mut app.load_errors);
        app.controller.show_startup_notes(notes);
        let fav_book = app.controller.deps().bookmarks.clone();
        let is_fav: st_ui::table::FavFn = Arc::new(move |u: &str| fav_book.is_favorite(u));
        let table = cx.new(|cx| StationTable::new(is_fav, cx));
        cx.subscribe(&table, |this, _t, ev: &TableEvent, cx| this.on_table(ev, cx)).detach();
        let me = cx.entity();
        table.update(cx, |t, _| {
            t.set_context_menu(std::rc::Rc::new(move |menu, row, window, cx| {
                let m = me.clone();
                let mc = me.clone();
                let r = row.clone();
                let is_fav = m.read(cx).app.controller.is_favorite(&r.url);
                let in_local = m.read(cx).app.controller.view.current_service.as_deref() == Some("local");
                let (m1, r1) = (m.clone(), r.clone());
                let (m2, r2) = (m.clone(), r.clone());
                let (m3, r3) = (m.clone(), r.clone());
                let (m4, r4) = (m.clone(), r.clone());
                let r6 = r.clone();
                let (m7, r7) = (m.clone(), r.clone());
                let (m5, r5) = (m.clone(), r.clone());
                // the song: the live track when this is the station that is playing, else what its list says is on now
                let song = match m.read(cx).app.controller.view.playing.as_ref() {
                    Some(p) if p.row.url == r.url && !p.row.playing.is_empty() => p.row.playing.clone(),
                    _ => r.playing.clone(),
                };
                let m8 = m.clone();
                let song8 = song.clone();
                let mut menu = menu
                    .item(gpui_kit::component::menu::PopupMenuItem::new("Play").on_click(move |_e, _w, cx| {
                        m1.update(cx, |t, cx| {
                            t.app.controller.play(&r1);
                            cx.notify();
                        })
                    }))
                    .item(gpui_kit::component::menu::PopupMenuItem::new(if is_fav { "Remove favorite" } else { "\u{2605} Favorite" }).on_click(move |_e, _w, cx| {
                        m2.update(cx, |t, cx| {
                            t.toggle_favorite_row(&r2, cx);
                            cx.notify();
                        })
                    }))
                    .separator()
                    .item(gpui_kit::component::menu::PopupMenuItem::new("Copy URL").on_click(move |_e, _w, cx| {
                        let text = st_core::security::copy_url(&st_ui::address::shown(&r3.url));
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        m3.update(cx, |t, cx| {
                            t.app.controller.set_status("URL copied", false, Some(3));
                            cx.notify();
                        })
                    }))
                    ;
                // only a station that has a song gets the item: each feed differs, and many have no Now Playing
                if !song.is_empty() {
                    menu = menu.item(gpui_kit::component::menu::PopupMenuItem::new("Copy song").on_click(move |_e, _w, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(song8.clone()));
                        m8.update(cx, |t, cx| {
                            t.app.controller.set_status("Song copied", false, Some(3));
                            cx.notify();
                        })
                    }));
                    menu = menu.item(songs_ui::search_item(&song));
                }
                // every station can be looked up, also a saved favorite that has no song
                if !r.title.trim().is_empty() {
                    menu = menu.item(songs_ui::station_search_item(&r.title));
                }
                let mut menu = menu
                    .item(gpui_kit::component::menu::PopupMenuItem::new("Info\u{2026}").on_click(move |_e, window, cx| {
                        let row = r6.clone();
                        m4.update(cx, |t, cx| t.station_info_dialog(row, window, cx));
                    }))
                    .item(gpui_kit::component::menu::PopupMenuItem::new("Recache icon").on_click(move |_e, _w, cx| {
                        let row = r7.clone();
                        m7.update(cx, |t, cx| {
                            if t.icons.recache(&row) {
                                t.app.controller.set_status(&format!("Re-caching icon for {}\u{2026}", row.title), false, None);
                            } else {
                                t.app.controller.set_status(crate::pool::QUEUE_FULL, true, Some(5));
                            }
                            cx.notify();
                        });
                    }));
                if st_core::security::valid_url(&r.homepage, false, true, false) {
                    menu = menu.item(gpui_kit::component::menu::PopupMenuItem::new("Open Website").on_click(move |_e, _w, cx| cx.open_url(&r4.homepage)));
                }
                if in_local {
                    menu = menu.separator().item(gpui_kit::component::menu::PopupMenuItem::new("Remove from Local").on_click(move |_e, _w, cx| {
                        m5.update(cx, |t, cx| {
                            t.app.controller.remove_local(&r5.url);
                            cx.notify();
                        })
                    }));
                }
                // choose the fields for this feed
                menu.separator().submenu("Columns", window, cx, move |sub, _w, cx| menus::columns_items(sub, &mc, cx))
            }));
        });
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter loaded stations"));
        cx.subscribe(&search, |this, input, ev: &InputEvent, cx| match ev {
            InputEvent::Change => {
                if this.search_scope == Scope::Loaded {
                    this.schedule_filter(cx);
                } else if input.read(cx).value().trim().is_empty() {
                    // emptying the box leaves a search view
                    this.app.controller.back_to_category();
                    cx.notify();
                }
            }
            InputEvent::PressEnter { .. } => {
                if this.search_scope == Scope::Loaded {
                    this.apply_filter(cx);
                } else {
                    this.run_search(cx);
                }
            }
            _ => {}
        })
        .detach();
        let vol0 = app.controller.view.volume as f32;
        let volume = cx.new(|_| SliderState::new().min(0.0).max(100.0).step(1.0).default_value(vol0));
        cx.subscribe(&volume, |this, _s, ev: &SliderEvent, cx| {
            if let SliderEvent::Change(v) = ev {
                let was = this.app.controller.view.muted;
                this.app.controller.set_volume(v.start().round() as i32);
                if was {
                    this.sync_integration();
                }
                cx.notify();
            }
        })
        .detach();
        // the poll loop: drains finished background work every 40 ms and runs the 1 s status tick
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(40)).await;
            if this.update_in(cx, |this, window, cx| this.tick(window, cx)).is_err() {
                break;
            }
        })
        .detach();
        let saved = app.controller.deps().settings.get("pane_sizes", &serde_json::json!([]));
        let (sw, cw) = match saved.as_array().map(|a| a.iter().map(|v| v.as_i64()).collect::<Vec<_>>()) {
            Some(v) if v.len() == 3 && v.iter().all(|x| x.is_some_and(|n| n >= 0)) => (v[0].unwrap() as f32, v[1].unwrap() as f32),
            _ => (160.0, 170.0),
        };
        let me = cx.entity();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let icons = {
            let root = app.themes_dir.parent().map(|p| p.to_path_buf()).unwrap_or_default();
            let threads = app.controller.deps().settings.get_int("io_threads", 4).clamp(1, 32) as usize;
            Arc::new(icons_ui::IconManager::new(crate::icons::IconStore::new(&root, app.http.clone()), app.controller.deps().settings.clone(), threads))
        };
        let integration = {
            let s = app.controller.deps().settings.clone();
            integration::Integration::new(s.get_bool("tray_enabled", true), &s.get_str("tray_icon", "note"))
        };
        table.update(cx, |t, _| {
            let m = me.clone();
            t.set_header_menu(std::rc::Rc::new(move |menu, _w, cx| menus::columns_items(menu, &m, cx)));
            // a routing token is shown, sorted and copied as the public address its source gives for it
            let addresses = app.controller.deps().host.clone();
            st_ui::address::set_provider(Arc::new(move |url: &str| addresses.public_address(url)));
            let ic = icons.clone();
            t.set_icon_provider(Arc::new(move |row: &Row| ic.lookup(row)));
            // no picture yet: the service's own mark, the same stand-in the sidebar uses
            let host = app.controller.deps().host.clone();
            let marks = icons.clone();
            t.set_icon_mark(Arc::new(move |row: &Row| {
                let id = row.source.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| marks.current_service());
                host.meta(&id).and_then(|m| m.icon_emoji)
            }));
        });
        let font_px = app.controller.deps().settings.get_int("app_font_size", 14).clamp(8, 28) as f32;
        let favs_seen = app.controller.deps().bookmarks.favorites();
        let theme_hook = me.clone();
        let theme_keys = cx.intercept_keystrokes(move |ev, window, cx| menus::on_theme_key(&theme_hook, ev, window, cx));
        let mut view = RootView { app, table, search, volume, favorite_star: None, themes, theme_id, last_rev: u64::MAX, ticks: 0, services_w: sw.clamp(0.0, 2000.0), categories_w: cw.clamp(0.0, 2000.0), search_scope: Scope::Loaded, filter_seq: 0, match_report: None, field_filters: Default::default(), font_px, viz: cx.new(|_| viz_ui::VizView::new()), svc_scroll: ScrollHandle::new(), cats_scroll: UniformListScrollHandle::new(), svc_focus: cx.focus_handle(), cat_focus: cx.focus_handle(), svc_typed: Default::default(), cat_typed: Default::default(), np_menu: false, win_bounds: Bounds::default(), data_rev_seen: 0, list_seen: (None, None), cats_seen: Vec::new(), extra_cid: None, mixed_seen: false, icon_category: None, dragging: None, closing: None, retry_pending: false, shut: false, closing_engine: None, last_row: None, wp: wallpaper::WallpaperState::new(), icons, integration, menu_defs: menus::menu_defs(&me), menu_slots: (0..6).map(|_| Default::default()).collect(), open_menu: None, menu_focus: (0..6).map(|_| Default::default()).collect(), focus: focus.clone(), window_hidden: false, tray_menu: None, icon_repaint_at: None, sort_seen: 0, art_url: String::new(), favs_seen, theme_menu: None, theme_ids: Vec::new(), theme_cursor: 0, theme_keys };
        view.data_rev_seen = view.app.controller.data_rev;
        view.apply_columns_from_settings(cx);
        view.sync_wallpaper(cx);
        view.reapply_appearance(cx);
        view
    }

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

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shut { return; }
        self.ticks += 1;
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
        if self.poll_wallpaper(window, cx) {
            // the picture arrived, or it could not be read: the panels follow whether one is really there
            self.reapply_appearance(cx);
            changed = true;
        }
        if self.ticks % 25 == 0 {
            self.app.controller.tick_1s();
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
        // the table is drawn from a saved paint: it repaints only when told, and it paints its stars from the store. A change
        // made on a worker thread (an import) reaches no caller here, so the list the stars came from is compared
        let favs = self.app.controller.deps().bookmarks.favorites();
        if !Arc::ptr_eq(&favs, &self.favs_seen) {
            self.favs_seen = favs;
            self.table.update(cx, |_, cx| cx.notify());
        }
        // another service or category: the search box and its filter belonged to the list that was left
        let view = &self.app.controller.view;
        let moved = view.current_service != self.list_seen.0 || view.current_category != self.list_seen.1;
        let replaced = view.categories != self.cats_seen;
        if moved || replaced {
            let now = (view.current_service.clone(), view.current_category.clone());
            let was = std::mem::replace(&mut self.list_seen, now);
            if replaced {
                self.cats_seen = view.categories.clone();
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
        let category = self.app.controller.view.current_category.clone();
        if category != self.icon_category {
            self.icon_category = category;
            self.icons.drop_pending();
        }
        if self.ticks % 25 == 1 {
            self.icons.refresh_mode();
            // a row's icon depends on the icon mode, the feed's icon switch and a retry time, all read as the row is painted
            // and none of them an event: draw the table again once a second, as the status tick used to do for it
            self.table.update(cx, |_, cx| cx.notify());
            let host = self.app.controller.deps().host.clone();
            let wanted: Vec<(String, String)> = self.app.controller.view.services.iter().filter(|s| s.id != "bookmarks" && s.id != "local").filter_map(|s| host.meta(&s.id).map(|m| (s.id.clone(), m.homepage))).collect();
            self.icons.request_services(&wanted);
        }
        let playing_url = self.app.controller.view.playing.as_ref().map(|p| p.row.url.clone()).unwrap_or_default();
        if playing_url != self.art_url {
            self.art_url = playing_url;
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
        self.update_viz(window, cx);
        for (title, body) in self.app.controller.take_notifications() {
            integration::notify(&title, &body);
        }
        if self.ticks % 25 == 2 {
            self.sync_integration();
        }
        for ev in self.integration.poll() {
            self.on_integration(ev, window, cx);
            changed = true;
        }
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
        // after the rows: counts of a feed just entered are said from its own stations
        if self.match_report == Some(MatchReport::Fields) {
            self.report_matches(cx);
        }
        if changed {
            cx.notify();
        }
    }

    fn on_integration(&mut self, ev: integration::UiEvent, window: &mut Window, cx: &mut Context<Self>) {
        use integration::{MediaKey, UiEvent};
        match ev {
            UiEvent::ToggleWindow => {
                // the window's own state decides, not only our flag: a minimise from the title bar never touched the flag
                self.window_hidden = integration::click_hides_window(self.window_hidden, window.is_visible());
                integration::set_window_visible(window, !self.window_hidden);
            }
            UiEvent::ShowWindow => {
                self.window_hidden = false;
                integration::set_window_visible(window, true);
            }
            UiEvent::PlayStop | UiEvent::Media(MediaKey::PlayPause) => self.toggle_play(cx),
            intent @ (UiEvent::Play | UiEvent::Pause) => match integration::explicit_act(&intent, self.app.controller.view.playing.is_some()) {
                Some(integration::Act::Start) => self.play_selected_or_last(cx),
                Some(integration::Act::Stop) => self.app.controller.stop(),
                None => {}
            },
            UiEvent::ToggleMute => self.set_mute_from_ui(cx),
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
    fn play_relative(&mut self, delta: isize, cx: &mut Context<Self>) {
        let row = self.table.update(cx, |t, cx| t.select_relative(delta, cx));
        if let Some(r) = row {
            self.app.controller.play(&r);
        }
    }

    /// Volume ±5 with the status text for 1.5 s. A change also un-mutes.
    fn nudge_volume(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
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

    fn on_table(&mut self, ev: &TableEvent, cx: &mut Context<Self>) {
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
    fn delete_selected(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.table.read(cx).selected_row() else { return };
        let service = self.app.controller.view.current_service.as_deref();
        let category = self.app.controller.view.current_category.as_deref();
        if service == Some(crate::list_providers::LOCAL) {
            self.app.controller.remove_local(&row.url);
        } else if service == Some(crate::list_providers::FAVORITES) && category == Some("Favorites") && self.app.controller.is_favorite(&row.url) {
            self.toggle_favorite_row(&row, cx);
        } else {
            return;
        }
        cx.notify();
    }

    /// The loaded-list filter waits 220 ms after the last keystroke.
    fn schedule_filter(&mut self, cx: &mut Context<Self>) {
        self.filter_seq += 1;
        let seq = self.filter_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(220)).await;
            let _ = this.update(cx, |this, cx| {
                if this.filter_seq == seq {
                    this.apply_filter(cx);
                }
            });
        })
        .detach();
    }

    /// Apply the typed text to the table now (Enter, the debounce firing, or switching back to the loaded list).
    pub(crate) fn apply_filter(&mut self, cx: &mut Context<Self>) {
        self.filter_seq += 1;
        let text = self.search.read(cx).value().to_string();
        self.table.update(cx, |t, cx| t.set_filter(&text, cx));
        self.match_report = (!text.trim().is_empty()).then_some(MatchReport::Search);
        self.report_matches(cx);
        cx.notify();
    }

    /// Say how many stations the last search or field filter left. A long list is narrowed away from the screen: the
    /// counts are then read when the table says it has them (`TableEvent::Narrowed`).
    pub(crate) fn report_matches(&mut self, cx: &mut Context<Self>) {
        if self.table.read(cx).settling() {
            return;
        }
        let Some(report) = self.match_report else { return };
        let (shown, total) = self.table.read(cx).counts();
        if !has_counts(report, total) {
            return;
        }
        self.match_report = None;
        self.app.controller.set_status(&match_message(report, shown, total), false, None);
    }

    /// Enter or the Search button: a server scope asks the provider; the loaded-list scope already filters as you type.
    pub(crate) fn run_search(&mut self, cx: &mut Context<Self>) {
        let text = self.search.read(cx).value().to_string();
        match self.search_scope {
            Scope::Loaded => self.apply_filter(cx),
            Scope::ThisSource => {
                let supports = self.app.controller.view.current_service.as_deref().and_then(|c| self.app.controller.deps().host.meta(c)).is_some_and(|m| m.has_search);
                if text.trim().is_empty() {
                    self.app.controller.back_to_category();
                } else if supports {
                    self.app.controller.set_search(&text, SearchScope::ThisSource);
                } else {
                    self.app.controller.set_status("This service supports filtering its loaded list; choose Loaded list", false, Some(4));
                }
            }
            Scope::AllSources => self.app.controller.set_search(&text, SearchScope::AllSources),
        }
        cx.notify();
    }

    /// Switching to a server scope stops the debounce and clears the table filter without clearing the text;
    /// switching back re-applies the filter at once.
    pub(crate) fn set_scope(&mut self, scope: Scope, window: &mut Window, cx: &mut Context<Self>) {
        self.search_scope = scope;
        self.filter_seq += 1;
        let ph = if scope == Scope::Loaded { "Filter loaded stations" } else { "Search stations\u{2026}" };
        self.search.update(cx, |s, cx| s.set_placeholder(ph, window, cx));
        if scope == Scope::Loaded {
            self.apply_filter(cx);
        } else {
            self.table.update(cx, |t, cx| t.set_filter("", cx));
            self.match_report = None;
        }
        cx.notify();
    }

    /// Empty the search box and the table's filter with it (the box does not report a value set from here).
    fn empty_search_box(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        self.table.update(cx, |t, cx| t.set_filter("", cx));
        if self.match_report == Some(MatchReport::Search) {
            self.match_report = None;
        }
        self.filter_seq += 1;
    }

    /// Esc: empty the search box from anywhere in the window; the notice keeps its previous text.
    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.empty_search_box(window, cx);
        if self.search_scope != Scope::Loaded {
            self.app.controller.back_to_category();
        }
        cx.notify();
    }

    /// A pane or visualiser drag is over: save the pane sizes.
    fn end_drags(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.viz.update(cx, |v, _| v.end_drag());
        if self.dragging.take().is_some() {
            let total: f32 = window.bounds().size.width.into();
            let rest = (total - 2.0 * MARGIN - 2.0 * HANDLE - self.services_w - self.categories_w).max(0.0);
            let v = serde_json::json!([self.services_w.round() as i64, self.categories_w.round() as i64, rest.round() as i64]);
            let _ = self.app.controller.deps().settings.set("pane_sizes", v);
        }
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if self.app.controller.view.playing.is_some() {
            self.app.controller.stop();
        } else {
            self.play_selected_or_last(cx);
        }
        cx.notify();
    }

    /// Play the selected row, or the last station that played, or say that nothing is selected.
    pub(crate) fn play_selected_or_last(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = self.table.read(cx).selected_row().or_else(|| self.last_row.clone()) {
            self.app.controller.play(&r);
        } else {
            self.app.controller.set_status("Select a station to play", false, Some(4));
        }
    }

    /// Mouse Back and Forward. A press steps; the release is swallowed too, so a list never sees the button.
    fn side_button(&mut self, button: &MouseButton, press: bool, window: &Window, cx: &mut Context<Self>) {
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

    fn tray_favorites(&self) -> Vec<integration::FavoriteEntry> {
        self.app.controller.deps().bookmarks.favorites().iter().take(25).map(|row| {
            integration::FavoriteEntry { title: row.title.clone(), url: row.url.clone() }
        }).collect()
    }

    /// The tray icon, its tooltip and the media-player line. Cheap when nothing changed.
    fn sync_integration(&mut self) {
        let s = self.app.controller.deps().settings.clone();
        let favs = self.tray_favorites();
        let np = if self.app.controller.view.playing.is_some() { self.app.controller.view.player_text.clone() } else { "Stopped".to_string() };
        self.integration.sync(s.get_bool("tray_enabled", true), &s.get_str("tray_icon", "note"), &np, &favs, self.app.controller.view.muted);
        let playing = self.app.controller.view.playing.as_ref();
        self.integration.set_playback(integration::Playback {
            playing: playing.is_some(),
            station: playing.map(|p| p.row.title.clone()).unwrap_or_default(),
            track: if playing.is_some() { self.app.controller.track_title().to_string() } else { String::new() },
        });
    }

    /// The now-playing artwork: bottom-left of the Services pane, 56 to 140 px wide, hidden when art is off or nothing plays.
    fn art_box(&self, t: &st_ui::Tokens) -> Option<AnyElement> {
        if !self.app.controller.deps().settings.get_bool("show_album_art", true) || self.art_url.is_empty() {
            return None;
        }
        let image = self.icons.art_for(&self.art_url).or_else(|| {
            let src = self.app.controller.view.playing.as_ref().map(|p| p.source.clone())?;
            self.icons.service_image(&src)
        })?;
        let natural: f32 = i32::from(image.size(0).width) as f32;
        let w = natural.clamp(56.0, 140.0);
        Some(div().absolute().left(px(6.0)).bottom(px(6.0)).w(px(w)).p(px(1.0)).bg(t.panel).border_1().border_color(t.popup_border).rounded(px(6.0)).overflow_hidden().child(img(ImageSource::Render(image)).w(px(w - 2.0)).object_fit(ObjectFit::Contain)).into_any_element())
    }

    /// A pane's heading; the pane that has the keyboard shows an accent line under it.
    fn pane_header(t: &st_ui::Tokens, text: &str, focused: bool) -> impl IntoElement {
        div().h(px(PANE_HEADER_H)).w_full().px_2().flex().items_center().bg(t.panel2).text_color(t.text).font_weight(FontWeight::BOLD).border_b_2().border_color(if focused { t.focus } else { t.panel2 }).child(text.to_string())
    }

    fn service_row(&self, i: usize, s: &ServiceEntry, selected: bool, t: &st_ui::Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let id = s.id.clone();
        let (id_ctx, id_menu, me) = (s.id.clone(), s.id.clone(), cx.entity());
        div()
            .id(("svc", i))
            .h(px(SERVICE_ROW_H))
            // a long name widens the list, which then scrolls sideways
            .min_w_full()
            .flex_none()
            .px_2()
            .gap_2()
            .flex()
            .items_center()
            .when(selected, |d| d.bg(t.on).text_color(t.on_text))
            .when(!selected, |d| d.text_color(t.text).hover(|h| h.bg(t.panel2)))
            .child(match (self.icons.service_image(&s.id), s.icon.clone()) {
                (Some(i), _) => img(ImageSource::Render(i)).w(px(18.0)).h(px(18.0)).flex_none().object_fit(ObjectFit::Contain).into_any_element(),
                (None, Some(e)) => div().w(px(18.0)).h(px(18.0)).flex_none().flex().items_center().justify_center().child(e).into_any_element(),
                (None, None) => div().w(px(18.0)).h(px(18.0)).flex_none().flex().items_center().justify_center().child(div().size(px(8.0)).rounded_full().bg(t.dim)).into_any_element(),
            })
            .child(div().flex_none().whitespace_nowrap().child(s.title.clone()))
            .when(self.has_field_filters(&s.id), |d| d.child(div().ml_auto().flex_none().text_size(px(11.0)).text_color(if selected { t.on_text } else { t.lit }).child("filtered")))
            .on_click(cx.listener(move |this, _e, _w, cx| {
                this.app.controller.select_service(&id);
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, _e, _w, cx| {
                // a right-click is a service switch, then the menu opens
                this.app.controller.select_service(&id_ctx);
                cx.notify();
            }))
            .context_menu(move |menu, window, cx| sidebar::service_menu(menu, &me, &id_menu, window, cx))
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.win_bounds = window.bounds();
        let t = tokens(cx).clone();
        // borrowed, not copied: this runs for every repaint, and the elements below take their own copies of what they show
        let v = &self.app.controller.view;
        let services: Vec<AnyElement> = v
            .services
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let sel = v.current_service.as_deref() == Some(s.id.as_str());
                let row = self.service_row(i, s, sel, &t, cx);
                if i == 2 {
                    div().min_w_full().flex_none().flex().flex_col().items_start().child(div().h(px(9.0))).child(row).into_any_element()
                } else {
                    row.into_any_element()
                }
            })
            .collect();
        // a feed can have hundreds of categories: only the rows in view are built, as in the station table
        let categories = uniform_list(
            "category-rows",
            if v.categories_loading { 1 } else { v.categories.len() },
            cx.processor(move |this, range: Range<usize>, _window, cx| {
                let t = tokens(cx).clone();
                let v = &this.app.controller.view;
                if v.categories_loading {
                    return vec![div().h(px(CATEGORY_ROW_H)).px_2().flex().items_center().text_color(t.dim).child("Loading\u{2026}").into_any_element()];
                }
                range
                    .filter_map(|i| {
                        let c = v.categories.get(i)?;
                        let sel = v.current_category.as_deref() == Some(c.as_str());
                        let name = c.clone();
                        Some(
                            div()
                                .id(("cat", i))
                                .h(px(CATEGORY_ROW_H))
                                .w_full()
                                .px_2()
                                .flex()
                                .items_center()
                                .whitespace_nowrap()
                                .when(sel, |d| d.bg(t.on).text_color(t.on_text))
                                .when(!sel, |d| d.text_color(t.text).hover(|h| h.bg(t.panel2)))
                                .child(c.clone())
                                .on_click(cx.listener(move |this, ev: &ClickEvent, _w, cx| {
                                    if ev.click_count() >= 2 {
                                        this.app.controller.reload();
                                    } else {
                                        this.app.controller.select_category(&name);
                                    }
                                    cx.notify();
                                }))
                                .into_any_element(),
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.cats_scroll)
        // as wide as the longest name, so that one scrolls into view
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .with_width_from_item(v.categories.iter().enumerate().max_by_key(|(_, c)| c.chars().count()).map(|(i, _)| i))
        .w_full()
        .flex_1()
        .min_h(px(0.0));
        let playing = v.playing.is_some();
        // asked once: the Favorite button needs both whether a row is selected and whether it is a favorite
        let selected = self.table.read(cx).selected_row();
        let fav_state = selected.as_ref().is_some_and(|r| self.app.controller.is_favorite(&r.url));
        let menubar = self.menubar(&t, cx);
        let scope_label = match self.search_scope {
            Scope::Loaded => "Loaded list",
            Scope::ThisSource => "This source",
            Scope::AllSources => "All sources",
        };
        let toolbar = div()
            .h(px(TOOLBAR_H))
            .w_full()
            .px(px(5.0))
            .gap(px(6.0))
            .flex()
            .items_center()
            .bg(t.panel2)
            .child(Button::new("reload").label("Reload").on_click(cx.listener(|this, _e, _w, cx| {
                this.app.controller.reload();
                cx.notify();
            })))
            .child(Button::new("addstation").label("Add station\u{2026}").disabled(self.app.controller.batch_pending).on_click(cx.listener(|this, _e, w, cx| this.add_station_dialog(w, cx))))
            .child({
                // The button stays a normal button. Only the star changes: an outline until the station is a favourite, then a filled gold star.
                let disabled = selected.is_none();
                let text_rgb = self.themes.iter().find(|th| th.id == self.theme_id).map(|th| th.text).unwrap_or([0, 0, 0]);
                let (ink, alpha) = if fav_state { (st_ui::menuicons::favourite_gold(t.dark), 255) } else { (text_rgb, if disabled { 80 } else { 190 }) };
                let ratio = window.scale_factor();
                let key = FavoriteStar { filled: fav_state, ink, alpha, pixels: ((16.0 * ratio).round() as u32).max(1) };
                if self.favorite_star.as_ref().is_none_or(|(old, _)| *old != key) {
                    let star = st_ui::wallpaper::to_render_image(st_ui::menuicons::favourite_star(fav_state, ink, alpha, ratio));
                    if let Some((_, old)) = self.favorite_star.replace((key, star)) {
                        cx.drop_image(old, Some(window));
                    }
                }
                let star = self.favorite_star.as_ref().unwrap().1.clone();
                Button::new("fav")
                    .accessibility_label("Favorite")
                    .disabled(disabled)
                    .toggled(fav_state)
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        if let Some(r) = this.table.read(cx).selected_row() {
                            this.toggle_favorite_row(&r, cx);
                            cx.notify();
                        }
                    }))
                    .child(div().flex().items_center().gap(px(6.0)).child(img(ImageSource::Render(star)).w(px(16.0)).h(px(16.0)).flex_none().object_fit(ObjectFit::Contain)).child("Favorite"))
            })
            .child(div().text_color(t.text).child(" Search: "))
            .child(div().flex_1().key_context("TextField").child(Input::new(&self.search).cleanable(true)))
            .child({
                let (me, cur) = (cx.entity(), self.search_scope);
                Button::new("scope").label(format!("{scope_label} \u{25be}")).tooltip("Where to search \u{2014} Loaded list: filter what is shown. This source: this feed's own search. All sources: every feed that can search (Ctrl+Shift+F)").dropdown_menu(move |menu: PopupMenu, _w, _cx| {
                    let mut menu = menu;
                    for (label, sc) in [("Loaded list", Scope::Loaded), ("This source", Scope::ThisSource), ("All sources", Scope::AllSources)] {
                        let me = me.clone();
                        menu = menu.item(PopupMenuItem::new(label).checked(cur == sc).on_click(move |_e, window, cx| me.update(cx, |t, cx| t.set_scope(sc, window, cx))));
                    }
                    menu
                })
            })
            .when(self.search_scope != Scope::Loaded, |d| d.child(Button::new("dosearch").label("Search").primary().on_click(cx.listener(|this, _e, _w, cx| this.run_search(cx)))));
        let playerbar = div()
            .h(px(PLAYER_H))
            .w_full()
            .px(px(14.0))
            .gap_3()
            .flex()
            .items_center()
            .bg(t.panel2)
            .text_color(t.text)
            .child(Button::new("play").label(if playing { "\u{25a0}" } else { "\u{25b6}" }).tooltip("Play / Stop").w(px(40.0)).when(playing, |b| b.primary()).on_click(cx.listener(|this, _e, _w, cx| this.toggle_play(cx))))
            .child({
                let me = cx.entity();
                let np = div()
                    .id("now-playing")
                    .flex_1()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(v.player_text.clone())
                    .when(!self.np_menu, |d| d.tooltip(|window, cx| Tooltip::new("Right-click for track options (favorite, copy, search the web, info, website)").build(window, cx)))
                    .on_mouse_down(MouseButton::Right, cx.listener(|this, _ev: &MouseDownEvent, _w, cx| {
                        this.np_menu = true;
                        cx.notify();
                    }))
                    .on_hover(cx.listener(|this, hovered: &bool, _w, cx| {
                        if !*hovered && this.np_menu {
                            this.np_menu = false;
                            cx.notify();
                        }
                    }));
                np.context_menu(move |menu, _window, cx| {
                    let Some(p) = me.read(cx).app.controller.view.playing.clone() else { return menu };
                    let row = p.row;
                    let text = row.playing.clone();
                    let is_fav = me.read(cx).app.controller.is_favorite(&row.url);
                    let (m_fav, r_fav) = (me.clone(), row.clone());
                    let mut menu = menu
                        .item(PopupMenuItem::new(if is_fav { "Remove favorite" } else { "\u{2605} Favorite" }).on_click(move |_e, _w, cx| {
                            m_fav.update(cx, |t, cx| {
                                t.toggle_favorite_row(&r_fav, cx);
                                cx.notify();
                            })
                        }))
                        .separator();
                    if !text.is_empty() {
                        let (t, m_copy) = (text.clone(), me.clone());
                        menu = menu.item(PopupMenuItem::new("Copy playing track").on_click(move |_e, _w, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(t.clone()));
                            m_copy.update(cx, |v, cx| {
                                v.app.controller.set_status("Song copied", false, Some(3));
                                cx.notify();
                            });
                        }));
                    }
                    let (u, m_url) = (st_core::security::copy_url(&st_ui::address::shown(&row.url)), me.clone());
                    menu = menu.item(PopupMenuItem::new("Copy URL").on_click(move |_e, _w, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(u.clone()));
                        m_url.update(cx, |v, cx| {
                            v.app.controller.set_status("URL copied", false, Some(3));
                            cx.notify();
                        });
                    }));
                    if !text.is_empty() {
                        menu = menu.item(songs_ui::search_item(&text));
                    }
                    if !row.title.trim().is_empty() {
                        menu = menu.item(songs_ui::station_search_item(&row.title));
                    }
                    let (r_info, m_info, hp) = (row.clone(), me.clone(), row.homepage.clone());
                    menu = menu.separator().item(PopupMenuItem::new("Info\u{2026}").on_click(move |_e, window, cx| {
                        let r = r_info.clone();
                        m_info.update(cx, |t, cx| t.station_info_dialog(r, window, cx));
                    }));
                    let (r_icon, m_icon) = (row.clone(), me.clone());
                    menu = menu.item(PopupMenuItem::new("Recache icon").on_click(move |_e, _w, cx| {
                        let row = r_icon.clone();
                        m_icon.update(cx, |t, cx| {
                            if t.icons.recache(&row) {
                                t.app.controller.set_status(&format!("Re-caching icon for {}\u{2026}", row.title), false, None);
                            } else {
                                t.app.controller.set_status(crate::pool::QUEUE_FULL, true, Some(5));
                            }
                            cx.notify();
                        });
                    }));
                    if st_core::security::valid_url(&hp, false, true, false) {
                        menu = menu.item(PopupMenuItem::new("Open Website").on_click(move |_e, _w, cx| cx.open_url(&hp)));
                    }
                    menu
                })
            })
            .when((v.visualization == "vu" || v.visualization == "spectrogram") && playing, |d| d.child(self.viz.clone()))
            .child(div().w(px(1.0)).h_full().my(px(3.0)).mx(px(6.0)).flex_none().bg(color([120, 120, 120])))
            .child({
                let muted = v.muted;
                div()
                    .id("vol-mute")
                    .flex_none()
                    .cursor_pointer()
                    .when(muted, |d| d.font_weight(FontWeight::BOLD).text_color(color([239, 119, 113])))
                    .tooltip(move |window, cx| Tooltip::new(if muted { "Click to un-mute  (Ctrl+M)" } else { "Click to mute  (Ctrl+M)" }).build(window, cx))
                    .child(if muted { "Muted" } else { "Vol" })
                    .on_click(cx.listener(|this, _e, _w, cx| this.set_mute_from_ui(cx)))
            })
            .child(div().w(px(120.0)).flex_none().child(Slider::new(&self.volume)))
            .child(Button::new("norm").label("Norm").tooltip("Normalize loudness \u{2014} even out the volume between stations").when(v.normalize, |b| b.primary()).on_click(cx.listener(|this, _e, _w, cx| {
                let on = !this.app.controller.view.normalize;
                this.app.controller.set_normalize(on);
                cx.notify();
            })));
        let station_pane = div()
            .flex_1()
            .min_w(px(0.0))
            .overflow_hidden()
            .h_full()
            .flex()
            .flex_col()
            .child({
                let tip = v.notice_tip.clone();
                // one line, always the same height: a long message is cut and shown in full as the tooltip, so nothing
                // below it moves when a load fails or finishes
                let notice = div().id("notice").flex_1().min_w(px(0.0)).overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(t.dim).child(v.notice.clone());
                let tip = if tip.is_empty() { v.notice.clone() } else { tip };
                let notice = if tip.is_empty() { notice } else { notice.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)) };
                div()
                    .h(px(PANE_HEADER_H))
                    .flex_none()
                    .overflow_hidden()
                    .w_full()
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .bg(t.panel2)
                    .text_color(t.text)
                    .child(notice)
                    .when(v.in_search, |d| d.child(Button::new("back").label("Back to category").small().on_click(cx.listener(|this, _e, _w, cx| {
                        this.empty_search_box(_w, cx);
                        this.app.controller.back_to_category();
                        cx.notify();
                    }))))
                    .when(v.can_retry, |d| d.child(Button::new("retry").label("Retry").small().on_click(cx.listener(|this, _e, _w, cx| {
                        this.app.controller.retry();
                        cx.notify();
                    }))))
                    .when(v.can_cancel || v.reload_all, |d| d.child(Button::new("cancel").label(if v.can_cancel { "Cancel loading" } else { "Cancel reload all" }).small().on_click(cx.listener(|this, _e, _w, cx| {
                        this.app.controller.cancel_loading();
                        cx.notify();
                    }))))
            })
            // drawn from a saved paint until the table itself is notified (see `tick` and `toggle_favorite_row`)
            .child(div().flex_1().child(self.table.clone().cached(StyleRefinement::default().size_full())));
        let panes = div()
            .flex_1()
            .w_full()
            .flex()
            .flex_row()
            .child(
                div()
                    .w(px(self.services_w))
                    .flex_none()
                    .h_full()
                    .relative()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .bg(t.panel)
                    .border_1()
                    .border_color(t.panel2)
                    .child(Self::pane_header(&t, "Services", self.svc_focus.is_focused(window)))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .child(div()
                                    .id("svcs")
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .right_0()
                                    .bottom_0()
                                    .track_focus(&self.svc_focus)
                                    .key_context("PaneList")
                                    .on_key_down(cx.listener(|this, ev: &KeyDownEvent, w, cx| this.list_key(0, ev, w, cx)))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _e: &MouseDownEvent, w, cx| w.focus(&this.svc_focus, cx)))
                                    .flex()
                                    .flex_col()
                                    .items_start()
                                    .overflow_scroll()
                                    .restrict_scroll_to_axis()
                                    .track_scroll(&self.svc_scroll)
                                    .children(services))
                            .child(div().absolute().top_0().bottom_0().right_0().w(Scrollbar::width()).child(Scrollbar::vertical(&self.svc_scroll).mode(ScrollbarMode::Scrolling)))
                            .child(div().absolute().left_0().right_0().bottom_0().h(Scrollbar::width()).child(Scrollbar::horizontal(&self.svc_scroll).mode(ScrollbarMode::Always))),
                    )
                    .children(self.art_box(&t)),
            )
            .child(div().id("h1").w(px(HANDLE)).h_full().cursor_col_resize().hover(|d| d.bg(t.scroll_hi)).on_mouse_down(MouseButton::Left, cx.listener(|this, _e, _w, _cx| this.dragging = Some(0))).child(grip_marks()))
            .child(
                div()
                    .w(px(self.categories_w))
                    .flex_none()
                    .h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .bg(t.panel)
                    .border_1()
                    .border_color(t.panel2)
                    .child(Self::pane_header(&t, "Categories", self.cat_focus.is_focused(window)))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .child(div()
                                    .id("cats")
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .right_0()
                                    .bottom_0()
                                    .track_focus(&self.cat_focus)
                                    .key_context("PaneList")
                                    .on_key_down(cx.listener(|this, ev: &KeyDownEvent, w, cx| this.list_key(1, ev, w, cx)))
                                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _e: &MouseDownEvent, w, cx| w.focus(&this.cat_focus, cx)))
                                    .flex()
                                    .flex_col()
                                    .pr(Scrollbar::width())
                                    .child(categories))
                            .child(div().absolute().top_0().bottom_0().right_0().w(Scrollbar::width()).child(Scrollbar::vertical(&self.cats_scroll).mode(ScrollbarMode::Always)))
                            .child(div().absolute().left_0().right(Scrollbar::width()).bottom_0().h(Scrollbar::width()).child(Scrollbar::horizontal(&self.cats_scroll).mode(ScrollbarMode::Always))),
                    ),
            )
            .child(div().id("h2").w(px(HANDLE)).h_full().cursor_col_resize().hover(|d| d.bg(t.scroll_hi)).on_mouse_down(MouseButton::Left, cx.listener(|this, _e, _w, _cx| this.dragging = Some(1))).child(grip_marks()))
            .child(station_pane);
        let status = div()
            .h(px(STATUS_H))
            .w_full()
            .px_2()
            .flex()
            .items_center()
            .gap_4()
            .bg(t.panel)
            .text_color(if v.status.error { color([205, 50, 45]) } else { t.text })
            .child(div().flex_1().overflow_hidden().whitespace_nowrap().child(v.status.text.clone()))
            .child({
                let label = div().id("stream-label").text_color(t.dim).whitespace_nowrap().child(if playing { v.stream_info.clone() } else if v.no_engine.is_some() { "\u{26a0} no audio engine".to_string() } else { String::new() });
                // the reason the engine is missing is the label's tooltip
                match v.no_engine.clone().filter(|_| !playing) {
                    Some(why) => label.tooltip(move |window, cx| Tooltip::new(if why.is_empty() { "libmpv not found".to_string() } else { why.clone() }).build(window, cx)).into_any_element(),
                    None => label.into_any_element(),
                }
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.text)
            .text_size(px(self.font_px))
            .key_context("Root")
            .track_focus(&self.focus)
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                // the button can have been released outside the window, where no release is reported here
                if ev.pressed_button != Some(MouseButton::Left) {
                    this.end_drags(window, cx);
                    return;
                }
                if this.viz.read(cx).dragging() {
                    let x: f32 = ev.position.x.into();
                    this.viz.update(cx, |v, cx| {
                        v.drag_to(x);
                        cx.notify();
                    });
                }
                if let Some(which) = this.dragging {
                    let x: f32 = ev.position.x.into();
                    let total: f32 = window.bounds().size.width.into();
                    if which == 0 {
                        this.services_w = pane_width(x - MARGIN, this.categories_w, total);
                    } else {
                        this.categories_w = pane_width(x - MARGIN - this.services_w - HANDLE, this.services_w, total);
                    }
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _e, window, cx| this.end_drags(window, cx)))
            .on_action(cx.listener(|this, _: &OpenLocation, w, cx| this.open_location_dialog(w, cx)))
            .on_action(cx.listener(|this, _: &AddStation, w, cx| this.add_station_dialog(w, cx)))
            .on_action(cx.listener(|this, _: &Quit, w, cx| this.quit_app(w, cx)))
            .on_action(cx.listener(|this, _: &ReloadCurrent, _w, cx| {
                this.app.controller.reload();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ReloadAll, _w, cx| {
                this.app.controller.reload_all();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &OpenOptions, w, cx| this.options_dialog(w, cx)))
            .on_action(cx.listener(|this, _: &FocusSearch, w, cx| {
                this.search.update(cx, |s, cx| {
                    s.focus(w, cx);
                    s.select_all(w, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &SearchAllSources, w, cx| {
                // straight to a search of every feed that can search: scope set, box focused, text kept
                this.set_scope(Scope::AllSources, w, cx);
                this.search.update(cx, |s, cx| {
                    s.focus(w, cx);
                    s.select_all(w, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &ToggleFavorite, _w, cx| {
                if let Some(r) = this.table.read(cx).selected_row() {
                    this.toggle_favorite_row(&r, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &StopPlayback, _w, cx| {
                this.app.controller.stop();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &TogglePlay, _w, cx| this.toggle_play(cx)))
            .on_action(cx.listener(|this, _: &SpacePlay, w, cx| {
                let table_focused = this.table.read(cx).focus_handle().is_focused(w);
                this.space_pressed(table_focused, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleMute, _w, cx| this.set_mute_from_ui(cx)))
            .on_action(cx.listener(|this, _: &ClearSearch, w, cx| {
                // Esc while a word is being spelled on the table only forgets the word
                let on_table = this.table.read(cx).focus_handle().is_focused(w);
                if !(on_table && this.table.update(cx, |t, cx| t.end_find(cx))) {
                    this.clear_search(w, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NavBack, _w, cx| {
                this.app.controller.nav_back();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &NavForward, _w, cx| {
                this.app.controller.nav_forward();
                cx.notify();
            }))
            // mouse Back and Forward: only while this window is in front and no menu is open, and a list never sees them
            .capture_any_mouse_down(cx.listener(|this, ev: &MouseDownEvent, window, cx| this.side_button(&ev.button, true, window, cx)))
            .capture_any_mouse_up(cx.listener(|this, ev: &MouseUpEvent, window, cx| this.side_button(&ev.button, false, window, cx)))
            .on_action(cx.listener(|this, _: &gpui_kit::base::actions::SelectLeft, w, cx| {
                // a top-level menu passes Left and Right up when it has no submenu to move into
                match this.open_menu {
                    Some(i) => this.open_menu_later((i + 5) % 6, w, cx),
                    None => cx.propagate(),
                }
            }))
            .on_action(cx.listener(|this, _: &gpui_kit::base::actions::SelectRight, w, cx| match this.open_menu {
                Some(i) => this.open_menu_later((i + 1) % 6, w, cx),
                None => cx.propagate(),
            }))
            .on_action(cx.listener(|this, _: &MenuFile, w, cx| this.open_menu_later(0, w, cx)))
            .on_action(cx.listener(|this, _: &MenuView, w, cx| this.open_menu_later(1, w, cx)))
            .on_action(cx.listener(|this, _: &MenuServices, w, cx| this.open_menu_later(2, w, cx)))
            .on_action(cx.listener(|this, _: &MenuPlayback, w, cx| this.open_menu_later(3, w, cx)))
            .on_action(cx.listener(|this, _: &MenuTools, w, cx| this.open_menu_later(4, w, cx)))
            .on_action(cx.listener(|this, _: &MenuHelp, w, cx| this.open_menu_later(5, w, cx)))
            .on_action(cx.listener(|this, _: &VolumeUp, w, cx| this.nudge_volume(5, w, cx)))
            .on_action(cx.listener(|this, _: &VolumeDown, w, cx| this.nudge_volume(-5, w, cx)))
            .on_action(cx.listener(|this, _: &NextPane, w, cx| this.cycle_pane(false, w, cx)))
            .on_action(cx.listener(|this, _: &PrevPane, w, cx| this.cycle_pane(true, w, cx)))
            .child(menubar)
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .relative()
                    .overflow_hidden()
                    .children(self.wallpaper_layer())
                    .child(div().size_full().px(px(MARGIN)).pt(px(MARGIN)).flex().flex_col().gap(px(MARGIN)).child(toolbar).child(playerbar).child(panes)),
            )
            .child(status)
    }
}

/// What a bad theme file, and a saved theme that is no longer there, should tell the user at start.
/// At most three file errors, then a missing saved theme. One line, cut at 600 characters.
pub(crate) fn theme_startup_notes(errs: &[(String, String)], themes: &[Theme], saved: &str) -> Vec<String> {
    let mut parts: Vec<String> = errs.iter().take(3).map(|(name, reason)| format!("Theme file {name} was not loaded: {reason}")).collect();
    if !themes.iter().any(|t| t.id == saved) {
        parts.push(format!("The saved theme \"{saved}\" was not found, so Dark is used"));
    }
    if parts.is_empty() {
        return Vec::new();
    }
    let mut text = parts.join("  \u{b7}  ");
    if text.chars().count() > 600 {
        text = text.chars().take(600).collect();
    }
    vec![text]
}

/// Start the window and run until it closes.
pub fn run(data: DataDir) -> ExitCode {
    let root = data.root.clone();
    let mut app = bootstrap::open(&root, Some(data), None);
    let mut themes = st_theme::builtin_themes();
    let (user, errs) = st_theme::load_user_themes(&root.join("themes"));
    themes.extend(user);
    let theme_id = app.controller.deps().settings.get_str("theme", "dark");
    app.load_errors.extend(theme_startup_notes(&errs, &themes, &theme_id));
    let holder: Arc<Mutex<Option<(App, Vec<Theme>, String)>>> = Arc::new(Mutex::new(Some((app, themes, theme_id))));
    // the kit's bundled icons (check marks, arrows) are served from the embedded asset source
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        cx.bind_keys([
            KeyBinding::new("ctrl-l", OpenLocation, None),
            KeyBinding::new("ctrl-n", AddStation, None),
            KeyBinding::new("ctrl-q", Quit, None),
            KeyBinding::new("f5", ReloadCurrent, None),
            KeyBinding::new("shift-f5", ReloadAll, None),
            KeyBinding::new("ctrl-r", ReloadCurrent, None),
            KeyBinding::new("ctrl-,", OpenOptions, None),
            KeyBinding::new("ctrl-f", FocusSearch, None),
            KeyBinding::new("ctrl-shift-f", SearchAllSources, None),
            KeyBinding::new("ctrl-d", ToggleFavorite, None),
            KeyBinding::new("ctrl-.", StopPlayback, None),
            KeyBinding::new("ctrl-space", TogglePlay, None),
            KeyBinding::new("ctrl-p", TogglePlay, None),
            // plain Space is the table's and the lists' own key, and a text box keeps its spaces
            KeyBinding::new("space", SpacePlay, Some("Root && !TextField && !StationTable && !PaneList")),
            KeyBinding::new("ctrl-m", ToggleMute, None),
            // the mute key as this toolkit names it (the lower-cased keysym)
            KeyBinding::new("xf86audiomute", ToggleMute, None),
            KeyBinding::new("xf86audioraisevolume", VolumeUp, None),
            KeyBinding::new("xf86audiolowervolume", VolumeDown, None),
            KeyBinding::new("alt-f", MenuFile, None),
            KeyBinding::new("f10", MenuFile, None),
            KeyBinding::new("alt-v", MenuView, None),
            KeyBinding::new("alt-s", MenuServices, None),
            KeyBinding::new("alt-p", MenuPlayback, None),
            KeyBinding::new("alt-t", MenuTools, None),
            KeyBinding::new("alt-h", MenuHelp, None),
            KeyBinding::new("ctrl-up", VolumeUp, None),
            KeyBinding::new("ctrl-down", VolumeDown, None),
            KeyBinding::new("escape", ClearSearch, Some("Root")),
            KeyBinding::new("alt-left", NavBack, None),
            KeyBinding::new("alt-right", NavForward, None),
            // Tab moves between the three panes (the kit's own Tab is for the dialogs' fields); F6 does it from anywhere
            KeyBinding::new("tab", NextPane, Some("PaneList")),
            KeyBinding::new("shift-tab", PrevPane, Some("PaneList")),
            KeyBinding::new("tab", NextPane, Some("StationTable")),
            KeyBinding::new("shift-tab", PrevPane, Some("StationTable")),
            KeyBinding::new("f6", NextPane, None),
            KeyBinding::new("shift-f6", PrevPane, None),
        ]);
        let Some((app, themes, theme_id)) = holder.lock().unwrap().take() else { return };
        let t = st_theme::find(&themes, &theme_id);
        apply_theme(&t, false, None, 14.0, cx);
        let bounds = shutdown::saved_bounds(&app.controller.deps().settings, cx).unwrap_or_else(|| WindowBounds::Windowed(Bounds::centered(None, size(px(1060.0), px(660.0)), cx)));
        // the application id is what a Linux desktop matches to the program's menu entry and icon
        let opts = WindowOptions { window_bounds: Some(bounds), app_id: Some(st_core::identity::APP_ID.to_string()), ..WindowOptions::default() };
        let (handle, root) = gpui_kit::open_window(opts, cx, |window, cx| {
            let view = cx.new(|cx| RootView::new(app, themes, theme_id, window, cx));
            let v = view.clone();
            window.on_window_should_close(cx, move |window, cx| v.update(cx, |this, cx| this.try_close(window, cx)));
            view
        })
        .expect("failed to open window");
        if traymenu::demo() {
            // development: both tray cards, playing and stopped-and-muted, held open for a capture
            let _ = handle.update(cx, |_, window, cx| root.update(cx, |this, cx| this.open_tray_samples(window, cx)));
        }
        cx.on_window_closed(|cx, _id| {
            // the app ends with its main window: dialog windows alone do not keep it running
            if cx.windows().iter().all(|w| dialogwin::is_dialog(cx, w.window_id())) {
                cx.quit();
            }
        })
        .detach();
    });
    ExitCode::SUCCESS
}

/// `--tray-menu-demo` (development): the tray menu opens once at start.
pub fn set_tray_menu_demo(on: bool) {
    traymenu::set_demo(on);
}

/// `--selftest`: headless checks; `--gui-smoke` adds one that opens the window on a fake player and closes it again.
pub fn selftest(args: &[String], data: DataDir) -> ExitCode {
    crate::selftest::run(args, &data.root, Some(&gui_smoke))
}

/// The window check: build the application on a scratch data folder with a silent player, open the real window,
/// let it draw and tick for a moment and verify the sidebar filled in, then quit.
fn gui_smoke(scratch: &std::path::Path) -> Result<(), String> {
    let result: Arc<Mutex<Result<(), String>>> = Arc::new(Mutex::new(Err("the window never opened".into())));
    let app = bootstrap::open(&scratch.join("ui"), None, Some(Arc::new(st_player::FakePlayer::new())));
    let holder: Arc<Mutex<Option<App>>> = Arc::new(Mutex::new(Some(app)));
    let out = result.clone();
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        let Some(app) = holder.lock().unwrap().take() else { return };
        let themes = st_theme::builtin_themes();
        apply_theme(&st_theme::find(&themes, "dark"), false, None, 14.0, cx);
        let opened = gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| cx.new(|cx| RootView::new(app, themes, "dark".into(), window, cx)));
        let Ok((_handle, view)) = opened else {
            *out.lock().unwrap() = Err("the window could not be created".into());
            cx.quit();
            return;
        };
        let out2 = out.clone();
        cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_millis(1500)).await;
            let n = cx.update(|cx| view.read(cx).app.controller.view.services.len());
            *out2.lock().unwrap() = if n >= 2 { Ok(()) } else { Err(format!("the sidebar has {n} entries")) };
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
    let r = result.lock().unwrap().clone();
    r
}

#[allow(dead_code)]
fn _row_unused(_: &Row) {}

/// The width a dragged side pane takes: not so wide that the other pane's handle or the station list leaves the window.
fn pane_width(wanted: f32, other: f32, window: f32) -> f32 {
    wanted.min(window - 2.0 * MARGIN - 2.0 * HANDLE - other - STATION_MIN).clamp(0.0, 2000.0)
}

/// The dotted grip in the middle of a splitter handle: six 2 px dots, one every 3 px.
fn grip_marks() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |bounds, _, window, _| {
            let x = bounds.origin.x + px(1.0);
            let top = bounds.origin.y + (bounds.size.height - px(17.0)) / 2.0;
            for dot in 0..6 {
                window.paint_quad(fill(Bounds { origin: point(x, top + px(dot as f32 * 3.0)), size: size(px(2.0), px(2.0)) }, color([108, 109, 111])));
            }
        },
    )
    .size_full()
}

/// The service and category on screen.
type Shown = (Option<String>, Option<String>);

/// Whether going from `was` to `now` leaves a list. A service's first category arriving does not: what was typed while
/// the categories loaded stays.
fn left_the_list(was: &Shown, now: &Shown) -> bool {
    was.0 != now.0 || (was.1.is_some() && was.1 != now.1)
}

/// Which narrowing the status line still has to report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MatchReport {
    Search,
    Fields,
}

/// Field filters can be on before their feed's stations have arrived: nothing is said about an empty list.
fn has_counts(report: MatchReport, total: usize) -> bool {
    report != MatchReport::Fields || total > 0
}

fn match_message(report: MatchReport, shown: usize, total: usize) -> String {
    let (n, of) = (st_core::compat::thousands(shown as u64), st_core::compat::thousands(total as u64));
    match report {
        MatchReport::Search if shown == 0 => "No matches in this list \u{2014} clear the filter or search this source".to_string(),
        MatchReport::Search => format!("{n} of {of} stations"),
        MatchReport::Fields if shown == 0 => "No stations match the field filters \u{2014} right-click the feed, Fields\u{2026}, to change them".to_string(),
        MatchReport::Fields => format!("{n} of {of} stations match the field filters"),
    }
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

#[cfg(test)]
include!("mod.tests.rs");
