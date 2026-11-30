//! Favorites, History and Local stations (plan 5.6, 6.3, 6.10): row normalisation on load,
//! size budgets, mutations applied to memory first and rolled back when the save fails.

use crate::error::{Result, StoreError};
use crate::files::{with_schema, write_json, Files, Kind, Layout, Standing, SCHEMA};
use serde_json::{Map, Value};
use st_core::compat::{cut, strip, thousands};
use st_core::row::{clean_extra, station_rows, ExtraValue, Row};
use st_core::security::{contains_prem, redact_url, tokenized_url, valid_id, valid_url, MAX_ROWS, MAX_STORE_BYTES};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

pub const HISTORY_MAX: usize = 60;

struct SerializeExtraValue<'a>(&'a ExtraValue);

impl serde::Serialize for SerializeExtraValue<'_> {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> std::result::Result<S::Ok, S::Error> {
        match self.0 {
            ExtraValue::Text(s) => ser.serialize_str(s),
            ExtraValue::Int(i) => ser.serialize_i64(*i),
            ExtraValue::Float(f) => {
                if f.is_finite() {
                    ser.serialize_f64(*f)
                } else {
                    ser.serialize_unit()
                }
            }
        }
    }
}

struct SerializeExtra<'a>(&'a [(String, ExtraValue)]);

impl serde::Serialize for SerializeExtra<'_> {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        // Match Map::insert order and last-value-wins semantics even if duplicate keys exist.
        let mut map = ser.serialize_map(None)?;
        for (i, (k, _)) in self.0.iter().enumerate() {
            if self.0[..i].iter().any(|(prev, _)| prev == k) {
                continue;
            }
            let (_, v) = self.0.iter().rev().find(|(other, _)| other == k).unwrap();
            map.serialize_entry(k, &SerializeExtraValue(v))?;
        }
        map.end()
    }
}

/// Zero-allocation serializer emitting the exact same JSON fields and order as `Row::to_value`.
pub(crate) struct SerializeRow<'a>(pub &'a Row);

impl serde::Serialize for SerializeRow<'_> {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let r = self.0;
        let len = 13 + usize::from(!r.extra.is_empty()) + usize::from(r.source.is_some());
        let mut map = ser.serialize_map(Some(len))?;
        map.serialize_entry("url", &r.url)?;
        map.serialize_entry("title", &r.title)?;
        map.serialize_entry("genre", &r.genre)?;
        map.serialize_entry("country", &r.country)?;
        map.serialize_entry("format", &r.format)?;
        map.serialize_entry("description", &r.description)?;
        map.serialize_entry("playing", &r.playing)?;
        map.serialize_entry("listformat", &r.listformat)?;
        map.serialize_entry("homepage", &r.homepage)?;
        map.serialize_entry("favicon", &r.favicon)?;
        map.serialize_entry("bitrate", &r.bitrate)?;
        map.serialize_entry("votes", &r.votes)?;
        map.serialize_entry("listeners", &r.listeners)?;
        if !r.extra.is_empty() {
            map.serialize_entry("extra", &SerializeExtra(&r.extra))?;
        }
        if let Some(s) = &r.source {
            map.serialize_entry("_source", s)?;
        }
        map.end()
    }
}

pub(crate) struct SerializeRows<'a>(pub &'a [Row]);

impl serde::Serialize for SerializeRows<'_> {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = ser.serialize_seq(Some(self.0.len()))?;
        for row in self.0 {
            seq.serialize_element(&SerializeRow(row))?;
        }
        seq.end()
    }
}

struct BookmarksDoc<'a> {
    favorites: &'a [Row],
    history: &'a [Row],
}

impl serde::Serialize for BookmarksDoc<'_> {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = ser.serialize_map(Some(3))?;
        map.serialize_entry("schema", &SCHEMA)?;
        map.serialize_entry("favorites", &SerializeRows(self.favorites))?;
        map.serialize_entry("history", &SerializeRows(self.history))?;
        map.end()
    }
}

struct LocalDoc<'a> {
    stations: &'a [Row],
}

