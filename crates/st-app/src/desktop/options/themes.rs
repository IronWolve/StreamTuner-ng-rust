//! The Themes tab: theme, font and wallpaper.

use super::*;

impl OptionsView {
    pub(super) fn themes_tab(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.theme_section(t, cx))
            .child(self.font_section(t, cx))
            .child(self.wallpaper_section(t, cx))
    }

    fn theme_section(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let (root, me) = (self.root.clone(), cx.entity());
        let (cur_label, cur, themes_dir) = {
            let r = root.read(cx);
            (r.themes.iter().find(|x| x.id == r.theme_id).map(theme_label).unwrap_or_default(), r.theme_id.clone(), r.app.themes_dir.clone())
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
        let buttons = self.theme_buttons(&cur, themes_dir, cx);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading("Theme"))
            .child(div().flex().flex_row().child(theme_btn))
            .child(buttons)
            .child(hint(t, "Themes are small JSON files (ten colors). Export one, edit the colors in any text editor, then Import it back \u{2014} or drop a .json into the themes folder. Built-in themes can\u{2019}t be overwritten."))
    }

    /// Import, Export and the themes folder.
    fn theme_buttons(&self, cur: &str, themes_dir: std::path::PathBuf, cx: &mut Context<Self>) -> Div {
        let root = self.root.clone();
        let cur = cur.to_string();
        let (r1, r2, r3) = (root.clone(), root.clone(), root.clone());
        let (cur_for_export, dir_for_import, dir_open) = (cur.clone(), themes_dir.clone(), themes_dir.clone());
        div()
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
            })))
    }

    fn font_section(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let settings = self.root.read(cx).app.controller.deps().settings.clone();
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
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading("Font"))
            .child(div().flex().flex_row().items_center().gap_2().child(font_btn).child(step("fs-minus", "\u{2212}", -1, cx)).child(div().w(px(56.0)).flex().justify_center().child(format!("{size} px"))).child(step("fs-plus", "+", 1, cx)).child(reset))
            .child(hint(t, "Sets the font for the menus and the whole app \u{2014} pick any installed system font. System default clears it back to the OS font."))
    }

    fn wallpaper_section(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let settings = self.root.read(cx).app.controller.deps().settings.clone();
        let (root, me) = (self.root.clone(), cx.entity());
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
            .child(heading("Wallpaper"))
            .child(self.check("wp-on", "Show a wallpaper behind the station list", "wallpaper_enabled", true, cx))
            .child(div().flex().flex_row().items_center().gap_3().child("Wallpaper:").child(wp_btn).child("Dim:").child(div().w(px(110.0)).child(Slider::new(&self.dim))))
            .child(hint(t, &format!("{wp_status}  A higher Dim darkens it so the list stays readable.")))
    }
}
