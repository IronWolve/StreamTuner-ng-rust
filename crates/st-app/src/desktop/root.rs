//! The main window's state and how it is put together.

use super::tick::Shown;
use super::toolbar::FavoriteStar;
use super::*;
use crate::bootstrap::App;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::component::slider::{SliderEvent, SliderState};
use st_core::identity;
use st_core::Row;
use st_ui::table::{FieldFilter, StationTable, TableEvent};
use st_theme::Theme;
use std::sync::Arc;
use std::time::Duration;

pub struct RootView {
    pub(crate) app: App,
    pub(crate) table: Entity<StationTable>,
    pub(crate) search: Entity<InputState>,
    pub(crate) volume: Entity<SliderState>,
    pub(super) favorite_star: Option<(FavoriteStar, Arc<RenderImage>)>,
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
    pub(super) np_menu: bool,
    pub(super) data_rev_seen: u64,
    /// The service and category the search box belongs to; leaving them empties it.
    pub(super) list_seen: Shown,
    /// The revision of the category list last drawn: a new set opens at the top, with the current one in view.
    pub(super) cats_rev_seen: u64,
    pub(super) widest_category: Option<usize>,
    pub(super) extra_cid: Option<String>,
    /// Whether the columns now applied are those of a list that mixes services.
    pub(super) mixed_seen: bool,
    /// The category whose icons are still wanted. Leaving it drops the ones still queued.
    pub(super) icon_category: Option<String>,
    pub(super) dragging: Option<u8>,
    pub(crate) closing: Option<std::time::Instant>,
    pub(crate) retry_pending: bool,
    pub(crate) shut: bool,
    pub(crate) closing_engine: Option<std::sync::mpsc::Receiver<()>>,
    /// The last station that started playing. Play with nothing selected resumes it.
    pub(super) last_row: Option<Row>,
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
    pub(super) was_maximized: bool,
    /// The rows revision of the last frame drawn (none before the first), and whether Options has drawn one: what the
    /// window check waits for.
    pub(crate) drawn: Option<u64>,
    pub(crate) options_drawn: std::cell::Cell<bool>,
    /// The open tray menu, if any.
    pub(crate) tray_menu: Option<std::rc::Rc<traymenu::Session>>,
    pub(super) icon_repaint_at: Option<std::time::Instant>,
    pub(super) sort_seen: u64,
    pub(super) art_url: String,
    /// The favourites list the table last drew its stars from (the store makes a new list for every change).
    pub(super) favs_seen: Arc<Vec<Row>>,
    pub(super) tray_favs_cache: Vec<integration::FavoriteEntry>,
    pub(super) theme_text_rgb: [u8; 3],
    pub(super) show_album_art: bool,
    pub(super) wallpaper_dim: i64,
    pub(super) cached_fonts: Option<Vec<String>>,
    pub(super) icons_clearing: bool,
    /// The open Theme submenu, the ids in its order, and the row the arrow keys are on.
    pub(super) theme_menu: Option<WeakEntity<PopupMenu>>,
    pub(super) theme_ids: Vec<String>,
    pub(super) theme_cursor: usize,
    /// Owns the key hook. Dropping it would unregister the hook, so the field is kept and not read.
    #[allow(dead_code)]
    pub(super) theme_keys: Subscription,
}

