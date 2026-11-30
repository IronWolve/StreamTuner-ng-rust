//! The contents of the six top-level menus.

use super::*;

/// A menu's contents, built each time it opens.
pub(crate) type MenuBuilder = Rc<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

/// The six top-level menus with their mnemonic letters (plan 4.2).
pub(crate) fn menu_defs(me: &Me) -> Vec<(&'static str, char, MenuBuilder)> {
        let me = me.clone();
        let m1 = me.clone();
        let file: MenuBuilder = Rc::new(move |menu: PopupMenu, _w: &mut Window, cx: &mut Context<PopupMenu>| {
            let adding = m1.read(cx).app.controller.batch_pending;
            menu.item(item("Open Location\u{2026}   Ctrl+L", &m1, |t, w, cx| t.open_location_dialog(w, cx)))
                .item(item("Add station\u{2026}   Ctrl+N", &m1, |t, w, cx| t.add_station_dialog(w, cx)).disabled(adding))
                .separator()
                .item(item("Quit   Ctrl+Q", &m1, |t, w, cx| t.quit_app(w, cx)))
        });
        let m2 = me.clone();
        let view: MenuBuilder = Rc::new(move |menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>| {
            let m = m2.clone();
            let (can_back, can_forward) = {
                let r = m.read(cx);
                (r.app.controller.can_back(), r.app.controller.can_forward())
            };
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
            let mut menu = menu
                .item(nav_item("Back   Alt+Left", "nav-back", "The list you looked at before (mouse Back button)", can_back, &m2, |t| t.app.controller.nav_back()))
                .item(nav_item("Forward   Alt+Right", "nav-forward", "Go on to the list you came back from (mouse Forward button)", can_forward, &m2, |t| t.app.controller.nav_forward()))
                .separator()
                .item(item("Reload current channel   F5", &m2, |t, _w, cx| {
                    t.app.controller.reload();
                    cx.notify();
                }));
            menu = menu.item(item("Reload all   Shift+F5", &m2, |t, _w, cx| {
                t.app.controller.reload_all();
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
                        t.viz.update(cx, |v, _| v.reset_width());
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
            let theme_rows = themes.clone();
            menu = menu.submenu("Theme", window, cx, move |mut sub, _w, cx| {
                let ids: Vec<String> = theme_rows.iter().map(|(id, _)| id.clone()).collect();
                let cur = mt.read(cx).theme_id.clone();
                let cursor = ids.iter().position(|id| id == &cur).unwrap_or(0);
                let menu_ent = cx.entity().downgrade();
                mt.update(cx, |t, _| {
                    t.theme_ids = ids;
                    t.theme_cursor = cursor;
                    t.theme_menu = Some(menu_ent);
                });
                for (i, (id, label)) in theme_rows.iter().enumerate() {
                    sub = sub.item(theme_row(i, label, id, &mt));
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
        let services: MenuBuilder = Rc::new(move |menu: PopupMenu, _w: &mut Window, cx: &mut Context<PopupMenu>| {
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
                        t.app.controller.services_changed();
                        cx.notify();
                    }))
                } else {
                    menu.item(disabled_service(&title))
                };
            }
            menu.separator().item(item("Manage Plugins\u{2026}", &m3, |t, w, cx| t.options_dialog(w, cx)))
        });
        let m4 = me.clone();
        let playback: MenuBuilder = Rc::new(move |menu: PopupMenu, _w: &mut Window, cx: &mut Context<PopupMenu>| {
            let norm = m4.read(cx).app.controller.view.normalize;
            let muted = m4.read(cx).app.controller.view.muted;
            let (can_play, can_stop) = m4.read(cx).play_and_stop(cx);
            menu.item(item("Play", &m4, |t, _w, cx| {
                t.play_selected_or_last(cx);
                cx.notify();
            })
            .disabled(!can_play))
            .item(item("Stop   Ctrl+.", &m4, |t, _w, cx| {
                t.app.controller.stop();
                cx.notify();
            })
            .disabled(!can_stop))
            .separator()
            .item(check("Mute   Ctrl+M", muted, &m4, |t, _w, cx| t.set_mute_from_ui(cx)))
            .item(check("Normalize loudness", norm, &m4, |t, _w, cx| {
                let on = !t.app.controller.view.normalize;
                t.app.controller.set_normalize(on);
                cx.notify();
            }))
        });
        let m5 = me.clone();
        let tools: MenuBuilder = Rc::new(move |menu: PopupMenu, _w: &mut Window, _cx: &mut Context<PopupMenu>| menu.item(item("Options\u{2026}   Ctrl+,", &m5, |t, w, cx| t.options_dialog(w, cx))));
        let m6 = me.clone();
        let help: MenuBuilder = Rc::new(move |menu: PopupMenu, _w: &mut Window, _cx: &mut Context<PopupMenu>| menu.item(item("About", &m6, |t, w, cx| t.about_dialog(w, cx))));
    vec![("File", 'F', file), ("View", 'V', view), ("Services", 'S', services), ("Playback", 'P', playback), ("Tools", 'T', tools), ("Help", 'H', help)]
}
