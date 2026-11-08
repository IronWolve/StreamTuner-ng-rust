//! The menu bar (plan 4.2): File, View, Services, Playback, Tools, Help as dropdowns over the kit's popup menu.

use super::RootView;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_ui::Tokens;

type Me = Entity<RootView>;

/// A menu item that runs `f` on the root view.
fn item(label: &str, me: &Me, f: impl Fn(&mut RootView, &mut Window, &mut Context<RootView>) + 'static) -> PopupMenuItem {
    let me = me.clone();
    PopupMenuItem::new(label.to_string()).on_click(move |_ev, window, cx| {
        me.update(cx, |this, cx| f(this, window, cx));
    })
}

fn check(label: &str, on: bool, me: &Me, f: impl Fn(&mut RootView, &mut Window, &mut Context<RootView>) + 'static) -> PopupMenuItem {
    item(label, me, f).checked(on)
}

impl RootView {
    pub(crate) fn menubar(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let me = cx.entity();
        let top = |id: &'static str, label: &'static str| Button::new(id).ghost().label(label);
        let m1 = me.clone();
        let file = top("m-file", "File").dropdown_menu(move |menu: PopupMenu, _w, _cx| {
            menu.item(item("Open Location\u{2026}   Ctrl+L", &m1, |t, w, cx| t.open_location_dialog(w, cx)))
                .item(item("Add station\u{2026}   Ctrl+N", &m1, |t, w, cx| t.add_station_dialog(w, cx)))
                .separator()
                .item(item("Quit   Ctrl+Q", &m1, |_t, _w, cx| cx.quit()))
        });
        let m2 = me.clone();
        let view = top("m-view", "View").dropdown_menu(move |menu: PopupMenu, window, cx| {
            let m = m2.clone();
            let (themes, current) = {
                let r = m.read(cx);
                (r.themes.iter().filter(|t| t.group.is_none()).map(|t| (t.id.clone(), t.label.clone())).collect::<Vec<_>>(), r.theme_id.clone())
            };
            let palettes: Vec<(String, String, String)> = m.read(cx).themes.iter().filter_map(|t| t.group.as_ref().map(|g| (g.clone(), t.id.clone(), t.name.clone().unwrap_or_default()))).collect();
            let mut menu = menu
                .item(item("Reload current channel   F5", &m2, |t, _w, cx| {
                    t.app.controller.reload();
                    cx.notify();
                }))
                .item(item("Song history\u{2026}", &m2, |t, w, cx| t.song_history_dialog(w, cx)))
                .separator();
            let mc = m2.clone();
            let pal = palettes.clone();
            let cur = current.clone();
            menu = menu.submenu("Colors", window, cx, move |mut sub, window, cx| {
                for group in ["Bold", "Soft", "Classic"] {
                    let items: Vec<(String, String)> = pal.iter().filter(|(g, _, _)| g == group).map(|(_, id, n)| (id.clone(), n.clone())).collect();
                    let mc = mc.clone();
                    let cur = cur.clone();
                    sub = sub.submenu(group, window, cx, move |mut s2, _w, _cx| {
                        for (id, name) in &items {
                            let idc = id.clone();
                            s2 = s2.item(check(name, cur == *id, &mc, move |t, _w, cx| t.set_theme(&idc, cx)));
                        }
                        s2
                    });
                }
                sub
            });
            let mt = m2.clone();
            menu = menu.submenu("Theme", window, cx, move |mut sub, _w, _cx| {
                for (id, label) in &themes {
                    let idc = id.clone();
                    sub = sub.item(check(label, current == *id, &mt, move |t, _w, cx| t.set_theme(&idc, cx)));
                }
                sub
            });
            menu
        });
        let m3 = me.clone();
        let services = top("m-services", "Services").dropdown_menu(move |menu: PopupMenu, _w, cx| {
            let m = m3.clone();
            let list: Vec<(String, String, bool, bool)> = {
                let r = m.read(cx);
                let host = r.app.controller.deps().host.clone();
                let mut v: Vec<(String, String, bool, bool)> = host
                    .ids()
                    .into_iter()
                    .filter(|id| id != "bookmarks" && id != "local")
                    .filter_map(|id| host.meta(&id).map(|meta| (id.clone(), meta.title, host.is_enabled(&id), host.is_visible(&id))))
                    .collect();
                v.sort_by_key(|(_, t, _, _)| t.to_lowercase());
                v
            };
            let mut menu = menu.item(PopupMenuItem::new("Favorites".to_string()).checked(true).disabled(true)).item(PopupMenuItem::new("Local".to_string()).checked(true).disabled(true)).separator();
            for (id, title, enabled, visible) in list {
                let idc = id.clone();
                menu = if enabled {
                    menu.item(check(&title, visible, &m3, move |t, _w, cx| {
                        let vis = t.app.controller.deps().host.is_visible(&idc);
                        t.app.controller.deps().host.set_visible(&idc, !vis);
                        t.app.controller.refresh_services();
                        cx.notify();
                    }))
                } else {
                    menu.item(PopupMenuItem::new(format!("{title} (disabled)")).disabled(true))
                };
            }
            menu.separator().item(item("Manage Plugins\u{2026}", &m3, |t, w, cx| t.options_dialog(w, cx)))
        });
        let m4 = me.clone();
        let playback = top("m-playback", "Playback").dropdown_menu(move |menu: PopupMenu, _w, cx| {
            let norm = m4.read(cx).app.controller.view.normalize;
            menu.item(item("Play", &m4, |t, _w, cx| {
                if let Some(r) = t.table.read(cx).selected_row() {
                    t.app.controller.play(&r);
                }
                cx.notify();
            }))
            .item(item("Stop   Ctrl+.", &m4, |t, _w, cx| {
                t.app.controller.stop();
                cx.notify();
            }))
            .separator()
            .item(check("Normalize loudness", norm, &m4, |t, _w, cx| {
                let on = !t.app.controller.view.normalize;
                t.app.controller.set_normalize(on);
                cx.notify();
            }))
        });
        let m5 = me.clone();
        let tools = top("m-tools", "Tools").dropdown_menu(move |menu: PopupMenu, _w, _cx| menu.item(item("Options\u{2026}   Ctrl+,", &m5, |t, w, cx| t.options_dialog(w, cx))));
        let m6 = me.clone();
        let help = top("m-help", "Help").dropdown_menu(move |menu: PopupMenu, _w, _cx| menu.item(item("About", &m6, |t, w, cx| t.about_dialog(w, cx))));
        div().h(px(super::MENU_H)).w_full().flex().items_center().px_1().bg(t.panel2).text_color(t.text).child(file).child(view).child(services).child(playback).child(tools).child(help).into_any_element()
    }
}
