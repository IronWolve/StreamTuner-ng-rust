//! Dialogs (plan 4.13): Open Location, Add station, Song history, About and a compact Options.

use super::RootView;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::WindowExt as _;
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_core::identity;
use st_ui::tokens;

impl RootView {
    pub(crate) fn open_location_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("https://radio.example/stream"));
        let me = cx.entity();
        window.open_dialog(cx, move |dialog, _w, _cx| {
            let (input, me, me2, input2) = (input.clone(), me.clone(), me.clone(), input.clone());
            dialog.title("Open Location").w(px(454.0)).child(div().flex().flex_col().gap_2().child("Enter a stream URL to play (http, https, icy or mmsh).").child(Input::new(&input))).footer(
                DialogFooter::new()
                    .child(Button::new("ol-cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("ol-ok").label("Play").primary().on_click(move |_, window, cx| {
                        let url = input2.read(cx).value().to_string();
                        let res = me2.update(cx, |t, cx| {
                            let r = t.app.controller.open_location(&url);
                            cx.notify();
                            r
                        });
                        if res.is_ok() {
                            window.close_dialog(cx);
                        } else if let Err(e) = res {
                            me.update(cx, |t, cx| {
                                t.app.controller.set_status(&format!("\u{26a0} {e}"), true, Some(4));
                                cx.notify();
                            });
                        }
                    })),
            )
        });
    }

    pub(crate) fn add_station_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name (optional)"));
        let url = cx.new(|cx| InputState::new(window, cx).placeholder("Stream URL"));
        let me = cx.entity();
        window.open_dialog(cx, move |dialog, _w, _cx| {
            let (name, url, me) = (name.clone(), url.clone(), me.clone());
            let (n2, u2) = (name.clone(), url.clone());
            dialog.title("Add station").w(px(480.0)).child(div().flex().flex_col().gap_2().child("Save a stream URL in your Local station list.").child(Input::new(&n2)).child(Input::new(&u2))).footer(
                DialogFooter::new()
                    .child(Button::new("as-cancel").label("Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(Button::new("as-ok").label("Add").primary().on_click(move |_, window, cx| {
                        let (t, u) = (name.read(cx).value().to_string(), url.read(cx).value().to_string());
                        let res = me.update(cx, |this, cx| {
                            let r = this.app.controller.add_local(&t, &u);
                            cx.notify();
                            r
                        });
                        match res {
                            Ok(()) => window.close_dialog(cx),
                            Err(e) => {
                                me.update(cx, |this, cx| {
                                    this.app.controller.set_status(&format!("\u{26a0} {e}"), true, Some(5));
                                    cx.notify();
                                });
                            }
                        }
                    })),
            )
        });
    }

    pub(crate) fn song_history_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.app.controller.song_history.clone();
        window.open_dialog(cx, move |dialog, _w, cx| {
            let t = tokens(cx).clone();
            let list = div().id("song-history").h(px(380.0)).w_full().overflow_y_scroll().flex().flex_col().children(if rows.is_empty() {
                vec![div().p_2().text_color(t.dim).child("Nothing has played yet in this session.").into_any_element()]
            } else {
                rows.iter()
                    .map(|(song, site)| div().flex().flex_row().gap_4().py_1().child(div().flex_1().child(song.clone())).child(div().w(px(160.0)).text_color(t.dim).child(site.clone())).into_any_element())
                    .collect()
            });
            dialog.title("Song History").w(px(654.0)).child(list).footer(DialogFooter::new().child(Button::new("sh-close").label("Close").on_click(|_, window, cx| window.close_dialog(cx))))
        });
    }

    pub(crate) fn about_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.open_dialog(cx, move |dialog, _w, cx| {
            let t = tokens(cx).clone();
            dialog.title(identity::APP_NAME).w(px(447.0)).child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_size(px(20.0)).font_weight(FontWeight::BOLD).text_color(t.lit).child(format!("{} {}", identity::APP_NAME, identity::VERSION)))
                    .child("Browse and play internet radio from many directories.")
                    .child(div().text_color(t.dim).child("Audio by libmpv \u{b7} built in Rust \u{b7} stations from RadioBrowser."))
                    .child(div().text_color(t.dim).child("Apache License 2.0")),
            ).footer(DialogFooter::new().child(Button::new("ab-close").label("Close").on_click(|_, window, cx| window.close_dialog(cx))))
        });
    }

    pub(crate) fn options_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.app.controller.deps().host.clone();
        let key_input = cx.new(|cx| InputState::new(window, cx).placeholder("AudioAddict listen key"));
        let data_dir = self.app.themes_dir.parent().map(|p| p.display().to_string()).unwrap_or_default();
        let me = cx.entity();
        window.open_dialog(cx, move |dialog, _w, cx| {
            let t = tokens(cx).clone();
            let mut ids = host.ids();
            ids.retain(|i| i != "bookmarks" && i != "local");
            let mut rows: Vec<(String, String, bool)> = ids.iter().filter_map(|id| host.meta(id).map(|m| (id.clone(), m.title, host.is_enabled(id)))).collect();
            rows.sort_by_key(|(_, t, _)| t.to_lowercase());
            let list = div().flex().flex_col().gap_1().children(rows.into_iter().map(|(id, title, on)| {
                let (host, me, idc) = (host.clone(), me.clone(), id.clone());
                div().flex().flex_row().items_center().gap_2().child(div().flex_1().child(title)).child(Button::new(SharedString::from(format!("opt-{id}"))).label(if on { "On" } else { "Off" }).when(on, |b| b.primary()).on_click(move |_, _w, cx| {
                    host.set_enabled(&idc, !host.is_enabled(&idc));
                    me.update(cx, |this, cx| {
                        this.app.controller.refresh_services();
                        cx.notify();
                    });
                }))
            }));
            let (secret_input, me2) = (key_input.clone(), me.clone());
            let save_key = Button::new("opt-key").label("Save key").on_click(move |_, _w, cx| {
                let k = secret_input.read(cx).value().to_string();
                me2.update(cx, |this, cx| {
                    let r = this.app.controller.deps().settings.set("audioaddict_listen_key", serde_json::Value::String(k));
                    this.app.controller.set_status(if r.is_ok() { "Listen key saved" } else { "\u{26a0} The listen key could not be saved on this drive" }, r.is_err(), Some(4));
                    cx.notify();
                });
            });
            dialog.title("Options").w(px(680.0)).child(
                div().flex().flex_col().gap_3()
                    .child(div().font_weight(FontWeight::BOLD).child("Services"))
                    .child(list)
                    .child(div().font_weight(FontWeight::BOLD).child("AudioAddict listen key (stored in the data folder, never exported)"))
                    .child(div().flex().flex_row().gap_2().child(div().flex_1().child(Input::new(&key_input))).child(save_key))
                    .child(div().text_color(t.dim).child(format!("Data folder: {data_dir}"))),
            ).footer(DialogFooter::new().child(Button::new("op-close").label("Close").on_click(|_, window, cx| window.close_dialog(cx))))
        });
    }
}
