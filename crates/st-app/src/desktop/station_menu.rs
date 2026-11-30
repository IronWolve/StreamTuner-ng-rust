//! The right-click menu of a station: one builder for a row of the table and for the station in the player bar, so the
//! items the two share cannot drift apart.

use super::actions::{delete_from, DeleteFrom};
use super::{menus, songs_ui, RootView};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_core::Row;

type Me = Entity<RootView>;

/// Where the menu is opened.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum From {
    Table,
    NowPlaying,
}

/// An item that runs `f` on the main view with this station, then draws the view again.
fn act(label: &str, me: &Me, row: &Row, f: impl Fn(&mut RootView, &Row, &mut Window, &mut Context<RootView>) + 'static) -> PopupMenuItem {
    let (me, row) = (me.clone(), row.clone());
    PopupMenuItem::new(label.to_string()).on_click(move |_e, window, cx| {
        me.update(cx, |t, cx| {
            f(t, &row, window, cx);
            cx.notify();
        })
    })
}

fn favorite_item(me: &Me, row: &Row, cx: &App) -> PopupMenuItem {
    let label = if me.read(cx).app.controller.is_favorite(&row.url) { "Remove favorite" } else { "\u{2605} Favorite" };
    act(label, me, row, |t, row, _w, cx| t.toggle_favorite_row(row, cx))
}

fn copy_url_item(me: &Me, row: &Row) -> PopupMenuItem {
    act("Copy URL", me, row, |t, row, _w, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(st_core::security::copy_url(&st_ui::address::shown(&row.url))));
        t.app.controller.set_status("URL copied", false, Some(3));
    })
}

fn copy_song_item(label: &str, me: &Me, row: &Row, song: &str) -> PopupMenuItem {
    let song = song.to_string();
    act(label, me, row, move |t, _row, _w, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(song.clone()));
        t.app.controller.set_status("Song copied", false, Some(3));
    })
}

/// The web searches: for the song, when one is known, and for the station, which a saved favorite without a song has too.
fn search_items(mut menu: PopupMenu, row: &Row, song: &str) -> PopupMenu {
    if !song.is_empty() {
        menu = menu.item(songs_ui::search_item(song));
    }
    if !row.title.trim().is_empty() {
        menu = menu.item(songs_ui::station_search_item(&row.title));
    }
    menu
}

/// Info, Recache icon and Open Website.
fn about_items(menu: PopupMenu, me: &Me, row: &Row) -> PopupMenu {
    let mut menu = menu.item(act("Info\u{2026}", me, row, |t, row, window, cx| t.station_info_dialog(row.clone(), window, cx))).item(act("Recache icon", me, row, |t, row, _w, _cx| {
        if t.icons.recache(row) {
            t.app.controller.set_status(&format!("Re-caching icon for {}\u{2026}", row.title), false, None);
        } else {
            t.app.controller.set_status(crate::pool::QUEUE_FULL, true, Some(5));
        }
    }));
    if st_core::security::valid_url(&row.homepage, false, true, false) {
        let page = row.homepage.clone();
        menu = menu.item(PopupMenuItem::new("Open Website").on_click(move |_e, _w, cx| cx.open_url(&page)));
    }
    menu
}

/// The song to offer: in the table, the live track when this is the station that is playing, else what its list says is
/// on now; in the player bar, the playing station's own.
fn song_of(from: From, me: &Me, row: &Row, cx: &App) -> String {
    match me.read(cx).app.controller.view.playing.as_ref() {
        Some(p) if from == From::Table && p.row.url == row.url && !p.row.playing.is_empty() => p.row.playing.clone(),
        _ => row.playing.clone(),
    }
}

pub(crate) fn station_menu(menu: PopupMenu, from: From, me: &Me, row: &Row, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let song = song_of(from, me, row, cx);
    match from {
        From::Table => table_menu(menu, me, row, &song, window, cx),
        From::NowPlaying => playing_menu(menu, me, row, &song, cx),
    }
}

fn table_menu(menu: PopupMenu, me: &Me, row: &Row, song: &str, window: &mut Window, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let mut menu = menu.item(act("Play", me, row, |t, row, _w, _cx| t.app.controller.play(row))).item(favorite_item(me, row, cx)).separator().item(copy_url_item(me, row));
    // only a station that has a song gets the item: each feed differs, and many have no Now Playing
    if !song.is_empty() {
        menu = menu.item(copy_song_item("Copy song", me, row, song));
    }
    menu = about_items(search_items(menu, row, song), me, row);
    let view = &me.read(cx).app.controller.view;
    // search results shown from Local are stations of other lists: the same rule as the Delete key
    if delete_from(view.current_service.as_deref(), view.current_category.as_deref(), view.in_search) == Some(DeleteFrom::Local) {
        menu = menu.separator().item(act("Remove from Local", me, row, |t, row, _w, _cx| t.app.controller.remove_local(&row.url)));
    }
    // choose the fields for this feed
    let me = me.clone();
    menu.separator().submenu("Columns", window, cx, move |sub, _w, cx| menus::columns_items(sub, &me, cx))
}

fn playing_menu(menu: PopupMenu, me: &Me, row: &Row, song: &str, cx: &App) -> PopupMenu {
    let mut menu = menu.item(favorite_item(me, row, cx)).separator();
    if !song.is_empty() {
        menu = menu.item(copy_song_item("Copy playing track", me, row, song));
    }
    menu = menu.item(copy_url_item(me, row));
    about_items(search_items(menu, row, song).separator(), me, row)
}