impl serde::Serialize for LocalDoc<'_> {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = ser.serialize_map(Some(2))?;
        map.serialize_entry("schema", &SCHEMA)?;
        map.serialize_entry("stations", &SerializeRows(self.stations))?;
        map.end()
    }
}

struct CountingWriter(usize);

impl std::io::Write for CountingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// UTF-8 length of the compact JSON of a row plus 512.
pub fn row_budget(row: &Row) -> u64 {
    let mut w = CountingWriter(0);
    let len = serde_json::to_writer(&mut w, &SerializeRow(row)).map_or(0, |()| w.0 as u64);
    len + 512
}

fn budget_of(rows: &[Row]) -> u64 {
    rows.iter().map(row_budget).sum()
}

/// Rewrite every `url` string value (depth <= 20) through `tokenized_url`; true if anything changed.
pub fn migrate_legacy_urls(v: &mut Value, depth: usize) -> bool {
    if depth > 20 {
        return false;
    }
    let mut changed = false;
    match v {
        Value::Object(m) => {
            for (k, x) in m.iter_mut() {
                match x {
                    Value::String(s) if k == "url" => {
                        if contains_prem(s.as_bytes()) {
                            let t = tokenized_url(s);
                            if &t != s {
                                *s = t;
                                changed = true;
                            }
                        }
                    }
                    Value::Object(_) | Value::Array(_) => {
                        changed |= migrate_legacy_urls(x, depth + 1);
                    }
                    _ => {}
                }
            }
        }
        Value::Array(a) => {
            for x in a.iter_mut() {
                if matches!(x, Value::Object(_) | Value::Array(_)) {
                    changed |= migrate_legacy_urls(x, depth + 1);
                }
            }
        }
        _ => {}
    }
    changed
}

fn assert_writable(files: &Files, name: &str) -> Result<()> {
    if files.is_protected(name) {
        return Err(StoreError::msg(format!("{name}.json is unreadable and was preserved; refusing to replace it.")));
    }
    Ok(())
}

/// Load a list file, apply the legacy-URL rewrite (saving at once when it changed).
fn load_object(files: &Files, name: &str, kind: Kind, errors: &mut Vec<String>) -> Option<Value> {
    let obj = files.load(name, kind, errors)?;
    let mut v = Value::Object(obj);
    if migrate_legacy_urls(&mut v, 0) {
        if let Err(e) = files.save(name, v.clone(), Layout::Pretty, MAX_STORE_BYTES) {
            files.protect(name);
            errors.push(format!("{name}.json migration failed; the original file was preserved: {e}"));
            return None;
        }
    }
    Some(v)
}

fn values(rows: &[Row]) -> Value {
    Value::Array(rows.iter().map(Row::to_value).collect())
}

fn normalise(row: &Row) -> Option<Row> {
    let url = tokenized_url(strip(&row.url));
    if !valid_url(&url, true, false, false) {
        return None;
    }
    let title_cut = cut(&row.title, 4096);
    let title_trimmed = strip(&title_cut);
    let title = if title_trimmed.is_empty() { redact_url(&url) } else { title_trimmed.to_string() };
    let homepage = if valid_url(&row.homepage, false, true, false) { row.homepage.clone() } else { String::new() };
    let favicon = if valid_url(&row.favicon, false, true, false) { row.favicon.clone() } else { String::new() };
    let extra = if row.extra.is_empty() {
        Vec::new()
    } else {
        let mut m = Map::new();
        for (k, v) in &row.extra {
            m.insert(k.clone(), v.to_value());
        }
        clean_extra(Some(&Value::Object(m)), None)
    };
    let mut source = row.source.as_ref().filter(|s| valid_id(s)).cloned();
    if url.starts_with("audioaddict://") {
        source = Some("audioaddict".into());
    }
    Some(Row {
        url,
        title,
        genre: cut(&row.genre, 4096),
        country: cut(&row.country, 4096),
        format: cut(&row.format, 4096),
        description: cut(&row.description, 4096),
        playing: cut(&row.playing, 4096),
        listformat: cut(&row.listformat, 4096),
        homepage,
        favicon,
        bitrate: row.bitrate.min(i32::MAX as u32),
        votes: row.votes.min(i32::MAX as u32),
        listeners: row.listeners.min(i32::MAX as u32),
        extra,
        source,
    })
}

