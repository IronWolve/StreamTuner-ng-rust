//! Preferences glue (plan 4.2, 4.15, 6.2): appearance, column visibility and widths, the wallpaper choice.

use super::RootView;
use gpui_kit::prelude::*;
use gpui_kit::Window;
use serde_json::{json, Value};
use st_ui::apply_theme;
use std::path::PathBuf;

/// The wallpaper choices that ship (settings value, menu label).
pub(crate) const WALLPAPERS: [(&str, &str); 4] = [("", "Theme default"), ("synthwave", "Synthwave (neon grid)"), ("vaporwave-1", "Vaporwave 1"), ("vaporwave-2", "Vaporwave 2")];

pub(crate) const IMAGE_SUFFIXES: [&str; 6] = ["png", "jpg", "jpeg", "webp", "bmp", "gif"];

/// Whether feed `cid` is the one the main window shows now (`current`), the only one whose columns, values and counts the
/// table holds.
pub(crate) fn feed_is_on_screen(cid: &str, current: Option<&str>) -> bool {
    current == Some(cid)
}

/// Favorites and Local hold stations saved from many services.
fn is_saved_feed(cid: &str) -> bool {
    cid == crate::list_providers::FAVORITES || cid == crate::list_providers::LOCAL
}

/// The extra fields a saved list offers: those of the services (in their order) that its stations carry a value for,
/// each key once, 32 at most. A field that any of them starts hidden starts hidden here.
fn pooled_extras(saved: &[&[st_core::Row]], services: &[Vec<st_core::ExtraColumn>]) -> Vec<st_core::ExtraColumn> {
    let used: std::collections::HashSet<&str> = saved.iter().flat_map(|rows| rows.iter()).flat_map(|r| r.extra.iter().map(|(k, _)| k.as_str())).collect();
    let mut out: Vec<st_core::ExtraColumn> = Vec::new();
    for column in services.iter().flatten() {
        if !used.contains(column.key.as_str()) {
            continue;
        }
        if let Some(i) = out.iter().position(|c| c.key == column.key) {
            out[i].shown &= column.shown;
        } else if out.len() < 32 {
            out.push(column.clone());
        }
    }
    out
}

/// The Source column: the title of the service a row came from, else of the one on screen. A saved station that never
/// recorded its service shows nothing.
fn source_title(row: &st_core::Row, titles: &std::collections::HashMap<String, String>, current: &str) -> String {
    let own = row.source.as_deref().filter(|s| titles.contains_key(*s));
    let id = if row.url.starts_with("audioaddict://") {
        "audioaddict"
    } else if let Some(own) = own {
        own
    } else if row.url.contains("opml.radiotime.com") && titles.contains_key("tunein") {
        "tunein"
    } else {
        current
    };
    if id == crate::list_providers::FAVORITES && row.source.is_none() {
        return String::new();
    }
    titles.get(id).cloned().unwrap_or_default()
}

impl RootView {
    pub(crate) fn put(&mut self, key: &str, v: Value) {
        match key {
            "show_album_art" => {
                if let Some(on) = v.as_bool() {
                    self.show_album_art = on;
                }
            }
            "wallpaper_dim" => {
                if let Some(dim) = v.as_i64() {
                    self.wallpaper_dim = dim.clamp(0, 90);
                }
            }
            _ => {}
        }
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
        self.theme_text_rgb = t.text;
        self.show_album_art = s.get_bool("show_album_art", true);
        self.wallpaper_dim = s.get_int("wallpaper_dim", 35).clamp(0, 90);
        let fam = s.get_str("app_font_family", "");
        // with no configured family Windows uses its own interface font; elsewhere `apply_theme` puts back the toolkit's own family
        let fam = if fam.is_empty() || !st_theme::valid_font_family(&fam) { cfg!(windows).then(|| "Segoe UI".to_string()) } else { Some(fam) };
        self.font_px = s.get_int("app_font_size", 14).clamp(8, 28) as f32;
        self.sync_wallpaper(cx);
        let wp = self.wallpaper_active();
        apply_theme(&t, wp, fam.as_deref(), self.font_px, cx);
        cx.refresh_windows();
    }

