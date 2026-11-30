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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    flushers: HashMap<WindowId, Vec<Box<dyn FnMut(&mut App)>>>,
    replace_flushers: HashMap<WindowId, Vec<Box<dyn FnMut(&mut App)>>>,
    close_watch: Option<Subscription>,
}

impl Global for Registry {}

fn ensure_close_watch(cx: &mut App) {
    let needs = cx.try_global::<Registry>().is_none_or(|r| r.close_watch.is_none());
    if needs {
        let sub = cx.on_window_closed(|cx, id| unregister_window(id, cx));
        cx.default_global::<Registry>().close_watch = Some(sub);
    }
}

fn unregister_window(id: WindowId, cx: &mut App) {
    if !cx.has_global::<Registry>() {
        return;
    }
    let reg = cx.global_mut::<Registry>();
    reg.ids.remove(&id);
    reg.flushers.remove(&id);
    reg.replace_flushers.remove(&id);
    reg.open.retain(|_, h| h.window_id() != id);
}

/// Register a flusher run synchronously when the app begins shutting down or when this dialog is replaced.
/// Callbacks registered here must not read or update `RootView`, which is already leased during close.
pub(crate) fn register_flusher(id: WindowId, flusher: Box<dyn FnMut(&mut App)>, cx: &mut App) {
    ensure_close_watch(cx);
    cx.default_global::<Registry>().flushers.entry(id).or_default().push(flusher);
}

/// Register a flusher run synchronously right before `Reuse::Replace` destroys this dialog window
/// (when `RootView` is not leased). Not invoked during app shutdown.
pub(crate) fn register_replace_flusher(id: WindowId, flusher: Box<dyn FnMut(&mut App)>, cx: &mut App) {
    ensure_close_watch(cx);
    cx.default_global::<Registry>().replace_flushers.entry(id).or_default().push(flusher);
}

fn run_flushers(mut list: Vec<Box<dyn FnMut(&mut App)>>, cx: &mut App) -> Vec<Box<dyn FnMut(&mut App)>> {
    for flusher in &mut list {
        flusher(cx);
    }
    list
}

/// Flush pending dialog writes (window bounds, unsaved Options credentials) synchronously before shutdown
/// checks `unsaved_work()` or stops the file writer.
pub(crate) fn flush_all(cx: &mut App) {
    if !cx.has_global::<Registry>() {
        return;
    }
    let entries = std::mem::take(&mut cx.global_mut::<Registry>().flushers);
    let mut kept = HashMap::new();
    for (id, list) in entries {
        let list = run_flushers(list, cx);
        kept.insert(id, list);
    }
    if cx.has_global::<Registry>() {
        let reg = cx.global_mut::<Registry>();
        for (id, mut list) in kept {
            if reg.ids.contains(&id) {
                if let Some(newer) = reg.flushers.remove(&id) {
                    list.extend(newer);
                }
                reg.flushers.insert(id, list);
            }
        }
    }
}

fn flush_window_for_replace(id: WindowId, cx: &mut App) {
    if !cx.has_global::<Registry>() {
        return;
    }
    let (persist_list, replace_list) = {
        let reg = cx.global_mut::<Registry>();
        (reg.flushers.remove(&id), reg.replace_flushers.remove(&id))
    };
    if let Some(list) = persist_list {
        let _ = run_flushers(list, cx);
    }
    if let Some(list) = replace_list {
        let _ = run_flushers(list, cx);
    }
}

fn displays(cx: &App) -> Vec<Bounds<Pixels>> {
    cx.displays().into_iter().map(|d| d.bounds()).collect()
}

fn bounds_valid(x: f32, y: f32, w: f32, h: f32) -> bool {
    x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.0 && w <= 20_000.0 && h > 0.0 && h <= 20_000.0
}

fn saved_bounds(spec: &Spec) -> Option<[f32; 4]> {
    let all = spec.settings.get("dialog_bounds", &json!({}));
    let a = all.get(&spec.key)?.as_array()?;
    if a.len() != 4 {
        return None;
    }
    let mut v = [0.0f32; 4];
    for (slot, item) in v.iter_mut().zip(a.iter()) {
        *slot = item.as_f64()? as f32;
    }
    bounds_valid(v[0], v[1], v[2], v[3]).then_some(v)
}

/// The saved place when its title bar is still on a screen (clamped to fit that screen), else centred over the main window.
fn initial_bounds(spec: &Spec, cx: &App) -> Bounds<Pixels> {
    let screens = displays(cx);
    initial_bounds_on(spec, &screens)
}