struct BState {
    favorites: Arc<Vec<Row>>,
    history: Arc<Vec<Row>>,
    fav_urls: HashSet<String>,
    /// Sum of `row_budget` over `favorites`, kept in step with every change so a save does not re-encode them.
    fav_budget: u64,
}

/// A merge plan computed off-thread; valid only while the lists it was computed from are unchanged.
pub struct BookmarkPlan {
    baseline_fav: Arc<Vec<Row>>,
    baseline_hist: Arc<Vec<Row>>,
    cand_fav: Arc<Vec<Row>>,
    cand_hist: Arc<Vec<Row>>,
    cand_fav_budget: u64,
    pub favorites_added: usize,
    pub history_added: usize,
    pub changed: bool,
}

#[derive(Clone)]
pub struct Bookmarks {
    files: Files,
    state: Arc<Mutex<BState>>,
}

impl Bookmarks {
    pub fn load(files: &Files, errors: &mut Vec<String>) -> Bookmarks {
        let mut favorites = Vec::new();
        let mut history = Vec::new();
        if let Some(v) = load_object(files, "bookmarks", Kind::Bookmarks, errors) {
            if let Some(f) = v.get("favorites") {
                favorites = station_rows(f, false, None, None, None);
            }
            if let Some(h) = v.get("history") {
                history = station_rows(h, false, None, None, None);
                history.truncate(HISTORY_MAX);
            }
        }
        let fav_urls = favorites.iter().map(|r| r.url.clone()).collect();
        let fav_budget = budget_of(&favorites);
        let state = BState { favorites: Arc::new(favorites), history: Arc::new(history), fav_urls, fav_budget };
        Bookmarks { files: files.clone(), state: Arc::new(Mutex::new(state)) }
    }

    /// The kept sum of favourite budgets (a test hook: it must equal the sum computed from `favorites()`).
    #[doc(hidden)]
    pub fn fav_budget(&self) -> u64 {
        self.state.lock().unwrap().fav_budget
    }

    /// Whether `bookmarks.json` is what these lists hold.
    pub fn standing(&self) -> Standing {
        self.files.standing("bookmarks")
    }

    pub fn favorites(&self) -> Arc<Vec<Row>> {
        self.state.lock().unwrap().favorites.clone()
    }

    pub fn history(&self) -> Arc<Vec<Row>> {
        self.state.lock().unwrap().history.clone()
    }

    pub fn is_favorite(&self, url: &str) -> bool {
        self.state.lock().unwrap().fav_urls.contains(url)
    }

    /// `fav_budget` is the budget of `fav`: the size estimate is that number plus the (at most 60) history rows,
    /// the same total as encoding every row. The document is built where it is written, from these two lists,
    /// which are never changed (a later change makes new lists), so the caller does not walk the favourites.
    fn save(&self, fav: &Arc<Vec<Row>>, fav_budget: u64, hist: &Arc<Vec<Row>>) -> Result<()> {
        let est = 4096 + fav_budget + budget_of(hist);
        if est > MAX_STORE_BYTES {
            return Err(StoreError::msg(format!(
                "Favorites and History would exceed the supported {}-byte storage limit",
                thousands(MAX_STORE_BYTES)
            )));
        }
        let (fav_v, hist_v) = (fav.clone(), hist.clone());
        let (fav_w, hist_w) = (fav.clone(), hist.clone());
        self.files.save_streamed(
            "bookmarks",
            move || with_schema(vec![("favorites", values(&fav_v)), ("history", values(&hist_v))]),
            move |w, layout| write_json(w, &BookmarksDoc { favorites: &fav_w, history: &hist_w }, layout),
            Layout::Pretty,
            MAX_STORE_BYTES,
        )
    }

