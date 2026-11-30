//! The menu bar (plan 4.2): File, View, Services, Playback, Tools, Help as dropdowns over the kit's popup menu.

use super::RootView;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use std::rc::Rc;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::ActiveTheme as _;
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

/// Back or Forward. Disabled when there is nowhere to go. The tip is the one the menu shows on hover.
fn nav_item(label: &str, id: &'static str, tip: &'static str, enabled: bool, me: &Me, go: impl Fn(&mut RootView) + 'static) -> PopupMenuItem {
    let me = me.clone();
    let label = label.to_string();
    PopupMenuItem::element(move |_w, _cx| {
        div().id(id).flex_1().child(label.clone()).tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
    })
    .disabled(!enabled)
    .on_click(move |_e, _w, cx| {
        me.update(cx, |t, cx| {
            go(t);
            cx.notify();
        });
    })
}

/// A switched-off service in the Services menu: it cannot be ticked, and says where to switch it on.
fn disabled_service(title: &str) -> PopupMenuItem {
    let label = format!("{title} (disabled)");
    PopupMenuItem::element(move |_w, _cx| {
        div().id(SharedString::from(label.clone())).flex_1().child(label.clone()).tooltip(|window, cx| Tooltip::new("Enable this service in Options \u{2192} Plugins").build(window, cx))
    })
    .disabled(true)
}

/// One checkable item per field of the feed on screen (Station locked on), then Fields... and Reset; built each time the
/// menu opens, so it follows the feed.
pub(crate) fn columns_items(mut menu: PopupMenu, me: &Me, cx: &App) -> PopupMenu {
    let choices = me.read(cx).field_choices(cx);
    let feed = me.read(cx).feed_title();
    menu = menu.item(PopupMenuItem::new(format!("Fields for {feed}")).disabled(true));
    for (key, label, shown) in choices {
        if key == "title" {
            menu = menu.item(PopupMenuItem::new(label).checked(true).disabled(true));
        } else {
            let k = key.clone();
            menu = menu.item(check(&label, shown, me, move |t, _w, cx| t.toggle_column(&k, cx)));
        }
    }
    menu.separator()
        .item(item("Fields\u{2026}", me, |t, w, cx| t.fields_dialog(w, cx)))
        .item(item("Fit columns to contents", me, |t, w, cx| t.fit_columns(w, cx)))
        .item(item("Reset this feed\u{2019}s columns", me, |t, _w, cx| t.reset_columns(cx)))
}

/// Move through a theme list. `dir` is -1 or 1, and the ends wrap.
pub(crate) fn step_theme_index(len: usize, cursor: usize, dir: isize) -> usize {
    if len == 0 {
        return 0;
    }
    (cursor as isize + dir).rem_euclid(len as isize) as usize
}

/// One theme row. The check and the highlight follow the window, not the check state captured when the menu was built.
fn theme_row(index: usize, label: &str, id: &str, me: &Me) -> PopupMenuItem {
    let label = label.to_string();
    let id_draw = id.to_string();
    let id_click = id_draw.clone();
    let (me_draw, me_click) = (me.clone(), me.clone());
    PopupMenuItem::element(move |_window, cx| {
        let (cursor, current) = {
            let t = me_draw.read(cx);
            (t.theme_cursor, t.theme_id.clone())
        };
        let on = current == id_draw;
        let hi = cursor == index;
        let accent = cx.theme().tokens.accent;
        let accent_fg = cx.theme().accent_foreground;
        let fg = cx.theme().popover_foreground;
        let bg = cx.theme().popover;
        // the kit paints its own highlight on the first row once the submenu takes the keyboard; this fill covers it
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .w_full()
            .min_h(px(22.0))
            .mx(px(-8.0))
            .px(px(8.0))
            .when(hi, |d| d.bg(accent).text_color(accent_fg))
            .when(!hi, |d| d.bg(bg).text_color(fg).hover(|h| h.bg(accent).text_color(accent_fg)))
            .child(div().w(px(14.0)).flex_none().child(if on { "\u{2713}".to_string() } else { String::new() }))
            .child(label.clone())
    })
    .on_click(move |_e, _w, cx| {
        let id = id_click.clone();
        me_click.update(cx, |t, cx| {
            if let Some(i) = t.theme_ids.iter().position(|x| x == &id) {
                t.theme_cursor = i;
            }
            t.set_theme(&id, cx);
        });
    })
}

