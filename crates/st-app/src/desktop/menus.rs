//! The menu bar (plan 4.2): File, View, Services, Playback, Tools, Help as dropdowns over the kit's popup menu.

use super::RootView;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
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

/// One checkable item per table column (Station locked on), then Reset columns; built each time the menu opens.
pub(crate) fn columns_items(mut menu: PopupMenu, me: &Me, cx: &App) -> PopupMenu {
    let choices = me.read(cx).table.read(cx).column_choices();
    for (key, label, shown) in choices {
        if key == "title" {
            menu = menu.item(PopupMenuItem::new(label).checked(true).disabled(true));
        } else {
            let k = key.clone();
            menu = menu.item(check(&label, shown, me, move |t, _w, cx| t.toggle_column(&k, cx)));
        }
    }
    menu.separator().item(item("Reset columns", me, |t, _w, cx| t.reset_columns(cx)))
}

/// A palette entry: three 20x18 swatches (background, panel, text) and the name.
fn palette_item(name: &str, th: &st_theme::Theme, checked: bool, me: &Me, id: String) -> PopupMenuItem {
    let (bg, panel, text) = (st_ui::color(th.bg), st_ui::color(th.panel), st_ui::color(th.text));
    let name = name.to_string();
    let me = me.clone();
    let (card_name, card_id) = (name.clone(), SharedString::from(format!("pal-{id}")));
    PopupMenuItem::element(move |_w, _cx| {
        // hovering shows a preview card in the palette's own colours; clicking applies it (hover never changes the theme)
        let (n, tip_name) = (name.clone(), card_name.clone());
        div()
            .id(card_id.clone())
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(div().flex().flex_row().child(div().w(px(20.0)).h(px(18.0)).bg(bg)).child(div().w(px(20.0)).h(px(18.0)).bg(panel)).child(div().w(px(20.0)).h(px(18.0)).bg(text)))
            .child(n)
            .tooltip(move |window, cx| {
                let tip_name = tip_name.clone();
                Tooltip::element(move |_w, _cx| {
                    div()
                        .flex()
                        .flex_col()
                        .bg(bg)
                        .text_color(text)
                        .child(div().px_3().py_2().flex().flex_col().child(div().font_weight(FontWeight::BOLD).child(tip_name.clone())).child("Station \u{b7} Genre"))
                        .child(div().px_3().py_2().bg(panel).child("Click to apply these colors"))
                })
                .build(window, cx)
            })
    })
    .checked(checked)
    .on_click(move |_e, _w, cx| {
        let id = id.clone();
        me.update(cx, |t, cx| t.set_theme(&id, cx));
    })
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
                .item(item("Quit   Ctrl+Q", &m1, |t, w, cx| t.quit_app(w, cx)))
        });
        let m2 = me.clone();
        let view = top("m-view", "View").dropdown_menu(move |menu: PopupMenu, window, cx| {
            let m = m2.clone();
            let (themes, current) = {
                let r = m.read(cx);
                (r.themes.iter().filter(|t| t.group.is_none()).map(|t| (t.id.clone(), t.label.clone())).collect::<Vec<_>>(), r.theme_id.clone())
            };
            let all_themes = m.read(cx).themes.clone();
            let settings = m.read(cx).app.controller.deps().settings.clone();
            let art = settings.get_bool("show_album_art", true);
            let viz = settings.get_str("visualization", "vu");
            let wp_on = settings.get_bool("wallpaper_enabled", true);
            let wp_img = settings.get_str("wallpaper_image", "").trim().to_string();
            let mut menu = menu.item(item("Reload current channel   F5", &m2, |t, _w, cx| {
                t.app.controller.reload();
                cx.notify();
            }));
            let mcol = m2.clone();
            menu = menu.submenu("Columns", window, cx, move |sub, _w, cx| columns_items(sub, &mcol, cx));
            menu = menu.item(check("Show album art", art, &m2, |t, _w, cx| {
                let on = !t.app.controller.deps().settings.get_bool("show_album_art", true);
                t.put("show_album_art", serde_json::Value::Bool(on));
                cx.notify();
            }));
            let mv = m2.clone();
            menu = menu.submenu("Visualization", window, cx, move |mut sub, _w, _cx| {
                for (label, mode) in [("Off", "off"), ("VU Meter", "vu"), ("Level history", "spectrogram")] {
                    sub = sub.item(check(label, viz == mode, &mv, move |t, _w, cx| {
                        t.app.controller.set_visualization(mode);
                        t.viz_width = super::viz_ui::VIZ_W;
                        cx.notify();
                    }));
                }
                sub
            });
            menu = menu.item(item("Song history\u{2026}", &m2, |t, w, cx| t.song_history_dialog(w, cx))).separator();
            let mc = m2.clone();
            let themes_for_colors = all_themes.clone();
            let cur = current.clone();
            menu = menu.submenu("Colors", window, cx, move |mut sub, window, cx| {
                for group in ["Bold", "Soft", "Classic"] {
                    let items: Vec<st_theme::Theme> = themes_for_colors.iter().filter(|t| t.group.as_deref() == Some(group)).cloned().collect();
                    let mc = mc.clone();
                    let cur = cur.clone();
                    sub = sub.submenu(group, window, cx, move |mut s2, _w, _cx| {
                        for th in &items {
                            s2 = s2.item(palette_item(th.name.as_deref().unwrap_or(&th.label), th, cur == th.id, &mc, th.id.clone()));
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
            let mw = m2.clone();
            menu = menu.submenu("Wallpaper", window, cx, move |mut sub, _w, _cx| {
                sub = sub.item(check("Off", !wp_on, &mw, |t, _w, cx| t.set_wallpaper(None, cx))).separator();
                for (spec, label) in super::prefs::WALLPAPERS {
                    sub = sub.item(check(label, wp_on && wp_img == spec, &mw, move |t, _w, cx| t.set_wallpaper(Some(spec), cx)));
                }
                let custom = wp_on && !wp_img.is_empty() && !super::prefs::WALLPAPERS.iter().any(|(s, _)| *s == wp_img);
                sub.separator().item(check("Load image\u{2026}", custom, &mw, |t, _w, cx| t.load_wallpaper_image(cx)))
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