    /// Append a favourite unless its URL is already saved.
    pub fn add(&self, row: &Row) -> Result<()> {
        assert_writable(&self.files, "bookmarks")?;
        let Some(row) = normalise(row) else { return Ok(()) };
        let mut g = self.state.lock().unwrap();
        if g.fav_urls.contains(&row.url) {
            return Ok(());
        }
        if g.favorites.len() >= MAX_ROWS {
            return Err(StoreError::msg(format!("Favorites supports at most {} stations", thousands(MAX_ROWS as u64))));
        }
        let budget = g.fav_budget + row_budget(&row);
        let mut next = (*g.favorites).clone();
        next.push(row.clone());
        let next = Arc::new(next);
        self.save(&next, budget, &g.history)?;
        g.fav_urls.insert(row.url);
        g.favorites = next;
        g.fav_budget = budget;
        Ok(())
    }

    /// Merge several rows (no clobber); returns how many were added.
    pub fn add_many(&self, rows: Vec<Row>) -> Result<usize> {
        assert_writable(&self.files, "bookmarks")?;
        let mut seen_in = HashSet::with_capacity(rows.len());
        let normalised: Vec<Row> = rows
            .iter()
            .filter_map(normalise)
            .filter(|r| seen_in.insert(r.url.clone()))
            .collect();
        if normalised.is_empty() {
            return Ok(0);
        }
        for _ in 0..5 {
            let (baseline_fav, fav_budget) = {
                let g = self.state.lock().unwrap();
                (g.favorites.clone(), g.fav_budget)
            };
            let mut have: HashSet<String> = baseline_fav.iter().map(|r| r.url.clone()).collect();
            let mut additions = Vec::new();
            for r in &normalised {
                if have.insert(r.url.clone()) {
                    additions.push(r.clone());
                }
            }
            if additions.is_empty() {
                return Ok(0);
            }
            if baseline_fav.len() + additions.len() > MAX_ROWS {
                return Err(StoreError::msg(format!(
                    "Favorites import would exceed {} stations; {} are already saved",
                    thousands(MAX_ROWS as u64),
                    thousands(baseline_fav.len() as u64)
                )));
            }
            let n = additions.len();
            let budget = fav_budget + budget_of(&additions);
            if 4096 + budget > MAX_STORE_BYTES {
                return Err(StoreError::msg(format!(
                    "Favorites and History would exceed the supported {}-byte storage limit",
                    thousands(MAX_STORE_BYTES)
                )));
            }
            let mut cand = Vec::with_capacity(baseline_fav.len() + n);
            cand.extend(baseline_fav.iter().cloned());
            cand.extend(additions);
            let cand = Arc::new(cand);

            let mut g = self.state.lock().unwrap();
            if !Arc::ptr_eq(&g.favorites, &baseline_fav) {
                continue;
            }
            assert_writable(&self.files, "bookmarks")?;
            self.save(&cand, budget, &g.history)?;
            g.fav_urls = have;
            g.favorites = cand;
            g.fav_budget = budget;
            return Ok(n);
        }
        Err(StoreError::msg("Favorites kept changing during import; please try again."))
    }

    pub fn remove(&self, url: &str) -> Result<()> {
        assert_writable(&self.files, "bookmarks")?;
        let mut g = self.state.lock().unwrap();
        if !g.fav_urls.contains(url) {
            return Ok(());
        }
        let mut gone = 0u64;
        let next: Vec<Row> = g
            .favorites
            .iter()
            .filter(|r| {
                if r.url == url {
                    gone += row_budget(r);
                    false
                } else {
                    true
                }
            })
            .cloned()
            .collect();
        let budget = g.fav_budget.saturating_sub(gone);
        let next = Arc::new(next);
        self.save(&next, budget, &g.history)?;
        g.fav_urls.remove(url);
        g.favorites = next;
        g.fav_budget = budget;
        Ok(())
    }

