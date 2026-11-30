//! Dialog windows: every dialog is a window of its own, with the system's title bar, so it moves anywhere on the screen
//! and resizes like any window and is not confined to the main window. A window of each kind remembers its size and
//! place (`dialog_bounds`), a dialog that is already open is brought forward instead of opening twice, and closing the
//! main window closes them all.

use super::RootView;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::{json, Value};
use st_store::settings::Settings;
use st_ui::tokens;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// What a dialog window shows, rebuilt every frame: the body and the row of buttons under it.
pub(crate) struct Parts {
    pub body: AnyElement,
    pub footer: Option<AnyElement>,
}

pub(crate) type Builder = Box<dyn Fn(&mut Window, &mut App) -> Parts>;

/// What to do when a dialog of the same kind is already open.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reuse {
    /// Bring the open one forward.
    Focus,
    /// Close the open one and open this.
    Replace,
    /// Open another.
    Many,
}

pub(crate) struct Spec {
    pub key: String,
    pub title: String,
    pub size: (f32, f32),
    pub min: (f32, f32),
    pub reuse: Reuse,
    /// The body scrolls as a whole; false when the body has its own scrolling and fills the window.
    pub scroll: bool,
    /// Keep this kind's size and place for the next time.
    pub remember: bool,
    pub settings: Settings,
    /// The main window's bounds, to open centred over it.
    pub parent: Bounds<Pixels>,
}

#[derive(Default)]
struct Registry {
    open: HashMap<String, AnyWindowHandle>,
    ids: HashSet<WindowId>,
}

impl Global for Registry {}

/// Is this window one of the dialog windows?
pub(crate) fn is_dialog(cx: &App, id: WindowId) -> bool {
    cx.try_global::<Registry>().is_some_and(|r| r.ids.contains(&id))
}

fn displays(cx: &App) -> Vec<Bounds<Pixels>> {
    cx.displays().into_iter().map(|d| d.bounds()).collect()
}

fn saved_bounds(spec: &Spec) -> Option<[f32; 4]> {
    let all = spec.settings.get("dialog_bounds", &json!({}));
    let a = all.get(&spec.key)?.as_array()?;
    let v: Vec<f32> = a.iter().filter_map(|x| x.as_f64().map(|f| f as f32)).collect();
    (v.len() == 4).then(|| [v[0], v[1], v[2], v[3]])
}

/// The saved place when its title bar is still on a screen, else centred over the main window.
fn initial_bounds(spec: &Spec, cx: &App) -> Bounds<Pixels> {
    let screens = displays(cx);
    let centre = spec.parent.center();
    let screen = screens.iter().find(|d| d.contains(&centre)).or(screens.first()).copied().unwrap_or_else(|| Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1080.0))));
    let (sw, sh): (f32, f32) = (screen.size.width.into(), screen.size.height.into());
    if spec.remember {
        if let Some([x, y, w, h]) = saved_bounds(spec) {
            let title_bar = point(px(x + 40.0), px(y + 12.0));
            if screens.iter().any(|d| d.contains(&title_bar)) {
                return Bounds::new(point(px(x), px(y)), size(px(w.max(spec.min.0)), px(h.max(spec.min.1))));
            }
        }
    }
    let (w, h) = (spec.size.0.min(sw - 60.0).max(spec.min.0), spec.size.1.min(sh - 100.0).max(spec.min.1));
    let (ox, oy): (f32, f32) = (screen.origin.x.into(), screen.origin.y.into());
    let (cx_, cy_): (f32, f32) = (centre.x.into(), centre.y.into());
    let x = (cx_ - w / 2.0).clamp(ox + 10.0, (ox + sw - w - 10.0).max(ox + 10.0));
    let y = (cy_ - h / 2.0).clamp(oy + 10.0, (oy + sh - h - 40.0).max(oy + 10.0));
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

/// Open a dialog window. `init` runs inside the new window, so inputs and other things that belong to a window are
/// created there; it returns what the window shows. The window opens as soon as the update that asked for it is over:
/// its first frame is drawn at once, and the views it shows read the main view, which is still being updated.
pub(crate) fn open(cx: &mut App, spec: Spec, init: impl FnOnce(&mut Window, &mut App) -> Builder + 'static) {
    cx.defer(move |cx| open_now(cx, spec, init));
}

fn open_now(cx: &mut App, spec: Spec, init: impl FnOnce(&mut Window, &mut App) -> Builder + 'static) {
    if spec.reuse != Reuse::Many {
        let known = cx.try_global::<Registry>().and_then(|r| r.open.get(&spec.key).copied());
        if let Some(h) = known {
            let replace = spec.reuse == Reuse::Replace;
            let alive = h.update(cx, |_, window, _| if replace { window.remove_window() } else { window.activate_window() }).is_ok();
            if alive && !replace {
                return;
            }
        }
    }
    let bounds = initial_bounds(&spec, cx);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions { title: Some(spec.title.clone().into()), appears_transparent: false, traffic_light_position: None }),
        focus: true,
        show: true,
        kind: WindowKind::Normal,
        is_resizable: true,
        is_minimizable: true,
        window_min_size: Some(size(px(spec.min.0), px(spec.min.1))),
        ..WindowOptions::default()
    };
    let key = spec.key.clone();
    let opened = gpui_kit::open_window(opts, cx, move |window, cx| {
        let build = init(window, cx);
        cx.new(|cx| DialogWindow::new(build, spec, window, cx))
    });
    if let Ok((handle, _)) = opened {
        let any: AnyWindowHandle = handle.into();
        let registry = cx.default_global::<Registry>();
        registry.open.insert(key, any);
        registry.ids.insert(any.window_id());
    }
}