/// Up and Down in the open Theme submenu apply the theme the highlight moves to. Enter closes it.
/// Any other key, and every other menu, is left alone.
pub(crate) fn on_theme_key(me: &Me, ev: &KeystrokeEvent, window: &mut Window, cx: &mut App) {
    if ev.keystroke.modifiers.modified() {
        return;
    }
    let dir = match ev.keystroke.key.as_str() {
        "up" => -1,
        "down" => 1,
        "enter" => 0,
        _ => return,
    };
    let handled = me.update(cx, |this, cx| this.theme_key(dir, window, cx));
    if handled {
        cx.stop_propagation();
    }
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
                let menu_ent = cx.entity();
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

/// Open menu `i` (click, hover while another is open, Alt+letter, F10). Not called from inside an update of the root view:
/// the menu's builder reads it.
pub(crate) fn open_menu(me: &Me, i: usize, window: &mut Window, cx: &mut App) {
    let (builder, slot) = {
        let r = me.read(cx);
        (r.menu_defs[i].2.clone(), r.menu_slots[i].clone())
    };
    me.update(cx, |t, cx| {
        for (j, s) in t.menu_slots.iter().enumerate() {
            if j != i {
                *s.borrow_mut() = None;
            }
        }
        t.open_menu = Some(i);
        cx.notify();
    });
    let menu = PopupMenu::build(window, cx, move |m, w, c| builder(m, w, c));
    menu.focus_handle(cx).focus(window, cx);
    let (me2, slot2) = (me.clone(), slot.clone());
    window
        .subscribe(&menu, cx, move |_, _: &DismissEvent, window, cx| {
            focus_window(&me2, window, cx);
            *slot2.borrow_mut() = None;
            me2.update(cx, |t, cx| {
                if t.open_menu == Some(i) {
                    t.open_menu = None;
                }
                cx.notify();
            });
        })
        .detach();
    *slot.borrow_mut() = Some(menu);
    me.read(cx).menu_focus[i].set(true);
    me.update(cx, |_, cx| cx.notify());
}

/// Closing a menu gives the keyboard back to the window, after the popover has finished closing.
fn focus_window(me: &Me, window: &mut Window, cx: &mut App) {
    let me = me.clone();
    window.defer(cx, move |w, cx| {
        let f = me.read(cx).focus.clone();
        w.focus(&f, cx);
    });
}

fn close_menu(me: &Me, i: usize, window: &mut Window, cx: &mut App) {
    focus_window(me, window, cx);
    me.update(cx, |t, cx| {
        *t.menu_slots[i].borrow_mut() = None;
        if t.open_menu == Some(i) {
            t.open_menu = None;
        }
        cx.notify();
    });
}

/// "File" with its mnemonic letter underlined.
fn mnemonic_label(label: &str, key: char) -> AnyElement {
    match label.char_indices().find(|(_, c)| c.eq_ignore_ascii_case(&key)) {
        Some((i, c)) => {
            let (pre, post) = (&label[..i], &label[i + c.len_utf8()..]);
            div().flex().flex_row().child(pre.to_string()).child(div().underline().child(c.to_string())).child(post.to_string()).into_any_element()
        }
        None => div().child(label.to_string()).into_any_element(),
    }
}

impl RootView {
    pub(crate) fn menubar(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let me = cx.entity();
        let mut bar = div().h(px(super::MENU_H)).w_full().flex().items_center().px_1().bg(t.panel2).text_color(t.text);
        for (i, (label, key, _)) in self.menu_defs.iter().enumerate() {
            let slot = self.menu_slots[i].clone();
            let pending = self.menu_focus[i].clone();
            let (me_change, me_hover) = (me.clone(), me.clone());
            let trigger = Button::new(("m-top", i)).ghost().child(mnemonic_label(label, *key)).on_hover(move |hovered: &bool, window, cx| {
                // while one menu is open, moving onto another switches to it
                if *hovered && me_hover.read(cx).open_menu.is_some_and(|o| o != i) {
                    open_menu(&me_hover, i, window, cx);
                }
            });
            let popover = Popover::new(("menu-pop", i))
                .appearance(false)
                .overlay_closable(false)
                .anchor(Anchor::TopLeft)
                .open(self.open_menu == Some(i))
                .on_open_change(move |open: &bool, window, cx| {
                    if *open {
                        open_menu(&me_change, i, window, cx);
                    } else {
                        close_menu(&me_change, i, window, cx);
                    }
                })
                .trigger(trigger)
                .content(move |_, window, cx| match slot.borrow().clone() {
                    Some(m) => {
                        // the popover takes the keyboard when it opens; the menu needs it for the arrow keys
                        if pending.replace(false) {
                            m.focus_handle(cx).focus(window, cx);
                        }
                        m.into_any_element()
                    }
                    None => div().into_any_element(),
                });
            bar = bar.child(popover);
        }
        bar.into_any_element()
    }

    /// Up or Down applies the theme the highlight moves onto. Enter closes the menu on the theme already applied.
    fn theme_key(&mut self, dir: isize, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self.theme_menu.clone() else { return false };
        if !menu.read(cx).focus_handle(cx).is_focused(window) {
            return false;
        }
        if self.theme_ids.is_empty() {
            return false;
        }
        if dir == 0 {
            let id = self.theme_ids.get(self.theme_cursor).cloned();
            if let Some(id) = id {
                self.set_theme(&id, cx);
            }
            self.close_named_menu("View", window, cx);
            return true;
        }
        let next = step_theme_index(self.theme_ids.len(), self.theme_cursor, dir);
        self.theme_cursor = next;
        if let Some(id) = self.theme_ids.get(next).cloned() {
            self.set_theme(&id, cx);
        }
        menu.update(cx, |_, cx| cx.notify());
        true
    }

    /// Close one top menu. Used from inside an update of this view, so it does not update the view again.
    fn close_named_menu(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(i) = self.menu_defs.iter().position(|(label, _, _)| *label == name) else { return };
        let me = cx.entity();
        focus_window(&me, window, cx);
        *self.menu_slots[i].borrow_mut() = None;
        if self.open_menu == Some(i) {
            self.open_menu = None;
        }
        cx.notify();
    }

    /// Alt+letter and F10: open a menu from the keyboard (built after the current update has finished).
    pub(crate) fn open_menu_later(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let me = cx.entity();
        window.defer(cx, move |window, cx| open_menu(&me, i, window, cx));
    }
}

#[cfg(test)]
include!("menus.tests.rs");