fn initial_bounds_on(spec: &Spec, screens: &[Bounds<Pixels>]) -> Bounds<Pixels> {
    let centre = spec.parent.center();
    let screen = screens.iter().find(|d| d.contains(&centre)).or(screens.first()).copied().unwrap_or_else(|| Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1080.0))));
    if spec.remember {
        if let Some([x, y, w, h]) = saved_bounds(spec) {
            let title_bar = point(px(x + 40.0), px(y + 12.0));
            if let Some(d) = screens.iter().find(|d| d.contains(&title_bar)) {
                let (ox, oy): (f32, f32) = (d.origin.x.into(), d.origin.y.into());
                let (dw, dh): (f32, f32) = (d.size.width.into(), d.size.height.into());
                let max_w = (dw - 20.0).max(spec.min.0);
                let max_h = (dh - 60.0).max(spec.min.1);
                let w = w.clamp(spec.min.0, max_w);
                let h = h.clamp(spec.min.1, max_h);
                let x = x.clamp(ox, (ox + dw - w).max(ox));
                let y = y.clamp(oy, (oy + dh - h).max(oy));
                return Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
            }
        }
    }
    let (sw, sh): (f32, f32) = (screen.size.width.into(), screen.size.height.into());
    let (w, h) = (spec.size.0.min((sw - 60.0).max(spec.min.0)).max(spec.min.0), spec.size.1.min((sh - 100.0).max(spec.min.1)).max(spec.min.1));
    let (ox, oy): (f32, f32) = (screen.origin.x.into(), screen.origin.y.into());
    let (cx_, cy_): (f32, f32) = (centre.x.into(), centre.y.into());
    let x = (cx_ - w / 2.0).clamp(ox + 10.0, (ox + sw - w - 10.0).max(ox + 10.0));
    let y = (cy_ - h / 2.0).clamp(oy + 10.0, (oy + sh - h - 40.0).max(oy + 10.0));
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

fn window_options(spec: &Spec, bounds: Bounds<Pixels>) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions { title: Some(spec.title.clone().into()), appears_transparent: false, traffic_light_position: None }),
        focus: true,
        show: true,
        kind: WindowKind::Normal,
        is_resizable: true,
        is_minimizable: true,
        window_min_size: Some(size(px(spec.min.0), px(spec.min.1))),
        app_id: Some(st_core::identity::APP_ID.to_string()),
        ..WindowOptions::default()
    }
}

/// Open a dialog window. `init` runs inside the new window, so inputs and other things that belong to a window are
/// created there; it returns what the window shows. The window opens as soon as the update that asked for it is over:
/// its first frame is drawn at once, and the views it shows read the main view, which is still being updated.
pub(crate) fn open(cx: &mut App, spec: Spec, init: impl FnOnce(&mut Window, &mut App) -> Builder + 'static) {
    cx.defer(move |cx| open_now(cx, spec, init));
}

fn open_now(cx: &mut App, spec: Spec, init: impl FnOnce(&mut Window, &mut App) -> Builder + 'static) {
    ensure_close_watch(cx);
    if spec.reuse != Reuse::Many {
        let known = cx.try_global::<Registry>().and_then(|r| r.open.get(&spec.key).copied());
        if let Some(h) = known {
            let replace = spec.reuse == Reuse::Replace;
            if replace {
                flush_window_for_replace(h.window_id(), cx);
            }
            let alive = h.update(cx, |_, window, _| if replace { window.remove_window() } else { window.activate_window() }).is_ok();
            if !alive {
                unregister_window(h.window_id(), cx);
            }
            if alive && !replace {
                return;
            }
        }
    }
    let bounds = initial_bounds(&spec, cx);
    let opts = window_options(&spec, bounds);
    let key = spec.key.clone();
    let reuse = spec.reuse;
    let opened = gpui_kit::open_window(opts, cx, move |window, cx| {
        let build = init(window, cx);
        cx.new(|cx| DialogWindow::new(build, spec, window, cx))
    });
    if let Ok((handle, _)) = opened {
        let any: AnyWindowHandle = handle.into();
        let registry = cx.default_global::<Registry>();
        if reuse != Reuse::Many {
            registry.open.insert(key, any);
        }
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
    dirty: bool,
    _save_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl DialogWindow {
    fn new(build: Builder, spec: Spec, window: &mut Window, cx: &mut Context<Self>) -> DialogWindow {
        let window_id = window.window_handle().window_id();
        let bounds_sub = cx.observe_window_bounds(window, |this, window, cx| this.moved(window, cx));
        // closing the window (or the program) must not lose a size or place changed a moment before
        let quit_sub = cx.on_app_quit(|this, _| {
            this.persist();
            async {}
        });
        cx.on_release(move |this, cx| {
            this.persist();
            unregister_window(window_id, cx);
        })
        .detach();
        let weak = cx.weak_entity();
        register_flusher(
            window_id,
            Box::new(move |cx| {
                let _ = weak.update(cx, |this, _| this.persist());
            }),
            cx,
        );
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        DialogWindow {
            build,
            key: spec.key,
            settings: spec.settings,
            scroll: spec.scroll,
            remember: spec.remember,
            focus,
            scroll_handle: ScrollHandle::new(),
            last: None,
            dirty: false,
            _save_task: None,
            _subscriptions: vec![bounds_sub, quit_sub],
        }
    }

    /// The window was moved or resized: save its place once it stops changing.
    fn moved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.remember {
            return;
        }
        let WindowBounds::Windowed(bounds) = window.window_bounds() else {
            return;
        };
        if self.last == Some(bounds) {
            return;
        }
        self.last = Some(bounds);
        self.dirty = true;
        self._save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(700)).await;
            let _ = this.update(cx, |this, _| this.persist());
        }));
    }

    fn persist(&mut self) {
        if !self.dirty {
            return;
        }
        let Some(b) = self.last else { return };
        self.dirty = false;
        let (x, y, w, h): (f32, f32, f32, f32) = (b.origin.x.into(), b.origin.y.into(), b.size.width.into(), b.size.height.into());
        if !bounds_valid(x, y, w, h) {
            return;
        }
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
            div().flex_1().min_h(px(0.0)).overflow_hidden().p(px(16.0)).child(body)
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