    /// Whether a picture is actually behind the panels. They stay opaque while one is only wanted or failed to load.
    pub(crate) fn wallpaper_active(&self) -> bool {
        self.wp.image.is_some()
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

    /// The list on screen mixes services: Favorites, Local or the results of a search of every service.
    pub(crate) fn feed_is_mixed(&self) -> bool {
        let view = &self.app.controller.view;
        view.current_service.as_deref().is_some_and(is_saved_feed) || (view.in_search && view.search_scope == crate::controller::SearchScope::AllSources)
    }

    /// The built-in fields the list on screen says it supplies; `None`: offer every one.
    fn declared_fields(&self) -> Option<Vec<String>> {
        if self.feed_is_mixed() {
            return None;
        }
        let cid = self.app.controller.view.current_service.as_deref()?;
        self.app.controller.deps().host.meta(cid).and_then(|m| m.fields)
    }

    /// The extra fields of the feed on screen.
    pub(crate) fn feed_extras(&self) -> Vec<st_core::ExtraColumn> {
        let deps = self.app.controller.deps();
        let Some(cid) = self.app.controller.view.current_service.as_deref() else { return Vec::new() };
        if !is_saved_feed(cid) {
            return deps.host.columns_for(cid);
        }
        let services: Vec<Vec<st_core::ExtraColumn>> = deps.host.ids().iter().filter(|id| !is_saved_feed(id) && deps.host.is_enabled(id)).map(|id| deps.host.columns_for(id)).collect();
        if cid == crate::list_providers::LOCAL {
            pooled_extras(&[&deps.local.rows()], &services)
        } else {
            pooled_extras(&[&deps.bookmarks.favorites(), &deps.bookmarks.history()], &services)
        }
    }

    /// Tell the Source column which services there are and which one is on screen.
    fn set_source_names(&self) {
        let host = &self.app.controller.deps().host;
        let titles: std::collections::HashMap<String, String> = host.ids().into_iter().filter_map(|id| host.meta(&id).map(|m| (id, m.title))).collect();
        let current = self.app.controller.view.current_service.clone().unwrap_or_default();
        st_ui::address::set_source_provider(std::sync::Arc::new(move |row: &st_core::Row| source_title(row, &titles, &current)));
    }

    /// The column keys the feed on screen offers: Station, the built-in fields its data really carries (its declaration,
    /// not what the loaded rows happen to hold), the URL, playlist type and source, and its extra fields.
    pub(crate) fn offered_keys(&self) -> Vec<(String, String)> {
        let declared = self.declared_fields();
        let mut out: Vec<(String, String)> = Vec::new();
        for c in st_ui::table::builtin_columns() {
            let key = st_ui::table::col_key(&c.col);
            if st_ui::table::ALWAYS_OFFERED.contains(&key.as_str()) || declared.as_ref().is_none_or(|d| d.contains(&key)) {
                out.push((key, c.label.clone()));
            }
        }
        for e in self.feed_extras() {
            out.push((format!("x:{}", e.key), e.label.clone()));
        }
        out
    }

    /// Every field the feed on screen offers as a column, with whether it shows now.
    pub(crate) fn field_choices(&self, cx: &gpui_kit::App) -> Vec<(String, String, bool)> {
        let shown = self.table.read(cx).shown_keys();
        self.offered_keys().into_iter().map(|(key, label)| { let on = key == "title" || shown.contains(&key); (key, label, on) }).collect()
    }

    /// The columns the user chose for one feed (`feed_columns[cid]`, column keys), if they chose any.
    fn feed_columns_for(&self, cid: &str) -> Option<Vec<String>> {
        let v = self.app.controller.deps().settings.get("feed_columns", &json!({}));
        v.get(cid).and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
    }

    /// The widths and order the user set for one feed (`feed_layout[cid]`); a feed with none yet starts from the layout
    /// saved before columns became per-feed (`ui_columns`), if any.
    fn feed_layout_for(&self, cid: &str) -> Option<(Vec<(String, f32)>, Vec<String>)> {
        let s = &self.app.controller.deps().settings;
        let all = s.get("feed_layout", &json!({}));
        let one = all.get(cid).cloned().or_else(|| {
            let old = s.get("ui_columns", &json!({}));
            if old.is_object() && !old.as_object().is_some_and(|m| m.is_empty()) { Some(old) } else { None }
        })?;
        let widths = one.get("widths").and_then(Value::as_object).map(|m| m.iter().filter_map(|(k, v)| v.as_i64().map(|w| (k.clone(), w as f32))).collect()).unwrap_or_default();
        let order = one.get("order").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
        Some((widths, order))
    }

    /// Give the table the columns, widths and order of the feed on screen (also when switching feeds).
    pub(crate) fn apply_feed_columns(&mut self, cx: &mut Context<Self>) {
        let cid = self.app.controller.view.current_service.clone();
        // a choice saved while the feed offered more (or before it declared its fields) keeps only what it offers now
        let offered: Vec<String> = self.offered_keys().into_iter().map(|(k, _)| k).collect();
        let chosen = cid.as_deref().and_then(|c| self.feed_columns_for(c)).map(|list| list.into_iter().filter(|k| offered.contains(k)).collect::<Vec<String>>());
        let layout = cid.as_deref().and_then(|c| self.feed_layout_for(c));
        let declared = self.declared_fields();
        let mixed = self.feed_is_mixed();
        self.mixed_seen = mixed;
        self.set_source_names();
        let extras = self.feed_extras();
        self.table.update(cx, |t, cx| {
            t.set_extra_columns(extras, cx);
            t.set_mixed(mixed, cx);
            t.set_offered(declared, cx);
            t.set_feed_columns(chosen, cx);
            t.reset_layout(cx);
            if let Some((widths, order)) = layout {
                t.set_order(&order, cx);
                t.set_widths(&widths, cx);
            }
        });
    }

    /// The current service's hidden extras from the settings. Which columns show, and their widths and order, belong to
    /// each feed (`apply_feed_columns`); the old global list of visible columns is no longer used.
    pub(crate) fn apply_columns_from_settings(&mut self, cx: &mut Context<Self>) {
        let hidden = self.app.controller.view.current_service.clone().map(|c| self.hidden_extra_for(&c)).unwrap_or_default();
        self.table.update(cx, |t, cx| t.set_hidden_extra(hidden, cx));
        self.apply_feed_columns(cx);
    }

    pub(crate) fn apply_hidden_extra(&mut self, cx: &mut Context<Self>) {
        let hidden = self.app.controller.view.current_service.clone().map(|c| self.hidden_extra_for(&c)).unwrap_or_default();
        self.table.update(cx, |t, cx| t.set_hidden_extra(hidden, cx));
    }

    /// Show or hide a column for the feed on screen (the Columns menu).
    pub(crate) fn toggle_column(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(cid) = self.app.controller.view.current_service.clone() else { return };
        self.toggle_column_for(&cid, key, cx);
    }

    /// Show or hide a column for feed `cid`. The choice belongs to that feed: it starts from the columns the table shows
    /// now and is saved as `feed_columns[cid]`. The table holds only the feed on screen, so a request for any other feed
    /// (a Fields box left open while the main window moved on) changes nothing rather than the wrong feed.
    pub(crate) fn toggle_column_for(&mut self, cid: &str, key: &str, cx: &mut Context<Self>) {
        if key == "title" || !feed_is_on_screen(cid, self.app.controller.view.current_service.as_deref()) {
            return;
        }
        let cid = cid.to_string();
        let mut keys: Vec<String> = self.table.read(cx).column_choices().into_iter().filter(|(_, _, shown)| *shown).map(|(k, _, _)| k).collect();
        if let Some(i) = keys.iter().position(|k| k == key) {
            keys.remove(i);
        } else {
            keys.push(key.to_string());
        }
        if !keys.iter().any(|k| k == "title") {
            keys.push("title".into());
        }
        let mut map = self.app.controller.deps().settings.get("feed_columns", &json!({})).as_object().cloned().unwrap_or_default();
        map.insert(cid, json!(keys));
        self.put("feed_columns", Value::Object(map));
        self.table.update(cx, |t, cx| t.set_feed_columns(Some(keys), cx));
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
            let mut chosen = s.get("feed_columns", &json!({})).as_object().cloned().unwrap_or_default();
            chosen.remove(&cid);
            self.put("feed_columns", Value::Object(chosen));
            let mut layouts = s.get("feed_layout", &json!({})).as_object().cloned().unwrap_or_default();
            layouts.remove(&cid);
            self.put("feed_layout", Value::Object(layouts));
        }
        self.table.update(cx, |t, cx| t.reset_columns(cx));
        self.app.controller.set_status("Columns reset for this feed", false, Some(3));
        cx.notify();
    }

