//! The Cache & Data tab.

use super::*;

impl OptionsView {
    pub(super) fn data_tab(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let r = self.root.read(cx);
        let data_dir = r.app.themes_dir.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let root = self.root.clone();
        let r5 = root.clone();
        let open_dir = data_dir.clone();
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
            .child(self.icon_settings(t, cx))
            .child(self.maintenance(t, cx))
            .child(self.backup(t, cx))
    }

    /// Station icons, the icon fetch threads and the stream buffer.
    fn icon_settings(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let r = self.root.read(cx);
        let mode = r.app.controller.deps().settings.get_str("station_icon_mode", "small");
        let mode = if ["off", "full", "small"].contains(&mode.as_str()) { mode } else { "small".to_string() };
        let threads = self.threads_track.preview;
        let buffer_secs = self.buffer_track.preview;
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
            .child(heading("Station icons"))
            .child(div().flex().flex_row().gap_2().child(seg("ic-off", "Off", "off", &mode, cx)).child(seg("ic-on", "On", "full", &mode, cx)).child(seg("ic-small", "Downscaled", "small", &mode, cx)))
            .child(hint(t, "Off \u{2014} use each service's own logo (no station-icon fetching). On \u{2014} cache a larger PNG icon (up to 1024 pixels). Downscaled \u{2014} cache a 64-pixel thumbnail (keeps the art at a fraction of the disk; a little one-time CPU per icon). Applies to newly-fetched icons \u{2014} use Clear icon cache below to re-fetch existing ones at the new size."))
            .child(heading("Icon fetch threads"))
            .child(div().flex().flex_row().items_center().gap_3().child(div().w(px(180.0)).child(Slider::new(&self.threads))).child(format!("{threads}")))
            .child(hint(t, "How many station icons download at once (4\u{2013}20). Higher fills icons in faster but uses more network at once; lower is gentler on slow links. Default 4."))
            .child(heading("Stream buffer"))
            .child(div().flex().flex_row().items_center().gap_3().child(div().w(px(180.0)).child(Slider::new(&self.buffer))).child(if buffer_secs == 0 { "0 s \u{2014} starts at once".to_string() } else { format!("{buffer_secs} s before it starts") }))
            .child(hint(t, "Seconds of a station collected before the sound starts (0-30). 0, the default, starts at once. A higher value gives a cushion against skipping while the app is busy or the connection is slow, but every station then starts that much later. After a dropout the player always collects 3 seconds before it resumes. It applies from the next station you play."))
    }

    fn maintenance(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let r = self.root.read(cx);
        let clearing = r.app.controller.cache_clearing;
        let icons_clearing = r.icons_clearing;
        let (r1, r2) = (self.root.clone(), self.root.clone());
        div()
            .flex()
            .flex_col()
            .gap_2()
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
                    .child(Button::new("clr-icons").label(if icons_clearing { "Clearing icon cache\u{2026}" } else { "Clear icon cache" }).disabled(icons_clearing).on_click(cx.listener(move |_this, _e, _w, cx| {
                        let started = r2.update(cx, |r, cx| {
                            if r.icons_clearing {
                                return None;
                            }
                            r.icons_clearing = true;
                            r.app.controller.data_msg = "Clearing icon cache\u{2026}".into();
                            cx.notify();
                            Some(r.icons.clone())
                        });
                        let Some(icons) = started else { return };
                        let root_weak = r2.downgrade();
                        cx.notify();
                        cx.spawn(async move |this, cx| {
                            let n = cx.background_executor().spawn(async move { icons.clear_all() }).await;
                            let msg = format!("Cleared {} icon-cache file(s).", st_core::compat::thousands(n as u64));
                            let _ = root_weak.update(cx, |r, cx| {
                                r.icons_clearing = false;
                                r.app.controller.data_msg = msg;
                                cx.notify();
                            });
                            let _ = this.update(cx, |this, cx| {
                                this.refresh_usage(cx);
                                cx.notify();
                            });
                        })
                        .detach();
                    }))),
            )
            .child(hint(t, "Cached station lists make relaunch instant; clearing just re-fetches them."))
    }

    fn backup(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let r = self.root.read(cx);
        let (busy, msg) = (r.app.controller.data_busy, r.app.controller.data_msg.clone());
        let (r3, r4) = (self.root.clone(), self.root.clone());
        div()
            .flex()
            .flex_col()
            .gap_2()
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
}
