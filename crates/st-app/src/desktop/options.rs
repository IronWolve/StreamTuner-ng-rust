//! The Options dialog (plan 4.14): five tabs, live-apply, one Close button.

use super::prefs::WALLPAPERS;
use super::RootView;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::IndexPath;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::Disableable as _;
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::{json, Value};
use st_store::secrets::Protection;
use st_theme::Theme;
use st_ui::{tokens, Tokens};
use std::rc::Rc;

mod data;
mod general;
mod plugins;
mod themes;

const TABS: [&str; 5] = ["Plugins", "Themes", "General", "Tray", "Cache & Data"];
/// The index of "Themes" in `TABS`.
const THEMES_TAB: usize = 1;
/// The index of "Cache & Data" in `TABS`.
const DATA_TAB: usize = 4;

const TRAY_ICONS: [(&str, &str, &str); 6] = [("note", "\u{1f3b5}", "Music note"), ("notes", "\u{1f3b6}", "Music notes"), ("speaker", "\u{1f50a}", "Speaker"), ("radio", "\u{1f4fb}", "Radio"), ("headphones", "\u{1f3a7}", "Headphones"), ("antenna", "\u{1f4e1}", "Broadcast")];

/// Normalize, sort and deduplicate installed system font names deterministically.
fn normalize_fonts(mut fonts: Vec<String>) -> Vec<String> {
    fonts.retain(|f| !f.starts_with('.') && st_theme::valid_font_family(f));
    fonts.sort_by_cached_key(|f| (f.to_lowercase(), f.clone()));
    fonts.dedup();
    fonts
}

/// Tracks live preview and last committed value for a discrete Options slider so mouse-move pixels
/// without an integer change do nothing and persistence runs only on release when the value changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SliderTrack {
    preview: i64,
    committed: i64,
    min: i64,
    max: i64,
}

impl SliderTrack {
    fn new(initial: i64, min: i64, max: i64) -> Self {
        let v = initial.clamp(min, max);
        Self { preview: v, committed: v, min, max }
    }

    fn snap(&self, value: f32) -> i64 {
        (value.round() as i64).clamp(self.min, self.max)
    }

    /// Returns `true` when the snapped integer preview changed.
    fn on_change(&mut self, value: f32) -> bool {
        let n = self.snap(value);
        if n == self.preview {
            return false;
        }
        self.preview = n;
        true
    }

    /// Returns `Some(n)` when the released value differs from the last committed value.
    fn on_release(&mut self, value: f32) -> Option<i64> {
        let n = self.snap(value);
        self.preview = n;
        if n == self.committed {
            return None;
        }
        self.committed = n;
        Some(n)
    }

    /// Resync from external settings change (for example, a backup import).
    fn sync(&mut self, value: i64) {
        let v = value.clamp(self.min, self.max);
        self.preview = v;
        self.committed = v;
    }
}

#[derive(Debug, PartialEq, Eq)]
enum KeySaveOutcome {
    Saved,
    SessionOnly(String),
    Failed(String),
}

fn save_key_outcome(protection: Protection, res: st_store::Result<()>) -> KeySaveOutcome {
    match res {
        Ok(()) => KeySaveOutcome::Saved,
        Err(_) if protection == Protection::Unsupported => KeySaveOutcome::SessionOnly(
            "Listen key is active for this session; this drive cannot keep credentials private on disk.".into(),
        ),
        Err(_) => KeySaveOutcome::Failed("Listen key could not be saved. Reopen Options to try again.".into()),
    }
}

pub struct OptionsView {
    root: Entity<RootView>,
    settings: st_store::settings::Settings,
    /// The services of the Plugins tab, by title; the set does not change while the program runs.
    plugins: Rc<Vec<(String, st_host::ProviderMeta)>>,
    tab: usize,
    key: Entity<InputState>,
    key_shown: bool,
    key_dirty: bool,
    /// Set once Close attempts to save so `on_release` does not immediately retry a failing write.
    key_close_tried: bool,
    key_msg: String,
    /// The installed fonts, in a list that narrows as a name is typed; populated lazily when Themes opens.
    font: Entity<SelectState<SearchableVec<String>>>,
    fonts_loaded: bool,
    dim: Entity<SliderState>,
    threads: Entity<SliderState>,
    buffer: Entity<SliderState>,
    dim_track: SliderTrack,
    threads_track: SliderTrack,
    buffer_track: SliderTrack,
    data_rev_seen: u64,
    /// One per tab, so a tab scrolled down does not move the others.
    scroll: [ScrollHandle; TABS.len()],
    /// What the Cache & Data tab shows: measured off the UI thread when the tab opens and after a clear or an import, never
    /// while painting. `None` until the first measurement is back.
    usage: Option<Usage>,
    usage_seq: u64,
}

