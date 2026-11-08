//! Preferences glue (plan 4.2, 4.15, 6.2): appearance, column visibility and widths, the wallpaper choice.

use super::RootView;
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::{json, Value};
use st_ui::apply_theme;
use st_ui::table::BUILTIN_KEYS;
use std::path::PathBuf;

/// The wallpaper choices that ship (settings value, menu label).
pub(crate) const WALLPAPERS: [(&str, &str); 4] = [("", "Theme default"), ("synthwave", "Synthwave (neon grid)"), ("vaporwave-1", "Vaporwave 1"), ("vaporwave-2", "Vaporwave 2")];

pub(crate) const IMAGE_SUFFIXES: [&str; 6] = ["png", "jpg", "jpeg", "webp", "bmp", "gif"];

impl RootView {
    pub(crate) fn put(&self, key: &str, v: Value) {
        let _ = self.app.controller.deps().settings.set(key, v);
    }

    pub(crate) fn wallpaper_enabled(&self) -> bool {
        self.app.controller.deps().settings.get_bool("wallpaper_enabled", true)
    }

    pub(crate) fn wallpaper_image(&self) -> String {
        self.app.controller.deps().settings.get_str("wallpaper_image", "").trim().to_string()
    }

    /// Re-read theme, font and wallpaper settings and push them into the kit's theme.
    pub(crate) fn reapply_appearance(&mut self, cx: &mut Context<Self>) {
        let s = self.app.controller.deps().settings.clone();
        let t = st_theme::find(&self.themes, &s.get_str("theme", "dark"));
        self.theme_id = t.id.clone();
        let fam = s.get_str("app_font_family", "");
        // with no configured family Windows uses Segoe UI; elsewhere the system font stays
        let fam = if fam.is_empty() || !st_theme::valid_font_family(&fam) { cfg!(windows).then(|| "Segoe UI".to_string()) } else { Some(fam) };
        self.font_px = s.get_int("app_font_size", 14).clamp(8, 28) as f32;
        self.sync_wallpaper(cx);
        let wp = self.wallpaper_active();
        apply_theme(&t, wp, fam.as_deref(), self.font_px, cx);
        cx.refresh_windows();
    }

    /// Whether a wallpaper is wanted: the panels are 80 % opaque while one is shown or loading.
    pub(crate) fn wallpaper_active(&self) -> bool {
        self.wp.wanted.is_some()
    }

    pub(crate) fn set_theme(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(t) = self.themes.iter().find(|t| t.id == id).cloned() {
            self.put("theme", Value::String(id.to_string()));
            self.reapply_appearance(cx);
            let label = if t.group.is_some() { format!("{} \u{b7} {}", t.group.clone().unwrap_or_default(), t.name.clone().unwrap_or_default()) } else { t.label.clone() };
            self.app.controller.set_status(&format!("{label} theme"), false, None);
        }
    }

    // ---------------------------------------------------------------- columns

    fn hidden_extra_for(&self, cid: &str) -> Vec<String> {
        let v = self.app.controller.deps().settings.get("hidden_extra_columns", &json!({}));
        v.get(cid).and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
    }

    /// Visible built-ins, widths and the current service's hidden extras from the settings.
    pub(crate) fn apply_columns_from_settings(&mut self, cx: &mut Context<Self>) {
        let s = self.app.controller.deps().settings.clone();
        let names: Vec<String> = s.get("visible_columns", &json!([])).as_array().map(|a| a.iter().filter_map(|x| x.as_str()).filter(|n| BUILTIN_KEYS.contains(n)).map(str::to_string).collect()).unwrap_or_default();
        let widths: Vec<(String, f32)> = s.get("ui_columns", &json!({})).get("widths").and_then(Value::as_object).map(|m| m.iter().filter_map(|(k, v)| v.as_i64().map(|w| (k.clone(), w as f32))).collect()).unwrap_or_default();
        let hidden = self.app.controller.view.current_service.clone().map(|c| self.hidden_extra_for(&c)).unwrap_or_default();
        let order: Vec<String> = s.get("ui_columns", &json!({})).get("order").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        self.table.update(cx, |t, cx| {
            t.set_order(&order, cx);
            t.set_visible_columns(names, cx);
            t.set_widths(&widths, cx);
            t.set_hidden_extra(hidden, cx);
        });
    }

    pub(crate) fn apply_hidden_extra(&mut self, cx: &mut Context<Self>) {
        let hidden = self.app.controller.view.current_service.clone().map(|c| self.hidden_extra_for(&c)).unwrap_or_default();
        self.table.update(cx, |t, cx| t.set_hidden_extra(hidden, cx));
    }

