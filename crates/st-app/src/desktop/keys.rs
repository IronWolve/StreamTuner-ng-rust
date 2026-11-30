//! The shortcuts: which keys ask for which action, and what the main window does with each.

use super::*;

/// Give the keys their actions, once, at start.
pub(super) fn bind(cx: &mut gpui_kit::App) {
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
        // plain Space is the table's and the lists' own key, a text box keeps its spaces, and an open menu handles its own keys
        KeyBinding::new("space", SpacePlay, Some("Root && !TextField && !StationTable && !PaneList && !PopupMenu")),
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
}

/// What the actions on stations, the search box and playback do.
pub(super) fn commands(root: Div, cx: &mut Context<RootView>) -> Div {
    root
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
            if this.open_menu.is_some() {
                return;
            }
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
}

/// Moving about: Back and Forward, the menus, the volume keys and the panes.
pub(super) fn moving(root: Div, cx: &mut Context<RootView>) -> Div {
    root
        .on_action(cx.listener(|this, _: &NavBack, _w, cx| {
            this.app.controller.nav_back();
            cx.notify();
        }))
        .on_action(cx.listener(|this, _: &NavForward, _w, cx| {
            this.app.controller.nav_forward();
            cx.notify();
        }))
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
}
