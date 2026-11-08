//! Dialogs (plan 4.13): Open Location, Add Stations to Local, Station Info, Song History, About, Plugin log, the info
//! popup and the Options card. Each dialog with changing content is a small view of its own.

use super::movable::{movable, DragPos};
use super::options::OptionsView;
use super::RootView;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::WindowExt as _;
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
    Button::new(id).label("Close").on_click(|_, window, cx| window.close_dialog(cx))
}

fn cancel_button(id: &'static str) -> Button {
    Button::new(id).label("Cancel").on_click(|_, window, cx| window.close_dialog(cx))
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
            .h(px(380.0))
            .w_full()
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
            window.close_dialog(cx);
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
            match res {
                Ok(()) => window.close_dialog(cx),
                Err(e) => {
                    let msg = format!("\u{26a0} Could not save to Local: {e}");
                    self.root.update(cx, |r, cx| {
                        r.app.controller.set_status(&msg, true, None);
                        cx.notify();
                    });
                    window.close_dialog(cx);
                }
            }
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
    pub(crate) fn open_location_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("http://\u{2026}  (mp3 / aac / ogg / pls / m3u)"));
        let problem = cx.new(|_| Problem { text: String::new() });
        let me = cx.entity();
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
                window.close_dialog(cx);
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
        let pos = DragPos::default();
        window.open_dialog(cx, move |dialog, _w, cx| {
            let submit = submit.clone();
            movable(dialog, "Open Location", &pos, cx).w(px(454.0)).child(div().flex().flex_col().gap_2().child("Enter a stream URL to play:").child(div().min_w(px(400.0)).child(Input::new(&input))).child(problem.clone())).footer(
                DialogFooter::new().child(cancel_button("ol-cancel")).child(Button::new("ol-ok").label("Play").primary().on_click(move |_, window, cx| submit(window, cx))),
            )
        });
    }

    pub(crate) fn add_station_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.app.controller.batch_pending {
            return;
        }
        let (root, name_in, url_in) = (cx.entity(), cx.new(|cx| InputState::new(window, cx).placeholder("Name")), cx.new(|cx| InputState::new(window, cx).placeholder("https://radio.example/live.mp3")));
        let batch_text = cx.new(|cx| TextareaState::new(window, cx).placeholder("https://radio.example/live.mp3\nhttps://another.example/stream"));
        let problem = cx.new(|_| Problem { text: String::new() });
        let body = cx.new(|_| AddStationBody { root, name: name_in, url: url_in.clone(), batch_text, batch: false, problem });
        {
            let body2 = body.clone();
            window.subscribe(&url_in, cx, move |_i, ev: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = ev {
                    body2.update(cx, |b, cx| b.submit(window, cx));
                }
            })
            .detach();
        }
        let focus_name = body.read(cx).name.clone();
        window.defer(cx, move |window, cx| focus_name.update(cx, |i, cx| i.focus(window, cx)));
        let pos = DragPos::default();
        window.open_dialog(cx, move |dialog, _w, cx| movable(dialog, "Add Stations to Local", &pos, cx).w(px(540.0)).child(body.clone()));
    }

    pub(crate) fn song_history_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.app.controller.song_history.clone();
        let body = cx.new(|_| SongTable { rows });
        let me = cx.entity();
        let pos = DragPos::default();
        window.open_dialog(cx, move |dialog, _w, cx| {
            let (b1, b2, me) = (body.clone(), body.clone(), me.clone());
            movable(dialog, "Song History", &pos, cx).w(px(700.0)).child(body.clone()).footer(
                DialogFooter::new()
                    .child(Button::new("sh-copy").label("Copy").tooltip("Copy the table as CSV").on_click(move |_, _w, cx| {
                        let mut s = String::from("Song,Site\r\n");
                        for (song, site) in &b1.read(cx).rows {
                            s.push_str(&format!("{},{}\r\n", csv_cell(song), csv_cell(site)));
                        }
                        cx.write_to_clipboard(ClipboardItem::new_string(s));
                    }))
                    .child(Button::new("sh-clear").label("Clear").on_click(move |_, _w, cx| {
                        me.update(cx, |r, _| r.app.controller.song_history.clear());
                        b2.update(cx, |t, cx| {
                            t.rows.clear();
                            cx.notify();
                        });
                    }))
                    .child(close_button("sh-close")),
            )
        });
    }

    pub(crate) fn about_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // the app's logo, decoded once and kept for later openings
        static LOGO_IMAGE: std::sync::OnceLock<Option<std::sync::Arc<RenderImage>>> = std::sync::OnceLock::new();
        let logo = LOGO_IMAGE.get_or_init(|| st_ui::wallpaper::render_image_from_bytes(crate::selftest::LOGO)).clone();
        let pos = DragPos::default();
        window.open_dialog(cx, move |dialog, _w, cx| {
            let t = tokens(cx).clone();
            movable(dialog, "About", &pos, cx).w(px(447.0)).child(
                div()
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
                    .child(div().id("about-link").text_color(t.lit).child("github.com/IronWolve/StreamTuner-ng").on_click(|_, _w, cx| cx.open_url("https://github.com/IronWolve/StreamTuner-ng"))),
            ).footer(DialogFooter::new().child(close_button("ab-close")))
        });
    }

    /// Info popup (plan 4.13.8): a title, wrapped plain text and Close.
    pub(crate) fn info_dialog(&mut self, title: &str, text: &str, cx: &mut Context<Self>) {
        let (title, text) = (title.to_string(), text.to_string());
        if let Some(window) = cx.active_window() {
            let _ = window.update(cx, |_, window, cx| {
                let pos = DragPos::default();
                window.open_dialog(cx, move |dialog, _w, cx| movable(dialog, title.clone(), &pos, cx).w(px(420.0)).child(div().child(text.clone())).footer(DialogFooter::new().child(close_button("info-close"))));
            });
        }
    }

    /// Station Info (plan 4.13.3).
    pub(crate) fn station_info_dialog(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let labels: std::collections::HashMap<String, String> = {
            let host = self.app.controller.deps().host.clone();
            host.ids().iter().filter_map(|id| host.meta(id)).flat_map(|m| m.extra_columns).map(|c| (c.key, c.label)).collect()
        };
        let pos = DragPos::default();
        window.open_dialog(cx, move |dialog, _w, cx| {
            let t = tokens(cx).clone();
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
                    st_core::ExtraValue::Text(s) => s.clone(),
                    st_core::ExtraValue::Int(i) => i.to_string(),
                    st_core::ExtraValue::Float(f) => f.to_string(),
                };
                items.push((label, text));
            }
            items.push(("Homepage".into(), redact_url(&row.homepage)));
            items.push(("URL".into(), redact_url(&row.url)));
            let grid = div().flex().flex_col().gap_1().children(items.into_iter().filter(|(_, v)| !v.trim().is_empty()).map(|(k, v)| {
                div().flex().flex_row().gap_4().child(div().w(px(130.0)).flex_none().font_weight(FontWeight::BOLD).text_color(t.text).child(k)).child(div().flex_1().child(v))
            }));
            let url = redact_url(&row.url);
            let title = if row.title.is_empty() { "Station".to_string() } else { row.title.clone() };
            movable(dialog, title, &pos, cx).w(px(560.0)).child(grid).footer(DialogFooter::new().child(Button::new("si-copy").label("Copy URL").on_click(move |_, _w, cx| cx.write_to_clipboard(ClipboardItem::new_string(url.clone())))).child(close_button("si-close")))
        });
    }

    /// The provider's health log (plan 4.13.6).
    pub(crate) fn plugin_log_dialog(&mut self, cid: &str, title: &str, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.app.controller.deps().host.clone();
        let (cid, title) = (cid.to_string(), title.to_string());
        let original = host.health(&cid).log.join("\n");
        let shown = cx.new(|_| Problem { text: original.clone() });
        let pos = DragPos::default();
        window.open_dialog(cx, move |dialog, _w, cx| {
            let t = tokens(cx).clone();
            let empty = "(nothing logged \u{2014} errors, timeouts, partial results and rejected rows appear here)";
            let text = shown.read(cx).text.clone();
            let body = div().id("plugin-log").min_h(px(300.0)).max_h(px(380.0)).w_full().overflow_scroll().font_family("monospace").text_color(t.text).whitespace_nowrap().child(if text.is_empty() { empty.to_string() } else { text.clone() });
            let (shown_copy, shown_clear, host_clear, cid_clear) = (shown.clone(), shown.clone(), host.clone(), cid.clone());
            movable(dialog, format!("{title} \u{2014} log"), &pos, cx).w(px(740.0)).child(body).footer(
                DialogFooter::new()
                    .child(Button::new("pl-copy").label("Copy").on_click(move |_, _w, cx| {
                        let t = shown_copy.read(cx).text.clone();
                        cx.write_to_clipboard(ClipboardItem::new_string(t));
                    }))
                    .child(Button::new("pl-clear").label("Clear").on_click(move |_, _w, cx| {
                        host_clear.clear_log(&cid_clear);
                        set_problem(&shown_clear, "", cx);
                    }))
                    .child(close_button("pl-close")),
            )
        });
    }

    /// A masked single-field dialog for a provider's secret option (plan 4.13.7).
    pub(crate) fn secret_dialog(&mut self, key: String, label: String, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.app.controller.deps().settings.get_str(&key, "");
        let input = cx.new(|cx| InputState::new(window, cx).masked(true));
        input.update(cx, |i, cx| i.set_value(current, window, cx));
        let me = cx.entity();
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
                window.close_dialog(cx);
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
        let pos = DragPos::default();
        window.open_dialog(cx, move |dialog, _w, cx| {
            let save = save.clone();
            movable(dialog, label.clone(), &pos, cx).w(px(420.0)).child(div().flex().flex_col().gap_2().child(format!("{label}:")).child(Input::new(&input))).footer(DialogFooter::new().child(cancel_button("sec-cancel")).child(Button::new("sec-ok").label("OK").primary().on_click(move |_, window, cx| save(window, cx))))
        });
    }

    pub(crate) fn options_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let me = cx.entity();
        let settings = self.app.controller.deps().settings.clone();
        let view = cx.new(|cx| OptionsView::new(me, settings, window, cx));
        let v2 = view.clone();
        // wider on a wide window, never narrower than the original card
        let window_w: f32 = window.viewport_size().width.into();
        let card_w = (window_w * 0.72).clamp(740.0, 1000.0);
        let pos = DragPos::default();
        window.open_dialog(cx, move |dialog, _w, cx| {
            let v = v2.clone();
            movable(dialog, "Options", &pos, cx).w(px(card_w)).child(view.clone()).footer(DialogFooter::new().child(Button::new("op-close").label("Close").on_click(move |_, window, cx| {
                v.update(cx, |o, cx| o.save_key(cx));
                window.close_dialog(cx);
            })))
        });
    }
}

fn csv_cell(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() }
}

fn color(c: [u8; 3]) -> Hsla {
    st_ui::color(c)
}