    pub(crate) fn toggle_column(&mut self, key: &str, cx: &mut Context<Self>) {
        if key == "title" {
            return;
        }
        if let Some(extra) = key.strip_prefix("x:") {
            let Some(cid) = self.app.controller.view.current_service.clone() else { return };
            let mut hidden = self.hidden_extra_for(&cid);
            if let Some(i) = hidden.iter().position(|h| h == extra) {
                hidden.remove(i);
            } else {
                hidden.push(extra.to_string());
            }
            let mut map = self.app.controller.deps().settings.get("hidden_extra_columns", &json!({})).as_object().cloned().unwrap_or_default();
            map.insert(cid, json!(hidden));
            self.put("hidden_extra_columns", Value::Object(map));
            self.table.update(cx, |t, cx| t.set_hidden_extra(hidden, cx));
        } else {
            let choices = self.table.read(cx).column_choices();
            let mut names: Vec<String> = choices.iter().filter(|(k, _, shown)| !k.starts_with("x:") && *shown).map(|(k, _, _)| k.clone()).collect();
            if let Some(i) = names.iter().position(|n| n == key) {
                names.remove(i);
            } else {
                names.push(key.to_string());
            }
            if !names.iter().any(|n| n == "title") {
                names.push("title".into());
            }
            names.sort_by_key(|n| BUILTIN_KEYS.iter().position(|b| b == n).unwrap_or(99));
            self.put("visible_columns", json!(names));
            self.table.update(cx, |t, cx| t.set_visible_columns(names, cx));
        }
        cx.notify();
    }

    pub(crate) fn reset_columns(&mut self, cx: &mut Context<Self>) {
        let s = self.app.controller.deps().settings.clone();
        let _ = s.remove("visible_columns");
        let _ = s.remove("ui_columns");
        if let Some(cid) = self.app.controller.view.current_service.clone() {
            let mut map = s.get("hidden_extra_columns", &json!({})).as_object().cloned().unwrap_or_default();
            map.remove(&cid);
            self.put("hidden_extra_columns", Value::Object(map));
        }
        self.table.update(cx, |t, cx| t.reset_columns(cx));
        self.app.controller.set_status("Columns reset", false, Some(3));
        cx.notify();
    }

    pub(crate) fn save_column_widths(&mut self, cx: &mut Context<Self>) {
        let widths: serde_json::Map<String, Value> = self.table.read(cx).widths().into_iter().filter(|(k, _)| !k.starts_with("x:")).map(|(k, w)| (k, json!(w.round() as i64))).collect();
        let order = self.table.read(cx).order();
        self.put("ui_columns", json!({ "order": order, "widths": widths }));
    }

    // ---------------------------------------------------------------- wallpaper

    fn wallpaper_label(spec: &str) -> String {
        WALLPAPERS.iter().find(|(s, _)| *s == spec).map_or_else(|| spec.to_string(), |(_, l)| (*l).to_string())
    }

    /// `None` switches the wallpaper off; `Some(spec)` picks a shipped choice, the theme default (`""`) or a copied image.
    pub(crate) fn set_wallpaper(&mut self, spec: Option<&str>, cx: &mut Context<Self>) {
        match spec {
            None => {
                self.put("wallpaper_enabled", Value::Bool(false));
                self.app.controller.set_status("Wallpaper off", false, None);
            }
            Some(spec) => {
                self.put("wallpaper_image", Value::String(spec.to_string()));
                if !spec.is_empty() {
                    self.put("wallpaper_enabled", Value::Bool(true));
                }
                let label = if spec.is_empty() { "Theme default".to_string() } else { Self::wallpaper_label(spec) };
                self.app.controller.set_status(&format!("Wallpaper: {label}"), false, None);
            }
        }
        self.reapply_appearance(cx);
    }

    /// File picker for a custom image; the chosen file is copied into `themes/wallpapers/` and its bare name stored.
    pub(crate) fn load_wallpaper_image(&mut self, cx: &mut Context<Self>) {
        self.pick_file(cx, |this, path, cx| {
            let ok_type = path.extension().and_then(|e| e.to_str()).is_some_and(|e| IMAGE_SUFFIXES.contains(&e.to_ascii_lowercase().as_str()));
            let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_string).filter(|_| ok_type) else {
                this.app.controller.set_status("\u{26a0} Choose a .png, .jpg, .jpeg, .webp, .bmp or .gif image", true, Some(5));
                cx.notify();
                return;
            };
            let dir: PathBuf = this.app.themes_dir.join("wallpapers");
            let copied = std::fs::create_dir_all(&dir).and_then(|_| std::fs::copy(&path, dir.join(&name)));
            match copied {
                Ok(_) => this.set_wallpaper(Some(&name), cx),
                Err(e) => {
                    this.app.controller.set_status(&format!("\u{26a0} Could not copy the image: {e}"), true, Some(6));
                    cx.notify();
                }
            }
        });
    }
}
