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
        let host = root_host;
        let mut plugins: Vec<(String, st_host::ProviderMeta)> = host.ids().into_iter().filter(|i| i != "bookmarks" && i != "local").filter_map(|id| host.meta(&id).filter(|m| !m.test_only).map(|m| (id, m))).collect();
        plugins.sort_by_cached_key(|(_, m)| m.title.to_lowercase());
        // the listen key is saved when the window goes, however it is closed
        cx.on_release(|this, cx| this.flush_key(cx)).detach();
        OptionsView { root, plugins: Rc::new(plugins), tab: 0, key, key_shown: shown, key_dirty: false, key_msg: String::new(), font, dim, threads, buffer, scroll: Default::default(), usage: None, usage_seq: 0 }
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

    // ------------------------------------------------------------- tabs

    fn plugins_tab(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let host = self.root.read(cx).app.controller.deps().host.clone();
        let settings = self.root.read(cx).app.controller.deps().settings.clone();
        let mut col = div().flex().flex_col().gap_2().child(heading("Channel plugins")).child(hint(t, "Checked = on \u{b7} icons = load per-station stream icons"));
        for fixed in ["bookmarks", "local"] {
            if let Some(m) = host.meta(fixed) {
                col = col.child(
                    div().flex().flex_col().child(Checkbox::new(SharedString::from(format!("fixed-{fixed}"))).label(m.title.clone()).checked(true).disabled(true).tooltip("Always on")).child(div().pl_6().text_color(t.dim).text_size(px(13.0)).child(m.description.clone())),
                );
            }
        }
        for (id, m) in self.plugins.clone().iter() {
            let id = id.clone();
            let (enabled, visible) = (host.is_enabled(&id), host.is_visible(&id));
            let icons = settings.get_bool(&format!("stream_icons_{id}"), true);
            let dot = super::dot(host.status(&id));
            let tip_host = host.clone();
            let tip_id = id.clone();
            let (h1, h2, h3, r1, r2, r3) = (host.clone(), host.clone(), settings.clone(), self.root.clone(), self.root.clone(), self.root.clone());
            let (i1, i2, i3, i4) = (id.clone(), id.clone(), id.clone(), id.clone());
            let title = m.title.clone();
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_3()
                            // the log and the counts are copied only when the tip is asked for
                            .child(div().id(SharedString::from(format!("dot-{id}"))).p(px(3.0)).child(div().size(px(9.0)).rounded_full().bg(dot)).tooltip(move |window, cx| wrapped_tip(health_tip(&tip_host.health(&tip_id)), window, cx)))
                            .child(div().flex_1().child(Checkbox::new(SharedString::from(format!("en-{id}"))).label(m.title.clone()).checked(enabled).on_click(cx.listener(move |_this, on: &bool, _w, cx| {
                                // the box is drawn from the last render: store the state it asks for and redraw this window
                                h1.set_enabled(&i1, *on);
                                r1.update(cx, |r, cx| {
                                    r.app.controller.services_changed();
                                    cx.notify();
                                });
                                cx.notify();
                            }))))
                            .child(div().id(SharedString::from(format!("ic-tip-{id}"))).tooltip(|window, cx| wrapped_tip("Load each station's icon from its stream when available (if possible). Off = just this service's logo for every station \u{2014} handy on huge directories.", window, cx)).child(Checkbox::new(SharedString::from(format!("ic-{id}"))).label("icons").checked(icons).on_click(cx.listener(move |_this, on: &bool, _w, cx| {
                                let _ = h3.set(&format!("stream_icons_{i2}"), Value::Bool(*on));
                                cx.notify();
                            }))))
                            .child(Checkbox::new(SharedString::from(format!("sb-{id}"))).label("Show in sidebar").checked(visible).disabled(!enabled).on_click(cx.listener(move |_this, on: &bool, _w, cx| {
                                h2.set_visible(&i3, *on);
                                r2.update(cx, |r, cx| {
                                    r.app.controller.services_changed();
                                    cx.notify();
                                });
                                cx.notify();
                            })))
                            .child(Button::new(SharedString::from(format!("log-{id}"))).label("View Log").small().on_click(cx.listener(move |_this, _e, window, cx| {
                                let (i, tt) = (i4.clone(), title.clone());
                                r3.update(cx, |r, cx| r.plugin_log_dialog(&i, &tt, window, cx));
                            }))),
                    )
                    .child(div().pl_6().text_color(t.dim).text_size(px(13.0)).child(m.description.clone())),
            );
        }
        col
    }

    fn themes_tab(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let (root, me) = (self.root.clone(), cx.entity());
        let (cur_label, cur, settings, themes_dir) = {
            let r = root.read(cx);
            (r.themes.iter().find(|x| x.id == r.theme_id).map(theme_label).unwrap_or_default(), r.theme_id.clone(), r.app.controller.deps().settings.clone(), r.app.themes_dir.clone())
        };
        let theme_btn = {
            let (root, me, cur) = (root.clone(), me.clone(), cur.clone());
            Button::new("opt-theme").label(cur_label).dropdown_menu(move |menu: PopupMenu, w, cx| {
                let mut menu = menu.scrollable(true).max_h(px(list_max(w)));
                // read when the list opens, not on every paint of the tab
                let themes: Vec<(String, String)> = root.read(cx).themes.iter().map(|th| (th.id.clone(), theme_label(th))).collect();
                for (id, label) in themes {
                    let (checked, root, me) = (cur == id, root.clone(), me.clone());
                    menu = menu.item(PopupMenuItem::new(label).checked(checked).on_click(move |_e, _w, cx| {
                        root.update(cx, |r, cx| r.set_theme(&id, cx));
                        me.update(cx, |_, cx| cx.notify());
                    }));
                }
                menu
            })
        };
        let (r1, r2, r3) = (root.clone(), root.clone(), root.clone());
        let (cur_for_export, dir_for_import, dir_open) = (cur.clone(), themes_dir.clone(), themes_dir.clone());
        let buttons = div()
            .flex()
            .flex_row()
            .gap_2()
            .child(Button::new("th-import").label("Import theme\u{2026}").on_click(cx.listener(move |_this, _e, _w, cx| {
                let dir = dir_for_import.clone();
                r1.update(cx, |r, cx| {
                    r.pick_file(cx, move |this, path, cx| match st_theme::import_theme_file(&path, &dir) {
                        Ok(theme) => {
                            let id = theme.id.clone();
                            this.themes.retain(|x| x.id != id);
                            this.themes.push(theme);
                            this.set_theme(&id, cx);
                        }
                        Err(e) => this.info_dialog("Import failed", &format!("That isn\u{2019}t a valid theme file:\n\n{e}"), cx),
                    });
                });
            })))
            .child(Button::new("th-export").label("Export selected\u{2026}").on_click(cx.listener(move |_this, _e, _w, cx| {
                let id = cur_for_export.clone();
                r2.update(cx, |r, cx| {
                    let Some(theme) = r.themes.iter().find(|x| x.id == id).cloned() else { return };
                    r.pick_save(&format!("{id}.json"), cx, move |this, path, cx| {
                        let path = export_path(path);
                        if let Err(e) = st_store::files::atomic_export(&path, st_theme::theme_file_text(&theme).as_bytes()) {
                            this.info_dialog("Export failed", &e.to_string(), cx);
                        }
                    });
                });
            })))
            .child(Button::new("th-open").label("Open themes folder").on_click(cx.listener(move |_this, _e, _w, cx| {
                let _ = std::fs::create_dir_all(&dir_open);
                r3.update(cx, |_, cx| cx.reveal_path(&dir_open));
            })));
        // font
        let size = settings.get_int("app_font_size", 14).clamp(8, 28);
        let font_btn = div().w(px(260.0)).child(Select::new(&self.font).placeholder("System default").menu_max_h(px(360.0)));
        let step = |id: &'static str, label: &'static str, delta: i64, cx: &mut Context<Self>| {
            Button::new(id).label(label).small().on_click(cx.listener(move |this, _e, _w, cx| {
                this.root.update(cx, |r, cx| {
                    let cur = r.app.controller.deps().settings.get_int("app_font_size", 14).clamp(8, 28);
                    r.put("app_font_size", json!((cur + delta).clamp(8, 28)));
                    r.reapply_appearance(cx);
                });
                cx.notify();
            }))
        };
        let reset = Button::new("font-reset").label("System default").on_click(cx.listener(|this, _e, window, cx| {
            this.font.update(cx, |f, cx| f.set_selected_index(None, window, cx));
            this.root.update(cx, |r, cx| {
                r.put("app_font_family", Value::String(String::new()));
                r.put("app_font_size", json!(14));
                r.reapply_appearance(cx);
            });
            cx.notify();
        }));
        // wallpaper
        let img = settings.get_str("wallpaper_image", "").trim().to_string();
        let wp_label = if let Some((_, l)) = WALLPAPERS.iter().find(|(s, _)| *s == img) { (*l).to_string() } else { "Custom image\u{2026}".to_string() };
        let wp_btn = {
            let (root, me, img) = (root.clone(), me.clone(), img.clone());
            Button::new("opt-wp").label(wp_label).dropdown_menu(move |menu: PopupMenu, _w, _cx| {
                let mut menu = menu;
                for (spec, label) in WALLPAPERS {
                    let (root, me) = (root.clone(), me.clone());
                    menu = menu.item(PopupMenuItem::new(label).checked(img == spec).on_click(move |_e, _w, cx| {
                        root.update(cx, |r, cx| r.set_wallpaper(Some(spec), cx));
                        me.update(cx, |_, cx| cx.notify());
                    }));
                }
                let (root, me) = (root.clone(), me.clone());
                menu.item(PopupMenuItem::new("Custom image\u{2026}").checked(!img.is_empty() && !WALLPAPERS.iter().any(|(s, _)| *s == img)).on_click(move |_e, _w, cx| {
                    root.update(cx, |r, cx| r.load_wallpaper_image(cx));
                    me.update(cx, |_, cx| cx.notify());
                }))
            })
        };
        let wp_status = if img.is_empty() {
            "Theme default \u{2014} only Synthwave ships its own; other themes show none. Pick Vaporwave 1/2 or your own image to use a wallpaper on any theme.".to_string()
        } else if WALLPAPERS.iter().any(|(s, _)| *s == img) {
            format!("Built-in wallpaper: {img}")
        } else {
            format!("Custom image: {img}")
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading("Theme"))
            .child(div().flex().flex_row().child(theme_btn))
            .child(buttons)
            .child(hint(t, "Themes are small JSON files (ten colors). Export one, edit the colors in any text editor, then Import it back \u{2014} or drop a .json into the themes folder. Built-in themes can\u{2019}t be overwritten."))
            .child(heading("Font"))
            .child(div().flex().flex_row().items_center().gap_2().child(font_btn).child(step("fs-minus", "\u{2212}", -1, cx)).child(div().w(px(56.0)).flex().justify_center().child(format!("{size} px"))).child(step("fs-plus", "+", 1, cx)).child(reset))
            .child(hint(t, "Sets the font for the menus and the whole app \u{2014} pick any installed system font. System default clears it back to the OS font."))
            .child(heading("Wallpaper"))
            .child(self.check("wp-on", "Show a wallpaper behind the station list", "wallpaper_enabled", true, cx))
            .child(div().flex().flex_row().items_center().gap_3().child("Wallpaper:").child(wp_btn).child("Dim:").child(div().w(px(110.0)).child(Slider::new(&self.dim))))
            .child(hint(t, &format!("{wp_status}  A higher Dim darkens it so the list stays readable.")))
    }

    fn general_tab(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let protection = self.root.read(cx).app.controller.deps().settings.secrets_protection();
        let storage = match protection {
            Protection::Enforced => "Secrets are kept in an owner-only file in the data folder.",
            Protection::Inherited => "Secrets are kept in a file in the data folder; this system does not let the app verify that only you can read it.",
            Protection::Unsupported => "This drive cannot keep files private, so the listen key is kept only until you close the app.",
        };
        let status = if self.key_msg.is_empty() { storage.to_string() } else { self.key_msg.clone() };
        let shown = self.key_shown;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading("Favorites"))
            .child(self.check("opt-favsong", "F5 in Favorites also gets each station's playing song", "reload_favorites_song", true, cx))
            .child(hint(t, "Reload in Favorites and History asks each listed station's stream which song it is playing now and shows it in the Playing column. Only streams that announce their titles can answer; the first 100 stations are asked."))
            .child(heading("Notifications"))
            .child(self.check("n-on", "Show desktop notifications (now playing)", "notifications", true, cx))
            .child(hint(t, "A desktop pop-up when you switch stations and when the track changes. Uses the system tray, so it needs an OS notification service."))
            .child(heading("Discord"))
            .child(self.check("d-on", "Discord rich presence (show what you're listening to on your profile)", "discord_rpc", false, cx))
            .child(hint(t, "Shows your now-playing station & track on your Discord profile. The Discord desktop app just needs to be running."))
            .child(heading("AudioAddict (DI.FM family)"))
            .child(div().flex().flex_row().gap_2().child(div().flex_1().child(Input::new(&self.key))).child(Button::new("key-show").label(if shown { "Hide" } else { "Show" }).w(px(64.0)).when(shown, |b| b.primary()).on_click(cx.listener(|this, _e, window, cx| {
                this.key_shown = !this.key_shown;
                let on = !this.key_shown;
                this.key.update(cx, |k, cx| k.set_masked(on, window, cx));
                cx.notify();
            }))))
            .child(hint(t, "AudioAddict is subscriber-only. Its old free 64k stream cluster was discontinued, so these networks browse without a key but will not play. Paste your subscriber listen key to play DI.FM / RadioTunes / JazzRadio / RockRadio / ClassicalRadio / ZenRadio; right-click the channel for 320 kbps MP3, 128 kbps AAC, or 64 kbps AAC. Get the key at di.fm -> your account -> Listen Keys."))
            .child(div().child(status))
            .child(div().child("AudioAddict playback uses the provider's required HTTP transport."))
    }

    fn tray_tab(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let cur = self.root.read(cx).app.controller.deps().settings.get_str("tray_icon", "note");
        let cur = if TRAY_ICONS.iter().any(|(k, _, _)| *k == cur) { cur } else { "note".to_string() };
        let label = TRAY_ICONS.iter().find(|(k, _, _)| *k == cur).map(|(_, e, l)| format!("{e}   {l}")).unwrap_or_default();
        let (root, me) = (self.root.clone(), cx.entity());
        let combo = Button::new("tray-icon").label(label).dropdown_menu(move |menu: PopupMenu, _w, _cx| {
            let mut menu = menu;
            for (key, emoji, name) in TRAY_ICONS {
                let (root, me) = (root.clone(), me.clone());
                menu = menu.item(PopupMenuItem::new(format!("{emoji}   {name}")).checked(cur == key).on_click(move |_e, _w, cx| {
                    root.update(cx, |r, _| r.put("tray_icon", Value::String(key.to_string())));
                    me.update(cx, |_, cx| cx.notify());
                }));
            }
            menu
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading("System tray"))
            .child(self.check("t-on", "Show a tray icon", "tray_enabled", true, cx))
            .child(self.check("t-close", "Close to tray  (\u{2715} keeps it playing in the tray \u{2014} Quit from the tray menu)", "tray_close", false, cx))
            .child(div().flex().flex_row().items_center().gap_2().child("Tray icon:").child(combo))
            .child(hint(t, "A music note is the default \u{2014} a logo doesn't read at tray size."))
    }

    fn data_tab(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let r = self.root.read(cx);
        let data_dir = r.app.themes_dir.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let mode = r.app.controller.deps().settings.get_str("station_icon_mode", "small");
        let mode = if ["off", "full", "small"].contains(&mode.as_str()) { mode } else { "small".to_string() };
        let threads = r.app.controller.deps().settings.get_int("io_threads", 4).clamp(4, 20);
        let buffer_secs = r.app.controller.deps().settings.get_int("stream_preroll_secs", st_player::DEFAULT_BUFFER_SECS as i64).clamp(0, st_player::MAX_BUFFER_SECS as i64);
        let (busy, msg) = (r.app.controller.data_busy, r.app.controller.data_msg.clone());
        let clearing = r.app.controller.cache_clearing;
        let root = self.root.clone();
        let (r1, r2, r3, r4, r5) = (root.clone(), root.clone(), root.clone(), root.clone(), root.clone());
        let open_dir = data_dir.clone();
        let seg = |id: &'static str, label: &'static str, value: &'static str, cur: &str, cx: &mut Context<Self>| {
            Button::new(id).label(label).when(cur == value, |b| b.primary()).on_click(cx.listener(move |this, _e, _w, cx| {
                this.root.update(cx, |r, _| r.put("station_icon_mode", Value::String(value.to_string())));
                cx.notify();
            }))
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading("Your data folder"))
            .child(div().text_color(t.dim).child(data_dir.display().to_string()))
            .child(div().flex().flex_row().child(Button::new("open-data").label("Open folder").on_click(cx.listener(move |_this, _e, _w, cx| {
                let d = open_dir.clone();
                r5.update(cx, |_, cx| cx.reveal_path(&d));
            }))))
            .child(heading("Disk usage"))
            .child(div().text_color(t.dim).child(usage_text(self.usage)))
            .child(heading("Station icons"))
            .child(div().flex().flex_row().gap_2().child(seg("ic-off", "Off", "off", &mode, cx)).child(seg("ic-on", "On", "full", &mode, cx)).child(seg("ic-small", "Downscaled", "small", &mode, cx)))
            .child(hint(t, "Off \u{2014} use each service's own logo (no station-icon fetching). On \u{2014} cache a larger PNG icon (up to 1024 pixels). Downscaled \u{2014} cache a 64-pixel thumbnail (keeps the art at a fraction of the disk; a little one-time CPU per icon). Applies to newly-fetched icons \u{2014} use Clear icon cache below to re-fetch existing ones at the new size."))
            .child(heading("Icon fetch threads"))
            .child(div().flex().flex_row().items_center().gap_3().child(div().w(px(180.0)).child(Slider::new(&self.threads))).child(format!("{threads}")))
            .child(hint(t, "How many station icons download at once (4\u{2013}20). Higher fills icons in faster but uses more network at once; lower is gentler on slow links. Default 4."))
            .child(heading("Stream buffer"))
            .child(div().flex().flex_row().items_center().gap_3().child(div().w(px(180.0)).child(Slider::new(&self.buffer))).child(if buffer_secs == 0 { "0 s \u{2014} starts at once".to_string() } else { format!("{buffer_secs} s before it starts") }))
            .child(hint(t, "Seconds of a station collected before the sound starts (0-30). 0, the default, starts at once. A higher value gives a cushion against skipping while the app is busy or the connection is slow, but every station then starts that much later. After a dropout the player always collects 3 seconds before it resumes. It applies from the next station you play."))
            .child(heading("Maintenance"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(Button::new("clr-cache").label("Clear station cache").disabled(clearing).on_click(cx.listener(move |_this, _e, _w, cx| {
                        // the result line and the disk usage follow when the files are gone (see the watcher in `new`)
                        r1.update(cx, |r, cx| {
                            r.app.controller.clear_station_cache();
                            cx.notify();
                        });
                        cx.notify();
                    })))
                    .child(Button::new("clr-icons").label("Clear icon cache").on_click(cx.listener(move |_this, _e, _w, cx| {
                        let icons = r2.read(cx).icons.clone();
                        cx.spawn(async move |this, cx| {
                            let n = cx.background_executor().spawn(async move { icons.clear_all() }).await;
                            let _ = this.update(cx, |this, cx| {
                                this.set_data_msg(format!("Cleared {} icon-cache file(s).", st_core::compat::thousands(n as u64)), cx);
                                this.refresh_usage(cx);
                            });
                        }).detach();
                    }))),
            )
            .child(hint(t, "Cached station lists make relaunch instant; clearing just re-fetches them."))
            .child(heading("Backup & restore"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .child(Button::new("bk-export").label("Export\u{2026} (JSON)").disabled(busy).on_click(cx.listener(move |_this, _e, _w, cx| {
                        r3.update(cx, |r, cx| {
                            r.pick_save("streamtuner-ng-backup.json", cx, |this, path, cx| {
                                this.app.controller.export_backup_file(path);
                                cx.notify();
                            })
                        });
                    })))
                    .child(Button::new("bk-import").label("Import\u{2026}").disabled(busy).on_click(cx.listener(move |_this, _e, _w, cx| {
                        r4.update(cx, |r, cx| {
                            r.pick_file(cx, |this, path, cx| {
                                this.app.controller.import_backup_file(path);
                                cx.notify();
                            })
                        });
                    }))),
            )
            .child(hint(t, "Export saves your settings, favorites, history and local stations to one JSON file (listen keys excluded). Import merges a backup back in: your lists are kept and only new stations are added; the saved appearance, volume and column settings in the backup replace the current ones. A backup file made by the original app can be imported too, and a station list (CSV) is added to Favorites."))
            .child(div().text_color(t.dim).child(msg))
    }

    fn set_data_msg(&mut self, msg: String, cx: &mut Context<Self>) {
        self.root.update(cx, |r, cx| {
            r.app.controller.data_msg = msg;
            cx.notify();
        });
        cx.notify();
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