/// The sizes the Cache & Data tab reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Usage {
    /// Bytes of the files directly in `cache/`.
    cache: u64,
    /// Bytes of the files directly in `icons/`.
    icons: u64,
    /// Bytes of everything under the data folder.
    total: u64,
    /// Station-cache files (`cache/*.json`).
    files: usize,
}

/// Measure the data folder: one directory listing each of `cache/` and `icons/` and a walk of the whole folder.
fn measure(data_dir: &std::path::Path) -> Usage {
    fn files_in(p: &std::path::Path) -> Vec<std::fs::DirEntry> {
        std::fs::read_dir(p).map(|rd| rd.filter_map(Result::ok).collect()).unwrap_or_default()
    }
    fn file_bytes(entries: &[std::fs::DirEntry]) -> u64 {
        entries.iter().filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).sum()
    }
    let cache = files_in(&data_dir.join("cache"));
    Usage {
        cache: file_bytes(&cache),
        icons: file_bytes(&files_in(&data_dir.join("icons"))),
        total: dir_total(data_dir),
        files: cache.iter().filter(|e| e.path().extension().is_some_and(|x| x == "json")).count(),
    }
}

fn usage_text(u: Option<Usage>) -> String {
    match u {
        Some(u) => format!("Station cache: {}  ({} files)\nIcon cache: {}\nTotal: {}", mb(u.cache), u.files, mb(u.icons), mb(u.total)),
        None => "Measuring\u{2026}".to_string(),
    }
}

/// The tallest a dropdown list may be: most of the window, so long lists (themes, fonts) show many entries at once.
pub(super) fn list_max(window: &Window) -> f32 {
    let h: f32 = window.viewport_size().height.into();
    (h - 140.0).clamp(380.0, 900.0)
}

fn heading(text: &str) -> Div {
    div().font_weight(FontWeight::BOLD).mt_2().child(text.to_string())
}

fn hint(t: &Tokens, text: &str) -> Div {
    div().text_color(t.dim).text_size(px(13.0)).child(text.to_string())
}

fn mb(n: u64) -> String {
    format!("{:.1} MB", n as f64 / 1_048_576.0)
}

/// What the status dot says when the mouse rests on it.
fn health_tip(health: &st_host::Health) -> String {
    let reason = if health.auto_disabled { "Switched off after repeated errors; Reload (F5) on this service switches it back on. " } else { "" };
    // a service that was never asked is grey, like one switched off
    let status = health.status.unwrap_or(st_core::Status::Disabled);
    let message = if health.message.is_empty() { String::new() } else { format!(" \u{2014} {}", health.message) };
    let grey = if status == st_core::Status::Disabled && !health.auto_disabled { "\nGrey = not asked yet since the app started (or switched off)." } else { "" };
    format!("{reason}Last result: {}{message}{grey}\nView Log shows the details.", status.as_str())
}

/// A tooltip that wraps its text, so a long one stays inside a narrow window.
fn wrapped_tip(text: impl Into<SharedString>, window: &mut Window, cx: &mut App) -> AnyView {
    let text: SharedString = text.into();
    Tooltip::element(move |_w, _cx| div().max_w(px(340.0)).child(text.clone())).build(window, cx)
}

/// The file a theme export writes: the chosen one, with `.json` added to a name that lacks it.
fn export_path(path: std::path::PathBuf) -> std::path::PathBuf {
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) { path } else { st_store::files::append_extension(path, "json") }
}

fn theme_label(t: &Theme) -> String {
    match (&t.group, &t.name) {
        (Some(g), Some(n)) => format!("{g} \u{b7} {n}"),
        _ if t.builtin => t.label.clone(),
        _ => format!("{}  (custom)", t.label),
    }
}