    /// Toggle; returns the new favourite state.
    pub fn toggle(&self, row: &Row) -> Result<bool> {
        assert_writable(&self.files, "bookmarks")?;
        let Some(row) = normalise(row) else { return Ok(false) };
        let mut g = self.state.lock().unwrap();
        if g.fav_urls.contains(&row.url) {
            let mut gone = 0u64;
            let next: Vec<Row> = g
                .favorites
                .iter()
                .filter(|r| {
                    if r.url == row.url {
                        gone += row_budget(r);
                        false
                    } else {
                        true
                    }
                })
                .cloned()
                .collect();
            let budget = g.fav_budget.saturating_sub(gone);
            let next = Arc::new(next);
            self.save(&next, budget, &g.history)?;
            g.fav_urls.remove(&row.url);
            g.favorites = next;
            g.fav_budget = budget;
            Ok(false)
        } else {
            if g.favorites.len() >= MAX_ROWS {
                return Err(StoreError::msg(format!("Favorites supports at most {} stations", thousands(MAX_ROWS as u64))));
            }
            let budget = g.fav_budget + row_budget(&row);
            let mut next = (*g.favorites).clone();
            next.push(row.clone());
            let next = Arc::new(next);
            self.save(&next, budget, &g.history)?;
            g.fav_urls.insert(row.url);
            g.favorites = next;
            g.fav_budget = budget;
            Ok(true)
        }
    }

    /// Stamp a derived favicon on a saved favourite that had none.
    pub fn set_favicon(&self, url: &str, favicon: &str) -> Result<()> {
        if !valid_url(favicon, false, true, false) {
            return Ok(());
        }
        let mut g = self.state.lock().unwrap();
        let Some(index) = g.favorites.iter().position(|r| r.url == url && r.favicon.is_empty()) else { return Ok(()) };
        let mut next = g.favorites.clone();
        let r = &mut Arc::make_mut(&mut next)[index];
        let before = row_budget(r);
        r.favicon = favicon.to_string();
        let budget = g.fav_budget.saturating_sub(before) + row_budget(r);
        self.save(&next, budget, &g.history)?;
        g.favorites = next;
        g.fav_budget = budget;
        Ok(())
    }

    /// Put a played station at the front of History (newest first, max 60, one entry per URL).
    pub fn add_history(&self, row: &Row) -> Result<()> {
        assert_writable(&self.files, "bookmarks")?;
        let Some(row) = normalise(row) else { return Ok(()) };
        let mut g = self.state.lock().unwrap();
        let mut next: Vec<Row> = g.history.iter().filter(|r| r.url != row.url).cloned().collect();
        next.insert(0, row);
        next.truncate(HISTORY_MAX);
        let next = Arc::new(next);
        self.save(&g.favorites, g.fav_budget, &next)?;
        g.history = next;
        Ok(())
    }

    /// List view of a category; the live `playing` value is cleared and `search` filters titles.
    pub fn list(&self, category: &str, search: Option<&str>) -> Vec<Row> {
        let src = {
            let g = self.state.lock().unwrap();
            if category == "History" { g.history.clone() } else { g.favorites.clone() }
        };
        let needle = search.filter(|s| !s.is_empty()).map(str::to_lowercase);
        src.iter()
            .filter(|r| needle.as_ref().is_none_or(|n| r.title.to_lowercase().contains(n)))
            .map(|r| Row { playing: String::new(), ..r.clone() })
            .collect()
    }