struct DialogWindow {
    build: Builder,
    key: String,
    settings: Settings,
    scroll: bool,
    remember: bool,
    focus: FocusHandle,
    scroll_handle: ScrollHandle,
    last: Option<Bounds<Pixels>>,
    save_seq: u64,
}

impl DialogWindow {
    fn new(build: Builder, spec: Spec, window: &mut Window, cx: &mut Context<Self>) -> DialogWindow {
        cx.observe_window_bounds(window, |this, window, cx| this.moved(window, cx)).detach();
        // closing the window (or the program) must not lose a size or place changed a moment before
        cx.on_release(|this, _| this.persist()).detach();
        cx.on_app_quit(|this, _| {
            this.persist();
            async {}
        })
        .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        DialogWindow { build, key: spec.key, settings: spec.settings, scroll: spec.scroll, remember: spec.remember, focus, scroll_handle: ScrollHandle::new(), last: None, save_seq: 0 }
    }

    /// The window was moved or resized: save its place once it stops changing.
    fn moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.remember {
            return;
        }
        // the size and place to come back to: for a maximized window, the ones it had before
        self.last = Some(window.window_bounds().get_bounds());
        self.save_seq += 1;
        let seq = self.save_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(700)).await;
            let _ = this.update(cx, |this, _| {
                if this.save_seq == seq {
                    this.persist();
                }
            });
        })
        .detach();
    }

    fn persist(&self) {
        let Some(b) = self.last else { return };
        let (x, y, w, h): (f32, f32, f32, f32) = (b.origin.x.into(), b.origin.y.into(), b.size.width.into(), b.size.height.into());
        let mut all = self.settings.get("dialog_bounds", &json!({})).as_object().cloned().unwrap_or_default();
        all.insert(self.key.clone(), json!([x.round(), y.round(), w.round(), h.round()]));
        let _ = self.settings.set("dialog_bounds", Value::Object(all));
    }
}

impl Render for DialogWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx).clone();
        // read at each paint: a font changed in Options shows at once in every open dialog
        let (font_px, family) = chosen_font(&self.settings);
        let Parts { body, footer } = (self.build)(window, cx);
        let body = if self.scroll {
            div()
                .relative()
                .flex_1()
                .min_h(px(0.0))
                .child(div().id("dialog-body").size_full().overflow_y_scroll().track_scroll(&self.scroll_handle).p(px(16.0)).pr(px(26.0)).child(body))
                .child(div().absolute().top_0().bottom_0().right_0().w(Scrollbar::width()).child(Scrollbar::vertical(&self.scroll_handle).mode(ScrollbarMode::Always)))
        } else {
            div().flex_1().min_h(px(0.0)).p(px(16.0)).child(body)
        };
        div()
            .id("dialog-window")
            .key_context("DialogWindow")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_this, ev: &KeyDownEvent, window, _cx| {
                if ev.keystroke.key == "escape" {
                    window.remove_window();
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.text)
            .text_size(px(font_px))
            .when_some(family, |d, family| d.font_family(family))
            .child(body)
            .children(footer.map(|f| div().flex_none().px(px(16.0)).py(px(12.0)).flex().flex_row().justify_end().border_t_1().border_color(t.panel2).child(f)))
    }
}

impl RootView {
    /// A dialog window's settings for this app: its look, the saved place and the main window to centre over.
    pub(crate) fn dialog_spec(&self, key: &str, title: impl Into<String>, size: (f32, f32), min: (f32, f32)) -> Spec {
        let settings = self.app.controller.deps().settings.clone();
        Spec { key: key.to_string(), title: title.into(), size, min, reuse: Reuse::Focus, scroll: true, remember: true, settings, parent: self.win_bounds }
    }
}

/// The font size and family chosen in Options; no family means the one the program's own look uses.
pub(crate) fn chosen_font(settings: &Settings) -> (f32, Option<String>) {
    let size = settings.get_int("app_font_size", 14).clamp(8, 28) as f32;
    let family = Some(settings.get_str("app_font_family", "")).filter(|f| !f.is_empty() && st_theme::valid_font_family(f));
    (size, family)
}

/// A row of buttons for the footer.
pub(crate) fn buttons(items: Vec<AnyElement>) -> AnyElement {
    div().flex().flex_row().gap_2().children(items).into_any_element()
}

#[cfg(test)]
include!("dialogwin.tests.rs");
