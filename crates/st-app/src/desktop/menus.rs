//! The menu bar (plan 4.2): File, View, Services, Playback, Tools, Help as dropdowns over the kit's popup menu.

use super::{prefs, RootView};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use std::rc::Rc;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_ui::Tokens;

mod defs;
pub(crate) use defs::*;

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

/// Clear `slot` only if it still holds the entry whose id matches `expected`.
fn clear_matching_slot<T, K: PartialEq>(slot: &std::cell::RefCell<Option<T>>, expected: K, id_of: impl FnOnce(&T) -> K) -> bool {
    let mut cur = slot.borrow_mut();
    if cur.as_ref().is_some_and(|m| id_of(m) == expected) {
        *cur = None;
        true
    } else {
        false
    }
}

/// Whether a menu dismissal should restore focus to the main window (false once focus already moved elsewhere).
fn should_restore_window_focus<K: PartialEq>(focused: Option<&K>, dismissed: Option<&K>, dismissed_contains_focused: bool) -> bool {
    match focused {
        None => true,
        Some(cur) => dismissed.is_some_and(|fh| fh == cur || dismissed_contains_focused),
    }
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
        t.theme_menu = None;
        t.open_menu = Some(i);
        cx.notify();
    });
    let menu = PopupMenu::build(window, cx, move |m, w, c| builder(m, w, c));
    let menu_id = menu.entity_id();
    let menu_focus = menu.focus_handle(cx);
    menu_focus.focus(window, cx);
    let (me2, slot2) = (me.clone(), slot.clone());
    window
        .subscribe(&menu, cx, move |_, _: &DismissEvent, window, cx| {
            focus_window(&me2, Some(menu_focus.clone()), window, cx);
            clear_matching_slot(&slot2, menu_id, |m| m.entity_id());
            me2.update(cx, |t, cx| {
                if t.open_menu == Some(i) {
                    t.open_menu = None;
                    t.theme_menu = None;
                }
                cx.notify();
            });
        })
        .detach();
    *slot.borrow_mut() = Some(menu);
    me.read(cx).menu_focus[i].set(true);
    me.update(cx, |_, cx| cx.notify());
}

/// Closing a menu gives the keyboard back to the window, unless focus already moved to another control.
fn focus_window(me: &Me, dismissed: Option<FocusHandle>, window: &mut Window, cx: &mut App) {
    let me = me.clone();
    window.defer(cx, move |w, cx| {
        let focused = w.focused(cx);
        let contains = dismissed.as_ref().is_some_and(|fh| fh.contains_focused(w, cx));
        if should_restore_window_focus(focused.as_ref(), dismissed.as_ref(), contains) {
            let f = me.read(cx).focus.clone();
            w.focus(&f, cx);
        }
    });
}

fn close_menu(me: &Me, i: usize, window: &mut Window, cx: &mut App) {
    let dismissed = me.read(cx).menu_slots[i].borrow().as_ref().map(|m| m.focus_handle(cx));
    focus_window(me, dismissed, window, cx);
    me.update(cx, |t, cx| {
        *t.menu_slots[i].borrow_mut() = None;
        if t.open_menu == Some(i) {
            t.open_menu = None;
            t.theme_menu = None;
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
        let Some(menu) = self.theme_menu.as_ref().and_then(WeakEntity::upgrade) else {
            self.theme_menu = None;
            return false;
        };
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
        let dismissed = self.menu_slots[i].borrow().as_ref().map(|m| m.focus_handle(cx));
        let me = cx.entity();
        focus_window(&me, dismissed, window, cx);
        *self.menu_slots[i].borrow_mut() = None;
        if self.open_menu == Some(i) {
            self.open_menu = None;
        }
        if name == "View" || self.open_menu.is_none() {
            self.theme_menu = None;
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