    /// Plan a backup merge: favourites no-clobber, history prepended and trimmed to 60.
    pub fn prepare_import(&self, favorites: &Value, history: &Value) -> Result<BookmarkPlan> {
        let (bf, bh, bf_budget) = {
            let g = self.state.lock().unwrap();
            (g.favorites.clone(), g.history.clone(), g.fav_budget)
        };
        let mut have: HashSet<String> = bf.iter().map(|r| r.url.clone()).collect();
        if favorites.as_array().is_some_and(|a| a.len() > MAX_ROWS) {
            return Err(StoreError::msg(format!("Favorites import exceeds {} rows", thousands(MAX_ROWS as u64))));
        }
        if history.as_array().is_some_and(|a| a.len() > MAX_ROWS) {
            return Err(StoreError::msg(format!("History import exceeds {} rows", thousands(MAX_ROWS as u64))));
        }
        let mut additions = Vec::new();
        for r in station_rows(favorites, false, None, None, None) {
            if have.insert(r.url.clone()) {
                additions.push(r);
            }
        }
        if bf.len() + additions.len() > MAX_ROWS {
            return Err(StoreError::msg(format!(
                "Favorites import would exceed {} stations; {} are already saved",
                thousands(MAX_ROWS as u64),
                thousands(bf.len() as u64)
            )));
        }
        let have_hist: HashSet<&str> = bh.iter().map(|r| r.url.as_str()).collect();
        let fresh: Vec<Row> = station_rows(history, false, None, None, None).into_iter().filter(|r| !have_hist.contains(r.url.as_str())).collect();
        let cand_hist: Vec<Row> = if fresh.is_empty() { (*bh).clone() } else { fresh.iter().chain(bh.iter()).take(HISTORY_MAX).cloned().collect() };
        let cand_fav: Vec<Row> = bf.iter().cloned().chain(additions.iter().cloned()).collect();
        let changed = !additions.is_empty() || !fresh.is_empty();
        let cand_fav_budget = bf_budget + budget_of(&additions);
        if changed && 4096 + cand_fav_budget + budget_of(&cand_hist) > MAX_STORE_BYTES {
            return Err(StoreError::msg(format!(
                "Favorites and History would exceed the supported {}-byte storage limit",
                thousands(MAX_STORE_BYTES)
            )));
        }
        Ok(BookmarkPlan {
            favorites_added: additions.len(),
            history_added: fresh.len().min(HISTORY_MAX),
            changed,
            cand_fav: Arc::new(cand_fav),
            cand_hist: Arc::new(cand_hist),
            cand_fav_budget,
            baseline_fav: bf,
            baseline_hist: bh,
        })
    }

    /// Whether the file can be replaced; an error while it is kept as found because it could not be read.
    pub fn check_writable(&self) -> Result<()> {
        assert_writable(&self.files, "bookmarks")
    }

    /// Apply a plan if the lists it was computed from are unchanged; false means re-plan.
    pub fn apply_import_plan(&self, plan: &BookmarkPlan) -> Result<bool> {
        let mut g = self.state.lock().unwrap();
        if !Arc::ptr_eq(&g.favorites, &plan.baseline_fav) || !Arc::ptr_eq(&g.history, &plan.baseline_hist) {
            return Ok(false);
        }
        if !plan.changed {
            return Ok(true);
        }
        assert_writable(&self.files, "bookmarks")?;
        self.save(&plan.cand_fav, plan.cand_fav_budget, &plan.cand_hist)?;
        g.fav_urls = plan.cand_fav.iter().map(|r| r.url.clone()).collect();
        g.favorites = plan.cand_fav.clone();
        g.fav_budget = plan.cand_fav_budget;
        g.history = plan.cand_hist.clone();
        Ok(true)
    }
}

/// A merge plan for Local stations.
pub struct LocalPlan {
    baseline: Arc<Vec<Row>>,
    cand: Arc<Vec<Row>>,
    budget: u64,
    pub added: usize,
}

struct LocalState {
    rows: Arc<Vec<Row>>,
    budget: u64,
}

#[derive(Clone)]
pub struct LocalStations {
    files: Files,
    state: Arc<Mutex<LocalState>>,
}

impl LocalStations {
    pub fn load(files: &Files, errors: &mut Vec<String>) -> LocalStations {
        let rows = load_object(files, "local", Kind::Local, errors)
            .and_then(|v| v.get("stations").map(|s| station_rows(s, false, None, None, None)))
            .unwrap_or_default();
        let budget = budget_of(&rows);
        LocalStations { files: files.clone(), state: Arc::new(Mutex::new(LocalState { rows: Arc::new(rows), budget })) }
    }

    /// Whether `local.json` is what this list holds.
    pub fn standing(&self) -> Standing {
        self.files.standing("local")
    }

    pub fn rows(&self) -> Arc<Vec<Row>> {
        self.state.lock().unwrap().rows.clone()
    }

    fn check_size(budget: u64) -> Result<()> {
        if 4096 + budget > MAX_STORE_BYTES {
            return Err(StoreError::msg("Local stations would exceed the supported storage limit"));
        }
        Ok(())
    }

    fn save(&self, rows: &Arc<Vec<Row>>, budget: u64) -> Result<()> {
        Self::check_size(budget)?;
        let rows_v = rows.clone();
        let rows_w = rows.clone();
        self.files.save_streamed(
            "local",
            move || with_schema(vec![("stations", values(&rows_v))]),
            move |w, layout| write_json(w, &LocalDoc { stations: &rows_w }, layout),
            Layout::Pretty,
            MAX_STORE_BYTES,
        )
    }

