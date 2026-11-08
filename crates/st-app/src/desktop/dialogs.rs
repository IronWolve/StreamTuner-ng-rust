//! Dialogs (plan 4.13): Open Location, Add Stations to Local, Station Info, Song History, About, Plugin log, the info
//! popup and the Options window. Each is a window of its own (`dialogwin`); one with changing content is a small view.

use super::dialogwin::{self, buttons, Builder, Parts, Reuse};
use super::options::OptionsView;
use super::RootView;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_core::identity;
use st_core::security::{redact_url, valid_url};
use st_core::Row;
use st_ui::tokens;

/// One line of problem text under a field; updating it re-renders only itself.
pub struct Problem {
    text: String,
}

impl Render for Problem {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().min_h(px(18.0)).text_color(tokens(cx).text).child(self.text.clone())
    }
}

fn set_problem(p: &Entity<Problem>, text: &str, cx: &mut App) {
    p.update(cx, |p, cx| {
        p.text = text.to_string();
        cx.notify();
    });
}

fn close_button(id: &'static str) -> Button {
    Button::new(id).label("Close").on_click(|_, window, _| window.remove_window())
}

fn cancel_button(id: &'static str) -> Button {
    Button::new(id).label("Cancel").on_click(|_, window, _| window.remove_window())
}

/// Song History's table: newest first, a snapshot taken when the dialog opened.
struct SongTable {
    rows: Vec<(String, String)>,
}

impl Render for SongTable {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx).clone();
        div()
            .id("song-history")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .child(div().flex().flex_row().gap_4().py_1().font_weight(FontWeight::BOLD).child(div().flex_1().child("Song")).child(div().w(px(200.0)).child("Site")))
            .children(self.rows.iter().map(|(song, site)| div().flex().flex_row().gap_4().py_1().child(div().flex_1().child(song.clone())).child(div().w(px(200.0)).text_color(t.dim).child(site.clone())).into_any_element()))
    }
}

/// The body of Add Stations to Local: a single URL or a list, switched by a checkbox.
struct AddStationBody {
    root: Entity<RootView>,
    name: Entity<InputState>,
    url: Entity<InputState>,
    batch_text: Entity<TextareaState>,
    batch: bool,
    problem: Entity<Problem>,
}

impl AddStationBody {
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        set_problem(&self.problem, "", cx);
        if self.batch {
            let text = self.batch_text.read(cx).value().to_string();
            let lines: Vec<(usize, String)> = text.lines().enumerate().map(|(i, l)| (i + 1, l.trim().to_string())).filter(|(_, l)| !l.is_empty()).collect();
            if lines.is_empty() {
                set_problem(&self.problem, "Paste at least one direct stream URL.", cx);
                return;
            }
            if lines.len() > 1000 {
                set_problem(&self.problem, "You can add up to 1,000 stream URLs at once.", cx);
                return;
            }
            if let Some((n, _)) = lines.iter().find(|(_, l)| !valid_url(l, true, false, false)) {
                set_problem(&self.problem, &format!("Line {n} is not a supported stream URL. Invalid lists are not saved."), cx);
                return;
            }
            let urls: Vec<String> = lines.into_iter().map(|(_, l)| l).collect();
            self.root.update(cx, |r, cx| {
                r.app.controller.add_local_batch(urls);
                cx.notify();
            });
            window.remove_window();
        } else {
            let url = self.url.read(cx).value().trim().to_string();
            if !valid_url(&url, true, false, false) {
                set_problem(&self.problem, "Enter a direct HTTP(S), ICY or MMSH stream URL, not a station website page.", cx);
                return;
            }
            let name = self.name.read(cx).value().trim().to_string();
            let res = self.root.update(cx, |r, cx| {
                let res = r.app.controller.add_local(&name, &url);
                cx.notify();
                res
            });
            if let Err(e) = res {
                let msg = format!("\u{26a0} Could not save to Local: {e}");
                self.root.update(cx, |r, cx| {
                    r.app.controller.set_status(&msg, true, None);
                    cx.notify();
                });
            }
            window.remove_window();
        }
    }
}

