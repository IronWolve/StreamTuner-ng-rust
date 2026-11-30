//! Window layout persistence (plan 6.4) and the close sequence (plan 5.9).

use super::RootView;
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const CLOSE_DEADLINE: Duration = Duration::from_secs(5);

/// The saved window rectangle, when it is sane and lies on a display that still exists.
pub(crate) fn saved_bounds(settings: &st_store::settings::Settings, cx: &App) -> Option<WindowBounds> {
    let v = settings.get("ui_window", &json!({}));
    let num = |k: &str| v.get(k).and_then(Value::as_i64);
    let (x, y, w, h) = (num("x")?, num("y")?, num("w")?, num("h")?);
    if !(200..=20_000).contains(&w) || !(150..=20_000).contains(&h) {
        return None;
    }
    let on_screen = cx.displays().iter().any(|d| {
        let b = d.bounds();
        let (ox, oy): (f32, f32) = (b.origin.x.into(), b.origin.y.into());
        let (dw, dh): (f32, f32) = (b.size.width.into(), b.size.height.into());
        (x as f32) >= ox - 20.0 && (y as f32) >= oy - 20.0 && (x as f32) < ox + dw - 50.0 && (y as f32) < oy + dh - 50.0
    });
    let bounds = if on_screen { Bounds::new(point(px(x as f32), px(y as f32)), size(px(w as f32), px(h as f32))) } else { Bounds::centered(None, size(px(w as f32), px(h as f32)), cx) };
    Some(if v.get("maximized").and_then(Value::as_bool).unwrap_or(false) { WindowBounds::Maximized(bounds) } else { WindowBounds::Windowed(bounds) })
}

impl RootView {
    /// Geometry, pane sizes and column widths; the volume and every other setting are written when they change.
    pub(crate) fn save_layout(&mut self, window: &Window, cx: &mut Context<Self>) {
        let (b, mut maximized) = match window.window_bounds() {
            WindowBounds::Windowed(b) => (b, false),
            WindowBounds::Maximized(b) => (b, true),
            WindowBounds::Fullscreen(b) => (b, false),
        };
        // while hidden in the tray, the platform reports a hidden state instead of maximised: keep what was seen before hiding
        if self.window_hidden {
            maximized = self.was_maximized;
        } else {
            self.was_maximized = maximized;
        }
        let n = |p: Pixels| -> i64 { f32::from(p).round() as i64 };
        let total: f32 = b.size.width.into();
        let rest = (total - 2.0 * super::MARGIN - 2.0 * super::HANDLE - self.services_w - self.categories_w).max(0.0);
        let _ = self.app.controller.deps().settings.set_many(&[
            ("ui_window", json!({ "x": n(b.origin.x), "y": n(b.origin.y), "w": n(b.size.width), "h": n(b.size.height), "maximized": maximized })),
            ("pane_sizes", json!([self.services_w.round() as i64, self.categories_w.round() as i64, rest.round() as i64])),
        ]);
        self.save_column_widths(cx);
    }

    /// One attempt to close. `false` keeps the window open while writes are still pending; the attempt repeats every
    /// 50 ms until they finish or the 5 s deadline passes.
    pub(crate) fn try_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.try_close_as(window, cx, false)
    }

    /// `real_quit` is a Quit from the menu, Ctrl+Q or the tray: it never hides to the tray.
    fn try_close_as(&mut self, window: &mut Window, cx: &mut Context<Self>, real_quit: bool) -> bool {
        // close-to-tray: only when enabled, a tray exists and is shown, and this is not a real quit
        if !real_quit && self.app.controller.deps().settings.get_bool("tray_close", false) && self.integration.tray_visible() {
            self.was_maximized = matches!(window.window_bounds(), WindowBounds::Maximized(_));
            self.save_layout(window, cx);
            self.window_hidden = true;
            super::integration::set_window_visible(window, false);
            return false;
        }
        let now = Instant::now();
        if self.closing.is_none() {
            self.save_layout(window, cx);
            super::dialogwin::flush_all(cx);
            self.app.controller.retry_saves();
            self.closing = Some(now + CLOSE_DEADLINE);
        }
        let deadline = self.closing.unwrap_or(now);
        if !self.shut && self.app.controller.unsaved_work() {
            if now < deadline {
                self.app.controller.set_status("Saving changes before closing\u{2026}", false, None);
                self.schedule_close_retry(window, cx);
            } else {
                self.closing = None;
                // a Quit from the tray may find the window hidden: the reason must be on screen
                self.window_hidden = false;
                super::integration::set_window_visible(window, true);
                self.app.controller.set_status("Changes are not saved yet. Keep this window open and retry closing after storage is available.", true, None);
            }
            cx.notify();
            return false;
        }
        if !self.shut {
            self.shut = true;
            self.icons.shutdown();
            self.closing_engine = Some(self.app.controller.begin_shutdown());
        }
        if self.closing_engine.as_ref().is_some_and(|rx| !matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty))) {
            self.closing_engine = None;
        }
        if now < deadline && (self.closing_engine.is_some() || !self.app.controller.cache_idle()) {
            self.schedule_close_retry(window, cx);
            return false;
        }
        true
    }

    fn schedule_close_retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.retry_pending {
            return;
        }
        self.retry_pending = true;
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(50)).await;
            if this.upgrade().is_none() {
                break;
            }
            let done = cx.update(|window, cx| {
                this.update(cx, |this, cx| {
                    this.retry_pending = false;
                    if this.try_close_as(window, cx, true) {
                        cx.quit();
                    }
                })
                .is_ok()
            });
            if done.unwrap_or(false) {
                break;
            }
        })
        .detach();
    }

    /// Quit (menu, Ctrl+Q): a real quit through the same sequence.
    pub(crate) fn quit_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.try_close_as(window, cx, true) {
            cx.quit();
        }
    }
}