    /// Add or replace (by URL) one station; the new row moves to the end.
    pub fn add(&self, row: &Row) -> Result<Row> {
        assert_writable(&self.files, "local")?;
        let row = normalise(row).ok_or_else(|| StoreError::msg("A supported network stream URL is required"))?;
        let mut g = self.state.lock().unwrap();
        let old = g.rows.iter().find(|r| r.url == row.url);
        if old.is_none() && g.rows.len() >= MAX_ROWS {
            return Err(StoreError::msg(format!("Local supports at most {} stations", thousands(MAX_ROWS as u64))));
        }
        let budget = g.budget.saturating_sub(old.map_or(0, row_budget)) + row_budget(&row);
        let mut next: Vec<Row> = g.rows.iter().filter(|r| r.url != row.url).cloned().collect();
        next.push(row.clone());
        let next = Arc::new(next);
        self.save(&next, budget)?;
        *g = LocalState { rows: next, budget };
        Ok(row)
    }

    pub fn remove(&self, url: &str) -> Result<()> {
        assert_writable(&self.files, "local")?;
        let mut g = self.state.lock().unwrap();
        let Some(old) = g.rows.iter().find(|r| r.url == url) else { return Ok(()) };
        let budget = g.budget.saturating_sub(row_budget(old));
        let next = Arc::new(g.rows.iter().filter(|r| r.url != url).cloned().collect());
        self.save(&next, budget)?;
        *g = LocalState { rows: next, budget };
        Ok(())
    }

    pub fn list(&self, search: Option<&str>) -> Vec<Row> {
        let rows = self.rows();
        let needle = search.filter(|s| !s.is_empty()).map(str::to_lowercase);
        rows.iter().filter(|r| needle.as_ref().is_none_or(|n| r.title.to_lowercase().contains(n))).cloned().collect()
    }

    pub fn prepare_many(&self, rows: &Value) -> Result<LocalPlan> {
        let (baseline, budget) = {
            let g = self.state.lock().unwrap();
            (g.rows.clone(), g.budget)
        };
        if rows.as_array().is_some_and(|a| a.len() > MAX_ROWS) {
            return Err(StoreError::msg(format!("Local import exceeds {} rows", thousands(MAX_ROWS as u64))));
        }
        let have: HashSet<&str> = baseline.iter().map(|r| r.url.as_str()).collect();
        let additions: Vec<Row> = station_rows(rows, false, None, None, None).into_iter().filter(|r| !have.contains(r.url.as_str())).collect();
        if baseline.len() + additions.len() > MAX_ROWS {
            return Err(StoreError::msg(format!(
                "Local import would exceed {} stations; {} are already saved",
                thousands(MAX_ROWS as u64),
                thousands(baseline.len() as u64)
            )));
        }
        let budget = budget + budget_of(&additions);
        let added = additions.len();
        // refused while planning: a backup import must not save Favorites and then find that Local cannot take its part
        if added > 0 {
            Self::check_size(budget)?;
        }
        let cand = baseline.iter().cloned().chain(additions).collect();
        Ok(LocalPlan { added, cand: Arc::new(cand), baseline, budget })
    }

    /// Whether the file can be replaced; an error while it is kept as found because it could not be read.
    pub fn check_writable(&self) -> Result<()> {
        assert_writable(&self.files, "local")
    }

    pub fn apply_many_plan(&self, plan: &LocalPlan) -> Result<bool> {
        let mut g = self.state.lock().unwrap();
        if !Arc::ptr_eq(&g.rows, &plan.baseline) {
            return Ok(false);
        }
        if plan.added == 0 {
            return Ok(true);
        }
        assert_writable(&self.files, "local")?;
        self.save(&plan.cand, plan.budget)?;
        *g = LocalState { rows: plan.cand.clone(), budget: plan.budget };
        Ok(true)
    }
}

#[cfg(test)]
include!("lists.tests.rs");