    /// The title of the list on screen, for the Columns menu's heading.
    pub(crate) fn feed_title(&self) -> String {
        let cid = self.app.controller.view.current_service.as_deref();
        cid.and_then(|c| self.app.controller.deps().host.meta(c)).map(|m| m.title).unwrap_or_else(|| "this list".to_string())
    }

    /// Fit every shown column to its contents; the table reports the new widths, which are then saved.
    pub(crate) fn fit_columns(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.table.update(cx, |t, cx| t.fit_columns(window, cx));
        self.app.controller.set_status("Columns fitted to their contents", false, Some(3));
        cx.notify();
    }

    /// Save the widths and order of the feed on screen as that feed's own layout.
    pub(crate) fn save_column_widths(&mut self, cx: &mut Context<Self>) {
        let Some(cid) = self.app.controller.view.current_service.clone() else { return };
        let widths: serde_json::Map<String, Value> = self.table.read(cx).widths().into_iter().map(|(k, w)| (k, json!(w.round() as i64))).collect();
        let order = self.table.read(cx).order();
        let mut all = self.app.controller.deps().settings.get("feed_layout", &json!({})).as_object().cloned().unwrap_or_default();
        all.insert(cid, json!({ "order": order, "widths": widths }));
        self.put("feed_layout", Value::Object(all));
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
                self.put("wallpaper_enabled", Value::Bool(true));
                let label = if spec.is_empty() { "Theme default".to_string() } else { Self::wallpaper_label(spec) };
                self.app.controller.set_status(&format!("Wallpaper: {label}"), false, None);
            }
        }
        self.reapply_appearance(cx);
    }

    /// File picker for a custom image; the chosen file is copied into `themes/wallpapers/` (never over an earlier image) and its
    /// bare name stored.
    pub(crate) fn load_wallpaper_image(&mut self, cx: &mut Context<Self>) {
        self.pick_file(cx, |this, path, cx| {
            let ok_type = path.extension().and_then(|e| e.to_str()).is_some_and(|e| IMAGE_SUFFIXES.contains(&e.to_ascii_lowercase().as_str()));
            if !ok_type || path.file_name().and_then(|n| n.to_str()).is_none() {
                this.app.controller.set_status("\u{26a0} Choose a .png, .jpg, .jpeg, .webp, .bmp or .gif image", true, Some(5));
                cx.notify();
                return;
            }
            let dir: PathBuf = this.app.themes_dir.join("wallpapers");
            cx.spawn(async move |this, cx| {
                let res = cx.background_executor().spawn(async move { super::wallpaper::import_wallpaper(&path, &dir) }).await;
                let _ = this.update(cx, |this, cx| match res {
                    Ok(name) => this.set_wallpaper(Some(&name), cx),
                    Err(e) => {
                        this.app.controller.set_status(&format!("\u{26a0} {e}"), true, Some(6));
                        cx.notify();
                    }
                });
            })
            .detach();
        });
    }
}

#[cfg(test)]
include!("prefs.tests.rs");