impl RootView {
    pub fn new(app: App, themes: Vec<Theme>, theme_id: String, window: &mut Window, cx: &mut Context<Self>) -> RootView {
        window.set_window_title(identity::APP_NAME);
        let mut app = app;
        app.controller.start();
        // data files the stores kept but could not load: tell the user once, after the first screen is set
        let notes = std::mem::take(&mut app.load_errors);
        app.controller.show_startup_notes(notes);
        let (sw, cw) = Self::pane_sizes(&app);
        let icons = Self::icon_manager(&app);
        let table = Self::station_table(&app, &icons, cx);
        let search = Self::search_input(window, cx);
        let volume = Self::volume_slider(&app, cx);
        // the poll loop: drains finished background work every 40 ms and runs the 1 s status tick.
        // bound directly to the main window handle so closing a dialog or a transient re-entrancy error never ends it.
        let main_id = window.window_handle().window_id();
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let closed_flag = closed.clone();
        cx.on_window_closed(move |_, id| {
            if id == main_id {
                closed_flag.store(true, std::sync::atomic::Ordering::Release);
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(40)).await;
            if closed.load(std::sync::atomic::Ordering::Acquire) || this.upgrade().is_none() {
                break;
            }
            let _ = cx.update(|window, cx| {
                let _ = this.update(cx, |this, cx| this.tick(window, cx));
            });
        })
        .detach();
        let me = cx.entity();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let integration = {
            let s = app.controller.deps().settings.clone();
            match app.isolated {
                true => integration::Integration::none(),
                false => integration::Integration::new(s.get_bool("tray_enabled", true), &s.get_str("tray_icon", "note")),
            }
        };
        let font_px = app.controller.deps().settings.get_int("app_font_size", 14).clamp(8, 28) as f32;
        let favs_seen = app.controller.deps().bookmarks.favorites();
        let tray_favs_cache = Self::favorites_for_tray(&favs_seen);
        let theme_hook = me.clone();
        let theme_keys = cx.intercept_keystrokes(move |ev, window, cx| menus::on_theme_key(&theme_hook, ev, window, cx));
        let mut view = RootView {
            app,
            table,
            search,
            volume,
            favorite_star: None,
            themes,
            theme_id,
            last_rev: u64::MAX,
            ticks: 0,
            services_w: sw.clamp(0.0, 2000.0),
            categories_w: cw.clamp(0.0, 2000.0),
            search_scope: Scope::Loaded,
            filter_seq: 0,
            match_report: None,
            field_filters: Default::default(),
            font_px,
            viz: cx.new(|_| viz_ui::VizView::new()),
            svc_scroll: ScrollHandle::new(),
            cats_scroll: UniformListScrollHandle::new(),
            svc_focus: cx.focus_handle(),
            cat_focus: cx.focus_handle(),
            svc_typed: Default::default(),
            cat_typed: Default::default(),
            np_menu: false,
            win_bounds: Bounds::default(),
            data_rev_seen: 0,
            list_seen: (None, None),
            cats_rev_seen: 0,
            widest_category: None,
            extra_cid: None,
            mixed_seen: false,
            icon_category: None,
            dragging: None,
            closing: None,
            retry_pending: false,
            shut: false,
            closing_engine: None,
            last_row: None,
            wp: wallpaper::WallpaperState::new(),
            icons,
            integration,
            menu_defs: menus::menu_defs(&me),
            menu_slots: (0..6).map(|_| Default::default()).collect(),
            open_menu: None,
            menu_focus: (0..6).map(|_| Default::default()).collect(),
            focus,
            window_hidden: false,
            was_maximized: false,
            drawn: None,
            options_drawn: Default::default(),
            tray_menu: None,
            icon_repaint_at: None,
            sort_seen: 0,
            art_url: String::new(),
            favs_seen,
            tray_favs_cache,
            theme_text_rgb: [230, 230, 230],
            show_album_art: true,
            wallpaper_dim: 45,
            cached_fonts: None,
            icons_clearing: false,
            theme_menu: None,
            theme_ids: Vec::new(),
            theme_cursor: 0,
            theme_keys,
        };
        view.data_rev_seen = view.app.controller.data_rev;
        view.apply_columns_from_settings(cx);
        view.sync_wallpaper(cx);
        view.reapply_appearance(cx);
        view
    }

    /// The station table with its menus, and the lookups it draws with.
    fn station_table(app: &App, icons: &Arc<icons_ui::IconManager>, cx: &mut Context<Self>) -> Entity<StationTable> {
        let fav_book = app.controller.deps().bookmarks.clone();
        let is_fav: st_ui::table::FavFn = Arc::new(move |u: &str| fav_book.is_favorite(u));
        let table = cx.new(|cx| StationTable::new(is_fav, cx));
        cx.subscribe(&table, |this, _t, ev: &TableEvent, cx| this.on_table(ev, cx)).detach();
        let me = cx.entity();
        table.update(cx, |t, _| {
            t.set_context_menu(std::rc::Rc::new(move |menu, row, window, cx| station_menu::station_menu(menu, station_menu::From::Table, &me, row, window, cx)));
        });
        let m = cx.entity();
        table.update(cx, |t, _| {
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
        table
    }

    fn search_input(window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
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
        search
    }

    fn volume_slider(app: &App, cx: &mut Context<Self>) -> Entity<SliderState> {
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
        volume
    }

    /// The saved widths of the two side panes.
    fn pane_sizes(app: &App) -> (f32, f32) {
        let saved = app.controller.deps().settings.get("pane_sizes", &serde_json::json!([]));
        match saved.as_array().map(|a| a.iter().map(|v| v.as_i64()).collect::<Vec<_>>()) {
            Some(v) if v.len() == 3 && v.iter().all(|x| x.is_some_and(|n| n >= 0)) => (v[0].unwrap() as f32, v[1].unwrap() as f32),
            _ => (160.0, 170.0),
        }
    }

    fn icon_manager(app: &App) -> Arc<icons_ui::IconManager> {
        let root = app.themes_dir.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let threads = app.controller.deps().settings.get_int("io_threads", 4).clamp(1, 32) as usize;
        Arc::new(icons_ui::IconManager::new(crate::icons::IconStore::new(&root, app.http.clone()), app.controller.deps().settings.clone(), threads))
    }
}