impl OptionsView {
    /// `settings` and `root_host` are passed in because the root view is being updated while this is built and cannot be read.
    pub fn new(root: Entity<RootView>, settings: st_store::settings::Settings, root_host: std::sync::Arc<st_host::PluginHost>, window: &mut Window, cx: &mut Context<Self>) -> OptionsView {
        let shown = false;
        let key = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("your DI.FM / AudioAddict listen key"));
        let current = settings.get_str("audioaddict_listen_key", "");
        key.update(cx, |k, cx| k.set_value(current, window, cx));
        cx.subscribe(&key, |this, _k, ev: &InputEvent, cx| match ev {
            InputEvent::Change => {
                this.key_dirty = true;
                this.key_close_tried = false;
            }
            InputEvent::PressEnter { .. } | InputEvent::Blur => this.save_key(cx),
            _ => {}
        })
        .detach();
        // font list is populated lazily when Themes opens and cached on RootView across opens
        let font = cx.new(|cx| SelectState::new(SearchableVec::new(Vec::new()), None, window, cx).searchable(true));
        cx.subscribe(&font, |this, _s, ev: &SelectEvent<SearchableVec<String>>, cx| {
            let SelectEvent::Confirm(Some(name)) = ev else { return };
            let name = name.clone();
            this.root.update(cx, |r, cx| {
                r.put("app_font_family", Value::String(name));
                r.reapply_appearance(cx);
            });
            cx.notify();
        })
        .detach();
        let ((dim, dim_track), (threads, threads_track), (buffer, buffer_track)) = Self::sliders(&settings, cx);
        Self::watch_jobs(cx);
        let host = root_host;
        let mut plugins: Vec<(String, st_host::ProviderMeta)> = host.ids().into_iter().filter(|i| i != "bookmarks" && i != "local").filter_map(|id| host.meta(&id).filter(|m| !m.test_only).map(|m| (id, m))).collect();
        plugins.sort_by_cached_key(|(_, m)| m.title.to_lowercase());
        let weak = cx.weak_entity();
        super::dialogwin::register_flusher(
            window.window_handle().window_id(),
            Box::new(move |cx| {
                let _ = weak.update(cx, |this, cx| this.flush_key(cx));
            }),
            cx,
        );
        // the listen key is saved when the window goes, however it is closed
        cx.on_release(|this, cx| this.flush_key(cx)).detach();
        OptionsView {
            root,
            settings,
            plugins: Rc::new(plugins),
            tab: 0,
            key,
            key_shown: shown,
            key_dirty: false,
            key_close_tried: false,
            key_msg: String::new(),
            font,
            fonts_loaded: false,
            dim,
            threads,
            buffer,
            dim_track,
            threads_track,
            buffer_track,
            data_rev_seen: u64::MAX,
            scroll: Default::default(),
            usage: None,
            usage_seq: 0,
        }
    }

    /// Populate the font picker once per Options window, reusing `RootView::cached_fonts` across opens.
    fn ensure_fonts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.fonts_loaded {
            return;
        }
        let fonts = if let Some(cached) = self.root.read(cx).cached_fonts.clone() {
            cached
        } else {
            let normalized = normalize_fonts(cx.text_system().all_font_names());
            let stored = normalized.clone();
            self.root.update(cx, |r, _| r.cached_fonts = Some(stored));
            normalized
        };
        let family = self.settings.get_str("app_font_family", "");
        let chosen = fonts.iter().position(|f| *f == family).map(|i| IndexPath::default().row(i));
        self.font.update(cx, |state, cx| {
            state.set_items(SearchableVec::new(fonts), window, cx);
            state.set_selected_index(chosen, window, cx);
        });
        self.fonts_loaded = true;
    }

    /// Resync stateful sliders and font selection when a backup import updates `settings`.
    fn sync_from_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rev = self.root.read(cx).app.controller.data_rev;
        if rev == self.data_rev_seen {
            return;
        }
        self.data_rev_seen = rev;
        let dim_v = self.settings.get_int("wallpaper_dim", 35).clamp(0, 90);
        let thr_v = self.settings.get_int("io_threads", 4).clamp(4, 20);
        let buf_v = self.settings.get_int("stream_preroll_secs", st_player::DEFAULT_BUFFER_SECS as i64).clamp(0, st_player::MAX_BUFFER_SECS as i64);
        self.dim_track.sync(dim_v);
        self.threads_track.sync(thr_v);
        self.buffer_track.sync(buf_v);
        self.dim.update(cx, |s, cx| s.set_value(dim_v as f32, window, cx));
        self.threads.update(cx, |s, cx| s.set_value(thr_v as f32, window, cx));
        self.buffer.update(cx, |s, cx| s.set_value(buf_v as f32, window, cx));
        if self.fonts_loaded {
            let family = self.settings.get_str("app_font_family", "");
            self.font.update(cx, |f, cx| {
                if family.is_empty() {
                    f.set_selected_index(None, window, cx);
                } else {
                    f.set_selected_value(&family, window, cx);
                }
            });
        }
    }

    /// The Dim, icon thread and stream buffer sliders.
    fn sliders(settings: &st_store::settings::Settings, cx: &mut Context<Self>) -> ((Entity<SliderState>, SliderTrack), (Entity<SliderState>, SliderTrack), (Entity<SliderState>, SliderTrack)) {
        let dim_init = settings.get_int("wallpaper_dim", 35).clamp(0, 90);
        let thr_init = settings.get_int("io_threads", 4).clamp(4, 20);
        let buf_init = settings.get_int("stream_preroll_secs", st_player::DEFAULT_BUFFER_SECS as i64).clamp(0, st_player::MAX_BUFFER_SECS as i64);
        let dim_track = SliderTrack::new(dim_init, 0, 90);
        let threads_track = SliderTrack::new(thr_init, 4, 20);
        let buffer_track = SliderTrack::new(buf_init, 0, st_player::MAX_BUFFER_SECS as i64);
        let dim = cx.new(|_| SliderState::new().min(0.0).max(90.0).step(1.0).default_value(dim_init as f32));
        cx.subscribe(&dim, |this, _s, ev: &SliderEvent, cx| match ev {
            SliderEvent::Change(v) => {
                if this.dim_track.on_change(v.start()) {
                    cx.notify();
                }
            }
            SliderEvent::Release(v) => {
                if let Some(n) = this.dim_track.on_release(v.start()) {
                    this.root.update(cx, |r, cx| {
                        r.put("wallpaper_dim", json!(n));
                        cx.notify();
                    });
                    cx.notify();
                }
            }
        })
        .detach();
        let threads = cx.new(|_| SliderState::new().min(4.0).max(20.0).step(1.0).default_value(thr_init as f32));
        cx.subscribe(&threads, |this, _s, ev: &SliderEvent, cx| match ev {
            SliderEvent::Change(v) => {
                if this.threads_track.on_change(v.start()) {
                    cx.notify();
                }
            }
            SliderEvent::Release(v) => {
                if let Some(n) = this.threads_track.on_release(v.start()) {
                    this.root.update(cx, |r, _| {
                        r.put("io_threads", json!(n));
                        r.app.controller.set_io_threads(n as usize);
                        r.icons.set_threads(n as usize);
                    });
                    cx.notify();
                }
            }
        })
        .detach();
        let buffer = cx.new(|_| SliderState::new().min(0.0).max(st_player::MAX_BUFFER_SECS as f32).step(1.0).default_value(buf_init as f32));
        cx.subscribe(&buffer, |this, _s, ev: &SliderEvent, cx| match ev {
            SliderEvent::Change(v) => {
                if this.buffer_track.on_change(v.start()) {
                    cx.notify();
                }
            }
            SliderEvent::Release(v) => {
                if let Some(n) = this.buffer_track.on_release(v.start()) {
                    this.root.update(cx, |r, _| r.app.controller.set_buffer_secs(n as u32));
                    cx.notify();
                }
            }
        })
        .detach();
        ((dim, dim_track), (threads, threads_track), (buffer, buffer_track))
    }

    fn watch_jobs(cx: &mut Context<Self>) {
        // an import, export or cache clear runs in the background and finishes after the click: redraw this window when
        // the busy state, result line or data revision changes, so it never keeps showing stale controls or messages
        cx.spawn(async move |this, cx| {
            let mut seen = (false, String::new(), 0u64);
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
                let Ok(now) = this.update(cx, |t, cx| {
                    let r = t.root.read(cx);
                    (r.app.controller.data_busy || r.app.controller.cache_clearing || r.icons_clearing, r.app.controller.data_msg.clone(), r.app.controller.data_rev)
                }) else {
                    break;
                };
                if now != seen {
                    // a quick job may start and end between two looks: a new result line or revision counts as an end too
                    let finished = !now.0 && (seen.0 || seen.1 != now.1 || seen.2 != now.2);
                    seen = now;
                    let updated = this.update(cx, |t, cx| {
                        // an import or cache clear changes what is on disk
                        if finished && t.tab == DATA_TAB {
                            t.refresh_usage(cx);
                        }
                        cx.notify();
                    });
                    if updated.is_err() {
                        break;
                    }
                }
            }
        })
        .detach();
    }

    /// Measure the data folder on a background thread and show the result when it is back. A newer request supersedes an
    /// older one that is still running.
    fn refresh_usage(&mut self, cx: &mut Context<Self>) {
        let data_dir = self.root.read(cx).app.themes_dir.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        self.usage_seq += 1;
        let seq = self.usage_seq;
        cx.spawn(async move |this, cx| {
            let usage = cx.background_executor().spawn(async move { measure(&data_dir) }).await;
            let _ = this.update(cx, |t, cx| {
                if t.usage_seq == seq {
                    t.usage = Some(usage);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Save a changed listen key without touching `RootView` (safe during shutdown flush and `on_release`).
    fn flush_key(&mut self, cx: &mut App) {
        if !self.key_dirty || self.key_close_tried {
            return;
        }
        self.key_dirty = false;
        let text = self.key.read(cx).value().trim().to_string();
        let _ = self.settings.set("audioaddict_listen_key", Value::String(text));
    }

    /// Saved on Enter, on losing focus and when the dialog closes; the value is stripped.
    pub fn save_key(&mut self, cx: &mut Context<Self>) {
        let _ = self.commit_key(false, cx);
    }

    /// Save on clicking Close: on a real I/O failure, surface it on the main window's status bar
    /// and suppress a duplicate write from `on_release`.
    pub(crate) fn save_key_on_close(&mut self, cx: &mut Context<Self>) {
        if let Some(err) = self.commit_key(true, cx) {
            self.root.update(cx, |r, cx| {
                r.app.controller.set_status(&format!("\u{26a0} {err}"), true, None);
                cx.notify();
            });
        }
    }

    fn commit_key(&mut self, closing: bool, cx: &mut Context<Self>) -> Option<String> {
        if !self.key_dirty {
            return None;
        }
        self.key_dirty = false;
        if closing {
            self.key_close_tried = true;
        }
        let text = self.key.read(cx).value().trim().to_string();
        self.key_msg = "Saving listen key\u{2026}".into();
        let protection = self.settings.secrets_protection();
        let res = self.settings.set("audioaddict_listen_key", Value::String(text));
        let failed = match save_key_outcome(protection, res) {
            KeySaveOutcome::Saved => {
                self.key_msg.clear();
                None
            }
            KeySaveOutcome::SessionOnly(msg) => {
                self.key_msg = msg;
                None
            }
            KeySaveOutcome::Failed(msg) => {
                if !closing {
                    self.key_dirty = true;
                }
                self.key_msg = msg.clone();
                Some(msg)
            }
        };
        cx.notify();
        failed
    }

    fn setting_bool(&self, k: &str, d: bool, cx: &App) -> bool {
        self.root.read(cx).app.controller.deps().settings.get_bool(k, d)
    }

    fn flip(&mut self, k: &'static str, d: bool, cx: &mut Context<Self>) {
        let on = !self.setting_bool(k, d, cx);
        self.root.update(cx, |r, cx| {
            r.put(k, Value::Bool(on));
            if k == "wallpaper_enabled" {
                r.reapply_appearance(cx);
            }
            cx.notify();
        });
        cx.notify();
    }

    fn check(&self, id: &'static str, label: &str, key: &'static str, default: bool, cx: &mut Context<Self>) -> Checkbox {
        Checkbox::new(id).label(label.to_string()).checked(self.setting_bool(key, default, cx)).on_click(cx.listener(move |this, _on: &bool, _w, cx| this.flip(key, default, cx)))
    }
}

fn dir_total(p: &std::path::Path) -> u64 {
    let mut total = 0;
    if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.filter_map(Result::ok) {
            if let Ok(m) = e.metadata() {
                if m.is_dir() {
                    total += dir_total(&e.path());
                } else if m.is_file() {
                    total += m.len();
                }
            }
        }
    }
    total
}

impl Render for OptionsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_from_settings(window, cx);
        if self.tab == THEMES_TAB && !self.fonts_loaded {
            self.ensure_fonts(window, cx);
        }
        self.root.read(cx).options_drawn.set(true);
        let t = tokens(cx).clone();
        let scroll = self.scroll[self.tab].clone();
        let body = match self.tab {
            0 => self.plugins_tab(&t, cx),
            1 => self.themes_tab(&t, cx),
            2 => self.general_tab(&t, cx),
            3 => self.tray_tab(&t, cx),
            _ => self.data_tab(&t, cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div().flex_none().child(
                    TabBar::new("opt-tabs")
                        .underline()
                        .selected_index(self.tab)
                        .on_click(cx.listener(|this, ix: &usize, window, cx| {
                            this.tab = *ix;
                            if this.tab == THEMES_TAB {
                                this.ensure_fonts(window, cx);
                            }
                            // opening the tab measures the folder once; the paint only shows the last result
                            if this.tab == DATA_TAB {
                                this.refresh_usage(cx);
                            }
                            cx.notify();
                        }))
                        .children(TABS.iter().map(|l| Tab::new().label(*l))),
                ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .relative()
                    .child(div().id(("opt-scroll", self.tab)).size_full().overflow_y_scroll().track_scroll(&scroll).pr_4().child(body))
                    .child(div().absolute().top_0().bottom_0().right_0().w(Scrollbar::width()).child(Scrollbar::vertical(&scroll).mode(ScrollbarMode::Always))),
            )
    }
}

#[cfg(test)]
include!("options.tests.rs");
