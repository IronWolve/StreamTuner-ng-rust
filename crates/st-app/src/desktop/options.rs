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
/// The index of "Cache & Data" in `TABS`.
const DATA_TAB: usize = 4;

const TRAY_ICONS: [(&str, &str, &str); 6] = [("note", "\u{1f3b5}", "Music note"), ("notes", "\u{1f3b6}", "Music notes"), ("speaker", "\u{1f50a}", "Speaker"), ("radio", "\u{1f4fb}", "Radio"), ("headphones", "\u{1f3a7}", "Headphones"), ("antenna", "\u{1f4e1}", "Broadcast")];

pub struct OptionsView {
    root: Entity<RootView>,
    /// The services of the Plugins tab, by title; the set does not change while the program runs.
    plugins: Rc<Vec<(String, st_host::ProviderMeta)>>,
    tab: usize,
    key: Entity<InputState>,
    key_shown: bool,
    key_dirty: bool,
    key_msg: String,
    /// The installed fonts, in a list that narrows as a name is typed.
    font: Entity<SelectState<SearchableVec<String>>>,
    dim: Entity<SliderState>,
    threads: Entity<SliderState>,
    buffer: Entity<SliderState>,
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
            InputEvent::Change => this.key_dirty = true,
            InputEvent::PressEnter { .. } | InputEvent::Blur => this.save_key(cx),
            _ => {}
        })
        .detach();
        let mut fonts: Vec<String> = cx.text_system().all_font_names();
        fonts.retain(|f| !f.starts_with('.') && st_theme::valid_font_family(f));
        fonts.sort_by_key(|f| f.to_lowercase());
        fonts.dedup();
        let family = settings.get_str("app_font_family", "");
        let chosen = fonts.iter().position(|f| *f == family).map(|i| IndexPath::default().row(i));
        let font = cx.new(|cx| SelectState::new(SearchableVec::new(fonts), chosen, window, cx).searchable(true));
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
        let (dim, threads, buffer) = Self::sliders(&settings, cx);
        Self::watch_jobs(cx);
        let host = root_host;
        let mut plugins: Vec<(String, st_host::ProviderMeta)> = host.ids().into_iter().filter(|i| i != "bookmarks" && i != "local").filter_map(|id| host.meta(&id).filter(|m| !m.test_only).map(|m| (id, m))).collect();
        plugins.sort_by_cached_key(|(_, m)| m.title.to_lowercase());
        // the listen key is saved when the window goes, however it is closed
        cx.on_release(|this, cx| this.flush_key(cx)).detach();
        OptionsView { root, plugins: Rc::new(plugins), tab: 0, key, key_shown: shown, key_dirty: false, key_msg: String::new(), font, dim, threads, buffer, scroll: Default::default(), usage: None, usage_seq: 0 }
    }

    /// The Dim, icon thread and stream buffer sliders.
    fn sliders(settings: &st_store::settings::Settings, cx: &mut Context<Self>) -> (Entity<SliderState>, Entity<SliderState>, Entity<SliderState>) {
        let (dim_v, thr_v) = (settings.get_int("wallpaper_dim", 35) as f32, settings.get_int("io_threads", 4).clamp(4, 20) as f32);
        let dim = cx.new(|_| SliderState::new().min(0.0).max(90.0).step(1.0).default_value(dim_v));
        cx.subscribe(&dim, |this, _s, ev: &SliderEvent, cx| {
            if let SliderEvent::Change(v) = ev {
                let n = v.start().round() as i64;
                this.root.update(cx, |r, cx| {
                    r.put("wallpaper_dim", json!(n));
                    cx.notify();
                });
            }
        })
        .detach();
        let threads = cx.new(|_| SliderState::new().min(4.0).max(20.0).step(1.0).default_value(thr_v));
        cx.subscribe(&threads, |this, _s, ev: &SliderEvent, cx| {
            if let SliderEvent::Change(v) = ev {
                let n = v.start().round() as i64;
                this.root.update(cx, |r, _| {
                    r.put("io_threads", json!(n));
                    r.app.controller.set_io_threads(n as usize);
                    r.icons.set_threads(n as usize);
                });
                cx.notify();
            }
        })
        .detach();
        let buf_v = settings.get_int("stream_preroll_secs", st_player::DEFAULT_BUFFER_SECS as i64).clamp(0, st_player::MAX_BUFFER_SECS as i64) as f32;
        let buffer = cx.new(|_| SliderState::new().min(0.0).max(st_player::MAX_BUFFER_SECS as f32).step(1.0).default_value(buf_v));
        cx.subscribe(&buffer, |this, _s, ev: &SliderEvent, cx| {
            if let SliderEvent::Change(v) = ev {
                let n = v.start().round() as u32;
                this.root.update(cx, |r, _| r.app.controller.set_buffer_secs(n));
                cx.notify();
            }
        })
        .detach();
        (dim, threads, buffer)
    }

    fn watch_jobs(cx: &mut Context<Self>) {
        // an import or export runs in the background and finishes after the click: redraw this window when the busy
        // state or the result line changes, so it never keeps showing "Reading..." with greyed buttons
        cx.spawn(async move |this, cx| {
            let mut seen = (false, String::new());
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
                let Ok(now) = this.update(cx, |t, cx| {
                    let r = t.root.read(cx);
                    (r.app.controller.data_busy || r.app.controller.cache_clearing, r.app.controller.data_msg.clone())
                }) else {
                    break;
                };
                if now != seen {
                    // a quick job may start and end between two looks: a new result line counts as an end too
                    let finished = !now.0 && (seen.0 || seen.1 != now.1);
                    seen = now;
                    let updated = this.update(cx, |t, cx| {
                        // an import changes what is on disk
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

    /// Save a changed listen key without a view context (the window is closing).
    fn flush_key(&mut self, cx: &mut App) {
        if !self.key_dirty {
            return;
        }
        let text = self.key.read(cx).value().trim().to_string();
        let _ = self.root.update(cx, |r, _| r.app.controller.deps().settings.set("audioaddict_listen_key", Value::String(text)));
    }

    /// Saved on Enter, on losing focus and when the dialog closes; the value is stripped.
    pub fn save_key(&mut self, cx: &mut Context<Self>) {
        if !self.key_dirty {
            return;
        }
        self.key_dirty = false;
        let text = self.key.read(cx).value().trim().to_string();
        self.key_msg = "Saving listen key\u{2026}".into();
        let res = self.root.update(cx, |r, _| r.app.controller.deps().settings.set("audioaddict_listen_key", Value::String(text)));
        self.key_msg = match res {
            Ok(()) => String::new(),
            Err(_) => {
                self.key_dirty = true;
                "Listen key could not be saved. Reopen Options to try again.".into()
            }
        };
        cx.notify();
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
        self.root.read(cx).options_drawn.set(true);
        let t = tokens(cx).clone();
        let scroll = self.scroll[self.tab].clone();
        // the card grows with the tab's contents; it scrolls only when the window is too short to show them all
        // (title bar, tab bar, footer and the card's top margin take about 215 px)
        let window_h: f32 = window.viewport_size().height.into();
        let body_max = (window_h - 150.0).max(160.0);
        let body = match self.tab {
            0 => self.plugins_tab(&t, cx),
            1 => self.themes_tab(&t, cx),
            2 => self.general_tab(&t, cx),
            3 => self.tray_tab(&t, cx),
            _ => self.data_tab(&t, cx),
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(TabBar::new("opt-tabs").underline().selected_index(self.tab).on_click(cx.listener(|this, ix: &usize, _w, cx| {
                this.tab = *ix;
                // opening the tab measures the folder once; the paint only shows the last result
                if this.tab == DATA_TAB {
                    this.refresh_usage(cx);
                }
                cx.notify();
            })).children(TABS.iter().map(|l| Tab::new().label(*l))))
            .child(
                div()
                    .relative()
                    .child(div().id(("opt-scroll", self.tab)).max_h(px(body_max)).overflow_y_scroll().track_scroll(&scroll).pr_4().child(body))
                    .child(div().absolute().top_0().bottom_0().right_0().w(Scrollbar::width()).child(Scrollbar::vertical(&scroll).mode(ScrollbarMode::Always))),
            )
    }
}

#[cfg(test)]
include!("options.tests.rs");