impl Render for AddStationBody {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let batch = self.batch;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .when(!batch, |d| d.child("Name (optional)").child(Input::new(&self.name)).child("Stream URL").child(Input::new(&self.url)))
            .child(Checkbox::new("as-batch").label("Add multiple URLs").tooltip("Paste one direct stream URL per line").checked(batch).on_click(cx.listener(|this, _on: &bool, _w, cx| {
                this.batch = !this.batch;
                cx.notify();
            })))
            .child(if batch { "Paste actual stream URLs, one per line (not station or website pages)." } else { "Enter the actual stream URL, not the station or website page." })
            .when(batch, |d| d.child(div().h(px(190.0)).child(Textarea::new(&self.batch_text))))
            .child(self.problem.clone())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(cancel_button("as-cancel"))
                    .child(Button::new("as-ok").label("Add").primary().on_click(cx.listener(|this, _e, window, cx| this.submit(window, cx)))),
            )
    }
}

impl RootView {
    pub(crate) fn open_location_dialog(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let me = cx.entity();
        let spec = self.dialog_spec("open-location", "Open Location", (480.0, 210.0), (380.0, 190.0));
        dialogwin::open(cx, spec, move |window, cx| -> Builder {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("http://\u{2026}  (mp3 / aac / ogg / pls / m3u)"));
            let problem = cx.new(|_| Problem { text: String::new() });
            let submit = {
                let (input, problem, me) = (input.clone(), problem.clone(), me.clone());
                move |window: &mut Window, cx: &mut App| {
                    let url = input.read(cx).value().trim().to_string();
                    if !valid_url(&url, false, false, false) {
                        set_problem(&problem, "Enter a supported HTTP(S), ICY or MMSH network stream URL.", cx);
                        return;
                    }
                    me.update(cx, |t, cx| {
                        let _ = t.app.controller.open_location(&url);
                        cx.notify();
                    });
                    window.remove_window();
                }
            };
            {
                let submit = submit.clone();
                window.subscribe(&input, cx, move |_i, ev: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = ev {
                        submit(window, cx);
                    }
                })
                .detach();
            }
            let focus = input.clone();
            window.defer(cx, move |window, cx| focus.update(cx, |i, cx| i.focus(window, cx)));
            Box::new(move |_w, _cx| {
                let submit = submit.clone();
                Parts {
                    body: div().flex().flex_col().gap_2().child("Enter a stream URL to play:").child(Input::new(&input)).child(problem.clone()).into_any_element(),
                    footer: Some(buttons(vec![cancel_button("ol-cancel").into_any_element(), Button::new("ol-ok").label("Play").primary().on_click(move |_, window, cx| submit(window, cx)).into_any_element()])),
                }
            })
        });
    }

    pub(crate) fn add_station_dialog(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.app.controller.batch_pending {
            return;
        }
        let root = cx.entity();
        let spec = self.dialog_spec("add-station", "Add Stations to Local", (560.0, 440.0), (420.0, 330.0));
        dialogwin::open(cx, spec, move |window, cx| -> Builder {
            let name_in = cx.new(|cx| InputState::new(window, cx).placeholder("Name"));
            let url_in = cx.new(|cx| InputState::new(window, cx).placeholder("https://radio.example/live.mp3"));
            let batch_text = cx.new(|cx| TextareaState::new(window, cx).placeholder("https://radio.example/live.mp3\nhttps://another.example/stream"));
            let problem = cx.new(|_| Problem { text: String::new() });
            let body = cx.new(|_| AddStationBody { root, name: name_in.clone(), url: url_in.clone(), batch_text, batch: false, problem });
            {
                let body2 = body.clone();
                window.subscribe(&url_in, cx, move |_i, ev: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = ev {
                        body2.update(cx, |b, cx| b.submit(window, cx));
                    }
                })
                .detach();
            }
            window.defer(cx, move |window, cx| name_in.update(cx, |i, cx| i.focus(window, cx)));
            Box::new(move |_w, _cx| Parts { body: body.clone().into_any_element(), footer: None })
        });
    }

    pub(crate) fn song_history_dialog(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        // the old plain table: song and "station (feed)"; the history keeps more (time, artist, title, how to replay)
        let rows: Vec<(String, String)> = self.app.controller.song_history.iter().map(|e| (e.song.clone(), format!("{} ({})", e.station, e.source))).collect();
        let me = cx.entity();
        let mut spec = self.dialog_spec("song-history", "Song History", (720.0, 520.0), (480.0, 300.0));
        spec.scroll = false;
        dialogwin::open(cx, spec, move |_window, cx| -> Builder {
            let body = cx.new(|_| SongTable { rows });
            Box::new(move |_w, _cx| {
                let (b1, b2, me) = (body.clone(), body.clone(), me.clone());
                Parts {
                    body: body.clone().into_any_element(),
                    footer: Some(buttons(vec![
                        Button::new("sh-copy")
                            .label("Copy")
                            .tooltip("Copy the table as CSV")
                            .on_click(move |_, _w, cx| {
                                let mut s = String::from("Song,Site\r\n");
                                for (song, site) in &b1.read(cx).rows {
                                    s.push_str(&format!("{},{}\r\n", csv_cell(song), csv_cell(site)));
                                }
                                cx.write_to_clipboard(ClipboardItem::new_string(s));
                            })
                            .into_any_element(),
                        Button::new("sh-clear")
                            .label("Clear")
                            .on_click(move |_, _w, cx| {
                                me.update(cx, |r, _| r.app.controller.song_history.clear());
                                b2.update(cx, |t, cx| {
                                    t.rows.clear();
                                    cx.notify();
                                });
                            })
                            .into_any_element(),
                        close_button("sh-close").into_any_element(),
                    ])),
                }
            })
        });
    }

    pub(crate) fn about_dialog(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        // the app's logo, decoded once and kept for later openings
        static LOGO_IMAGE: std::sync::OnceLock<Option<std::sync::Arc<RenderImage>>> = std::sync::OnceLock::new();
        let logo = LOGO_IMAGE.get_or_init(|| st_ui::wallpaper::render_image_from_bytes(crate::selftest::LOGO)).clone();
        let spec = self.dialog_spec("about", "About", (480.0, 500.0), (360.0, 400.0));
        dialogwin::open(cx, spec, move |_window, _cx| -> Builder {
            Box::new(move |_w, cx| {
                let t = tokens(cx).clone();
                Parts {
                    body: div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_2()
                        .children(logo.clone().map(|img| gpui_kit::img(ImageSource::Render(img)).w(px(112.0)).h(px(112.0)).flex_none().object_fit(ObjectFit::Contain)))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_baseline()
                                .gap_1()
                                .child(div().text_size(px(20.0)).font_weight(FontWeight::BOLD).text_color(color([80, 230, 150])).child(identity::APP_NAME))
                                .child(div().child(identity::VERSION)),
                        )
                        .child("A modern internet-radio browser.")
                        .child("Audio by libmpv \u{b7} built in Rust \u{b7} stations from RadioBrowser.")
                        .child(div().flex().flex_row().gap_1().child("Ported & reimagined by").child(div().font_weight(FontWeight::BOLD).child("IronWolve")))
                        .child(div().id("about-link").text_color(t.lit).child("github.com/IronWolve/StreamTuner-ng").on_click(|_, _w, cx| cx.open_url("https://github.com/IronWolve/StreamTuner-ng")))
                        .into_any_element(),
                    footer: Some(buttons(vec![close_button("ab-close").into_any_element()])),
                }
            })
        });
    }

    /// Info popup (plan 4.13.8): a title, wrapped plain text and Close.
    pub(crate) fn info_dialog(&mut self, title: &str, text: &str, cx: &mut Context<Self>) {
        let text = text.to_string();
        let mut spec = self.dialog_spec("info", title, (460.0, 230.0), (320.0, 160.0));
        spec.reuse = Reuse::Many;
        spec.remember = false;
        dialogwin::open(cx, spec, move |_window, _cx| -> Builder {
            Box::new(move |_w, _cx| Parts { body: div().child(text.clone()).into_any_element(), footer: Some(buttons(vec![close_button("info-close").into_any_element()])) })
        });
    }

    /// Station Info (plan 4.13.3).
    pub(crate) fn station_info_dialog(&mut self, row: Row, _window: &mut Window, cx: &mut Context<Self>) {
        let (labels, dates): (std::collections::HashMap<String, String>, std::collections::HashSet<String>) = {
            let host = self.app.controller.deps().host.clone();
            let cols: Vec<st_core::ExtraColumn> = host.ids().iter().filter_map(|id| host.meta(id)).flat_map(|m| m.extra_columns).collect();
            (cols.iter().map(|c| (c.key.clone(), c.label.clone())).collect(), cols.iter().filter(|c| c.kind == st_core::ExtraKind::Date).map(|c| c.key.clone()).collect())
        };
        let font_px = self.font_px;
        let title = if row.title.is_empty() { "Station".to_string() } else { row.title.clone() };
        let mut spec = self.dialog_spec("station-info", title, (620.0, 480.0), (380.0, 260.0));
        spec.reuse = Reuse::Replace;
        dialogwin::open(cx, spec, move |window, cx| -> Builder {
            let codec = row.format.replace("audio/", "").replace("mpeg", "mp3");
            let bitcodec = [if row.bitrate > 0 { format!("{}k", row.bitrate) } else { String::new() }, codec].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" \u{b7} ");
            let mut items: Vec<(String, String)> = vec![
                ("Name".into(), row.title.clone()),
                ("Description".into(), row.description.clone()),
                ("Now Playing".into(), row.playing.clone()),
                ("Genre".into(), row.genre.clone()),
                ("Bitrate / Codec".into(), bitcodec),
                ("Country".into(), row.country.clone()),
                ("Listeners".into(), if row.listeners > 0 { st_core::compat::thousands(row.listeners as u64) } else { String::new() }),
                ("Votes".into(), if row.votes > 0 { st_core::compat::thousands(row.votes as u64) } else { String::new() }),
            ];
            for (k, v) in &row.extra {
                let label = labels.get(k).cloned().unwrap_or_else(|| st_core::compat::title_case(&k.replace('_', " ")));
                let text = match v {
                    st_core::ExtraValue::Text(s) if dates.contains(k) => st_ui::table::local_time(s),
                    st_core::ExtraValue::Text(s) => s.clone(),
                    st_core::ExtraValue::Int(i) => i.to_string(),
                    st_core::ExtraValue::Float(f) => f.to_string(),
                };
                items.push((label, text));
            }
            items.push(("Homepage".into(), redact_url(&row.homepage)));
            items.push(("URL".into(), redact_url(&row.url)));
            items.retain(|(_, v)| !v.trim().is_empty());
            // every value is read-only text that can be selected with the mouse and copied (Ctrl+C or right-click)
            let fields: Vec<(String, Entity<TextareaState>)> = items
                .iter()
                .map(|(k, v)| {
                    let state = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 8));
                    state.update(cx, |s, cx| s.set_value(v.clone(), window, cx));
                    (k.clone(), state)
                })
                .collect();
            let all = items.iter().map(|(k, v)| format!("{k}: {v}")).collect::<Vec<_>>().join("\r\n");
            let url = redact_url(&row.url);
            Box::new(move |_w, _cx| {
                let (all, url) = (all.clone(), url.clone());
                let grid = div().flex().flex_col().gap_1().children(fields.iter().map(|(k, state)| {
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap_4()
                        .child(div().w(px(130.0)).flex_none().pt(px(6.0)).font_weight(FontWeight::BOLD).child(k.clone()))
                        .child(div().flex_1().min_w(px(0.0)).text_size(px(font_px)).child(Textarea::new(state).readonly(true).appearance(false).bordered(false)))
                }));
                Parts {
                    body: grid.into_any_element(),
                    footer: Some(buttons(vec![
                        Button::new("si-copy-all").label("Copy all").tooltip("Copy every line").on_click(move |_, _w, cx| cx.write_to_clipboard(ClipboardItem::new_string(all.clone()))).into_any_element(),
                        Button::new("si-copy").label("Copy URL").on_click(move |_, _w, cx| cx.write_to_clipboard(ClipboardItem::new_string(url.clone()))).into_any_element(),
                        close_button("si-close").into_any_element(),
                    ])),
                }
            })
        });
    }

    /// The provider's health log (plan 4.13.6).
    pub(crate) fn plugin_log_dialog(&mut self, cid: &str, title: &str, _window: &mut Window, cx: &mut Context<Self>) {
        let host = self.app.controller.deps().host.clone();
        let (cid, title) = (cid.to_string(), title.to_string());
        let original = host.health(&cid).log.join("\n");
        let mut spec = self.dialog_spec("plugin-log", format!("{title} \u{2014} log"), (780.0, 520.0), (460.0, 300.0));
        spec.scroll = false;
        spec.reuse = Reuse::Replace;
        dialogwin::open(cx, spec, move |_window, cx| -> Builder {
            let shown = cx.new(|_| Problem { text: original });
            Box::new(move |_w, cx| {
                let t = tokens(cx).clone();
                let empty = "(nothing logged \u{2014} errors, timeouts, partial results and rejected rows appear here)";
                let text = shown.read(cx).text.clone();
                let body = div().id("plugin-log").size_full().overflow_scroll().font_family("monospace").text_color(t.text).whitespace_nowrap().child(if text.is_empty() { empty.to_string() } else { text.clone() });
                let (shown_copy, shown_clear, host_clear, cid_clear) = (shown.clone(), shown.clone(), host.clone(), cid.clone());
                Parts {
                    body: body.into_any_element(),
                    footer: Some(buttons(vec![
                        Button::new("pl-copy")
                            .label("Copy")
                            .on_click(move |_, _w, cx| {
                                let t = shown_copy.read(cx).text.clone();
                                cx.write_to_clipboard(ClipboardItem::new_string(t));
                            })
                            .into_any_element(),
                        Button::new("pl-clear")
                            .label("Clear")
                            .on_click(move |_, _w, cx| {
                                host_clear.clear_log(&cid_clear);
                                set_problem(&shown_clear, "", cx);
                            })
                            .into_any_element(),
                        close_button("pl-close").into_any_element(),
                    ])),
                }
            })
        });
    }

    /// A masked single-field dialog for a provider's secret option (plan 4.13.7).
    pub(crate) fn secret_dialog(&mut self, key: String, label: String, _window: &mut Window, cx: &mut Context<Self>) {
        let current = self.app.controller.deps().settings.get_str(&key, "");
        let me = cx.entity();
        let mut spec = self.dialog_spec("secret", label.clone(), (440.0, 190.0), (340.0, 170.0));
        spec.reuse = Reuse::Replace;
        dialogwin::open(cx, spec, move |window, cx| -> Builder {
            let input = cx.new(|cx| InputState::new(window, cx).masked(true));
            input.update(cx, |i, cx| i.set_value(current, window, cx));
            let save = {
                let (input, me, key, label) = (input.clone(), me.clone(), key.clone(), label.clone());
                move |window: &mut Window, cx: &mut App| {
                    let text = input.read(cx).value().trim().to_string();
                    me.update(cx, |t, cx| {
                        t.app.controller.set_status(&format!("Saving {label}\u{2026}"), false, None);
                        match t.app.controller.deps().settings.set(&key, serde_json::Value::String(text)) {
                            Ok(()) => t.app.controller.set_status(&format!("{label} saved"), false, Some(3)),
                            Err(_) => t.app.controller.set_status(&format!("\u{26a0} Could not save {label}; please retry"), true, None),
                        }
                        cx.notify();
                    });
                    window.remove_window();
                }
            };
            {
                let save = save.clone();
                window.subscribe(&input, cx, move |_i, ev: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = ev {
                        save(window, cx);
                    }
                })
                .detach();
            }
            let focus = input.clone();
            window.defer(cx, move |window, cx| focus.update(cx, |i, cx| i.focus(window, cx)));
            Box::new(move |_w, _cx| {
                let save = save.clone();
                Parts {
                    body: div().flex().flex_col().gap_2().child(format!("{label}:")).child(Input::new(&input)).into_any_element(),
                    footer: Some(buttons(vec![cancel_button("sec-cancel").into_any_element(), Button::new("sec-ok").label("OK").primary().on_click(move |_, window, cx| save(window, cx)).into_any_element()])),
                }
            })
        });
    }

    pub(crate) fn options_dialog(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let me = cx.entity();
        let settings = self.app.controller.deps().settings.clone();
        let mut spec = self.dialog_spec("options", "Options", (880.0, 720.0), (640.0, 440.0));
        spec.scroll = false;
        dialogwin::open(cx, spec, move |window, cx| -> Builder {
            let view = cx.new(|cx| OptionsView::new(me, settings, window, cx));
            Box::new(move |_w, _cx| {
                let v = view.clone();
                Parts {
                    body: view.clone().into_any_element(),
                    footer: Some(buttons(vec![Button::new("op-close")
                        .label("Close")
                        .on_click(move |_, window, cx| {
                            v.update(cx, |o, cx| o.save_key(cx));
                            window.remove_window();
                        })
                        .into_any_element()])),
                }
            })
        });
    }
}

fn csv_cell(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() }
}

fn color(c: [u8; 3]) -> Hsla {
    st_ui::color(c)
}
