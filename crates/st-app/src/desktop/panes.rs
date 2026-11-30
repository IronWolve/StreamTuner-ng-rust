//! Keyboard movement between the three panes (Services, Categories, Stations) and inside the two lists. Tab, Shift+Tab and
//! F6 cycle the panes; in a list the arrow keys, Home, End, Page Up and Page Down move the selection, Right or Enter goes to
//! the next pane, Left back, and letters jump to the entry that starts with them (the same letter again steps on).

use super::RootView;
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::time::{Duration, Instant};

/// Letters typed within a second pick the first entry that starts with them; the same letter again steps to the next one.
#[derive(Default)]
pub(crate) struct TypeAhead {
    typed: String,
    at: Option<Instant>,
}

impl TypeAhead {
    pub(crate) fn find(&mut self, ch: &str, items: &[String], current: Option<usize>) -> Option<usize> {
        let now = Instant::now();
        if self.at.is_none_or(|t| now.duration_since(t) > Duration::from_millis(1000)) {
            self.typed.clear();
        }
        self.at = Some(now);
        self.typed.push_str(&ch.to_lowercase());
        let first = self.typed.chars().next();
        let count = self.typed.chars().count();
        let repeated = count > 1 && self.typed.chars().all(|c| Some(c) == first);
        let prefix: String = if repeated { first.into_iter().collect() } else { self.typed.clone() };
        let n = items.len();
        if n == 0 {
            return None;
        }
        // a first or repeated letter looks after the current entry; a longer prefix may stay on it
        let start = match current {
            None => 0,
            Some(i) if count == 1 || repeated => i + 1,
            Some(i) => i,
        };
        (0..n).map(|k| (start + k) % n).find(|i| items[*i].to_lowercase().trim_start_matches(|c: char| !c.is_alphanumeric()).starts_with(&prefix))
    }
}

const PANES: usize = 3;

impl RootView {
    /// Which pane has the keyboard: 0 Services, 1 Categories, 2 Stations.
    pub(crate) fn current_pane(&self, window: &Window, cx: &App) -> Option<usize> {
        if self.svc_focus.is_focused(window) {
            Some(0)
        } else if self.cat_focus.is_focused(window) {
            Some(1)
        } else if self.table.read(cx).focus_handle().is_focused(window) {
            Some(2)
        } else {
            None
        }
    }

    pub(crate) fn focus_pane(&mut self, pane: usize, window: &mut Window, cx: &mut Context<Self>) {
        match pane {
            0 => window.focus(&self.svc_focus, cx),
            1 => window.focus(&self.cat_focus, cx),
            _ => {
                let f = self.table.read(cx).focus_handle().clone();
                window.focus(&f, cx);
            }
        }
        self.select_first_if_none(pane, cx);
        cx.notify();
    }

    /// Entering a pane that has no selection lands on its first entry, so Enter and the arrows work at once.
    fn select_first_if_none(&mut self, pane: usize, cx: &mut Context<Self>) {
        let view = &self.app.controller.view;
        match pane {
            0 if view.current_service.is_none() => {
                if let Some(first) = view.services.first().map(|s| s.id.clone()) {
                    self.app.controller.select_service(&first);
                }
            }
            1 if view.current_category.is_none() => {
                if let Some(first) = view.categories.first().cloned() {
                    self.app.controller.select_category(&first);
                }
            }
            2 => self.table.update(cx, |t, cx| {
                if t.selected_row().is_none() && t.displayed() > 0 {
                    t.select_displayed_index(0, cx);
                }
            }),
            _ => {}
        }
    }

    /// Bring the current service and category into view after a change made elsewhere (a click, Back, a restored list).
    pub(crate) fn show_selection(&self, service_changed: bool, categories_replaced: bool) {
        let view = &self.app.controller.view;
        if service_changed {
            if let Some(i) = view.services.iter().position(|s| Some(&s.id) == view.current_service.as_ref()) {
                self.svc_scroll.scroll_to_item(i);
            }
        }
        if categories_replaced {
            // a new list starts at the top, not where the one before it was left
            let base = self.cats_scroll.0.borrow().base_handle.clone();
            base.set_offset(point(px(0.0), px(0.0)));
        }
        if let Some(i) = view.current_category.as_ref().and_then(|c| view.categories.iter().position(|x| x == c)) {
            self.cat_scroll_to(i);
        }
    }

    /// Tab (or F6) to the next pane, Shift+Tab (or Shift+F6) to the one before; with no pane focused, the first or the last.
    pub(crate) fn cycle_pane(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let next = match (self.current_pane(window, cx), back) {
            (None, false) => 0,
            (None, true) => PANES - 1,
            (Some(i), false) => (i + 1) % PANES,
            (Some(i), true) => (i + PANES - 1) % PANES,
        };
        self.focus_pane(next, window, cx);
    }

    /// A key in the Services (pane 0) or Categories (pane 1) list.
    pub(crate) fn list_key(&mut self, pane: usize, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        if ev.keystroke.key == "space" && !(m.control || m.alt || m.platform || m.shift) {
            self.space_pressed(false, cx);
            return;
        }
        let view = &self.app.controller.view;
        let (items, ids, cur): (Vec<String>, Vec<String>, Option<usize>) = if pane == 0 {
            let cur = view.current_service.as_ref().and_then(|c| view.services.iter().position(|s| &s.id == c));
            (view.services.iter().map(|s| s.title.clone()).collect(), view.services.iter().map(|s| s.id.clone()).collect(), cur)
        } else {
            let cur = view.current_category.as_ref().and_then(|c| view.categories.iter().position(|x| x == c));
            (view.categories.clone(), view.categories.clone(), cur)
        };
        let n = items.len();
        if n == 0 {
            return;
        }
        let last = n - 1;
        let target: Option<usize> = match ev.keystroke.key.as_str() {
            "down" => Some(cur.map_or(0, |i| (i + 1).min(last))),
            "up" => Some(cur.map_or(0, |i| i.saturating_sub(1))),
            "pagedown" => Some(cur.map_or(0, |i| (i + 10).min(last))),
            "pageup" => Some(cur.map_or(0, |i| i.saturating_sub(10))),
            "home" => Some(0),
            "end" => Some(last),
            "enter" | "right" => {
                self.focus_pane(pane + 1, window, cx);
                None
            }
            "left" if pane > 0 => {
                self.focus_pane(pane - 1, window, cx);
                None
            }
            _ => {
                let m = &ev.keystroke.modifiers;
                match ev.keystroke.key_char.as_deref().filter(|c| !(m.control || m.alt || m.platform) && c.chars().count() == 1 && c.chars().all(char::is_alphanumeric)) {
                    Some(c) => {
                        let c = c.to_string();
                        let typed = if pane == 0 { &mut self.svc_typed } else { &mut self.cat_typed };
                        typed.find(&c, &items, cur)
                    }
                    None => None,
                }
            }
        };
        if let Some(i) = target.filter(|i| Some(*i) != cur) {
            if pane == 0 {
                self.svc_scroll.scroll_to_item(i);
                self.app.controller.select_service(&ids[i]);
            } else {
                self.cat_scroll_to(i);
                self.app.controller.select_category(&ids[i]);
            }
            cx.notify();
        }
    }

    fn cat_scroll_to(&self, i: usize) {
        self.cats_scroll.scroll_to_item(i, ScrollStrategy::Nearest);
    }
}

#[cfg(test)]
include!("panes.tests.rs");
