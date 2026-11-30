//! The columns: what they are, which show, their widths and order, and the header drags that change them.

use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Col {
    Title,
    Genre,
    Bitrate,
    Format,
    Listeners,
    Votes,
    Country,
    Description,
    Playing,
    Url,
    Homepage,
    Listformat,
    Source,
    Extra(String),
}

#[derive(Debug, Clone)]
pub struct ColumnDef {
    pub col: Col,
    pub label: String,
    pub width: f32,
    pub numeric: bool,
}

pub fn builtin_columns() -> Vec<ColumnDef> {
    let d = |col, label: &str, width, numeric| ColumnDef { col, label: label.into(), width, numeric };
    vec![
        d(Col::Title, "Station", 230.0, false),
        d(Col::Genre, "Genre", 100.0, false),
        d(Col::Bitrate, "Bitrate", 60.0, true),
        d(Col::Format, "Codec", 60.0, false),
        d(Col::Listeners, "Listeners", 80.0, true),
        d(Col::Votes, "Votes", 65.0, true),
        d(Col::Country, "Country", 95.0, false),
        d(Col::Description, "Description", 200.0, false),
        d(Col::Playing, "Now Playing", 200.0, false),
        d(Col::Url, "URL", 320.0, false),
        d(Col::Homepage, "Website", 220.0, false),
        d(Col::Listformat, "Playlist", 70.0, false),
        d(Col::Source, "Source", 120.0, false),
    ]
}

/// Built-in column keys in table order (the names stored in `visible_columns`).
pub const BUILTIN_KEYS: [&str; 13] = ["title", "genre", "bitrate", "format", "listeners", "votes", "country", "description", "playing", "url", "homepage", "listformat", "source"];

/// Fields every feed offers, whatever it says it supplies.
pub const ALWAYS_OFFERED: [&str; 4] = ["title", "url", "listformat", "source"];

/// The settings name of a column: the plain name for built-ins, `x:<key>` for a provider's extra column.
pub fn col_key(c: &Col) -> String {
    match c {
        Col::Title => "title".into(),
        Col::Genre => "genre".into(),
        Col::Bitrate => "bitrate".into(),
        Col::Format => "format".into(),
        Col::Listeners => "listeners".into(),
        Col::Votes => "votes".into(),
        Col::Country => "country".into(),
        Col::Description => "description".into(),
        Col::Playing => "playing".into(),
        Col::Url => "url".into(),
        Col::Homepage => "homepage".into(),
        Col::Listformat => "listformat".into(),
        Col::Source => "source".into(),
        Col::Extra(k) => format!("x:{k}"),
    }
}

/// The index of the column a header dropped at `at` (pixels from the left of the columns) goes before: in the left half
/// of a column means before it, in the right half after it. Station stays first; the count means the end.
pub(super) fn boundary_at(widths: &[f32], at: f32) -> usize {
    let mut edge = 0.0;
    for (i, w) in widths.iter().enumerate() {
        if at < edge + w / 2.0 {
            return i.max(1);
        }
        edge += w;
    }
    widths.len()
}

/// The column behind a settings name (`genre`, `x:state`, ...).
pub fn col_from_key(key: &str) -> Option<Col> {
    let c = match key {
        "title" => Col::Title,
        "genre" => Col::Genre,
        "bitrate" => Col::Bitrate,
        "format" => Col::Format,
        "listeners" => Col::Listeners,
        "votes" => Col::Votes,
        "country" => Col::Country,
        "description" => Col::Description,
        "playing" => Col::Playing,
        "url" => Col::Url,
        "homepage" => Col::Homepage,
        "listformat" => Col::Listformat,
        "source" => Col::Source,
        other => Col::Extra(other.strip_prefix("x:")?.to_string()),
    };
    Some(c)
}

/// A built-in column's kind of value.
pub fn builtin_kind(c: &Col) -> FieldKind {
    match c {
        Col::Bitrate | Col::Listeners | Col::Votes => FieldKind::Number,
        _ => FieldKind::Text,
    }
}

/// An extra column's kind of value.
pub fn extra_kind(k: st_core::ExtraKind) -> FieldKind {
    match k {
        st_core::ExtraKind::Int | st_core::ExtraKind::Float => FieldKind::Number,
        st_core::ExtraKind::Date => FieldKind::Date,
        st_core::ExtraKind::Text => FieldKind::Text,
    }
}

/// Which columns have a value in at least one loaded row. Worked out when the rows change, so painting reads a flag
/// instead of scanning every row (a list can hold 100,000 and the table is painted every 40 ms while a station plays).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Populated {
    /// Any row at all: Station and URL have a value in every row.
    pub(super) any_row: bool,
    pub(super) genre: bool,
    pub(super) bitrate: bool,
    pub(super) format: bool,
    pub(super) listeners: bool,
    pub(super) votes: bool,
    pub(super) country: bool,
    pub(super) description: bool,
    pub(super) playing: bool,
    pub(super) homepage: bool,
    pub(super) listformat: bool,
    /// The keys of the provider's own fields that some row has a value for.
    pub(super) extra: HashSet<String>,
}

impl Populated {
    pub(super) fn of(rows: &[Row]) -> Populated {
        let mut p = Populated::default();
        p.add(rows);
        p
    }

    /// Take more rows in. A flag only turns on here, so rows that were appended need no look at the old ones.
    pub(super) fn add(&mut self, rows: &[Row]) {
        self.any_row |= !rows.is_empty();
        for r in rows {
            self.genre |= !r.genre.is_empty();
            self.bitrate |= r.bitrate > 0;
            self.format |= !r.format.is_empty();
            self.listeners |= r.listeners > 0;
            self.votes |= r.votes > 0;
            self.country |= !r.country.is_empty();
            self.description |= !r.description.is_empty();
            self.playing |= !r.playing.is_empty();
            self.homepage |= !r.homepage.is_empty();
            self.listformat |= !r.listformat.is_empty();
            for (k, v) in &r.extra {
                if !matches!(v, ExtraValue::Text(t) if t.is_empty()) && !self.extra.contains(k) {
                    self.extra.insert(k.clone());
                }
            }
        }
    }

    /// Does any loaded row have something in this column?
    pub(super) fn has(&self, c: &Col) -> bool {
        match c {
            Col::Title | Col::Url | Col::Source => self.any_row,
            Col::Homepage => self.homepage,
            Col::Listformat => self.listformat,
            Col::Genre => self.genre,
            Col::Bitrate => self.bitrate,
            Col::Format => self.format,
            Col::Listeners => self.listeners,
            Col::Votes => self.votes,
            Col::Country => self.country,
            Col::Description => self.description,
            Col::Playing => self.playing,
            Col::Extra(k) => self.extra.contains(k),
        }
    }
}

/// A column fitted to what it shows: the text, the cell's padding and border, between 48 and 460.
pub(super) fn fitted_width(need: f32) -> f32 {
    (need.ceil() + 23.0).clamp(48.0, 460.0)
}

/// The width of an extra column that is (re)created: the one it has now, else the feed's saved one, else 100.
pub(super) fn extra_width(key: &str, current: &[(String, f32)], saved: &[(String, f32)]) -> f32 {
    current.iter().chain(saved).find(|(k, _)| k == key).map_or(100.0, |(_, w)| *w)
}

/// Note a width the user has just given a column, so that it is the one a re-created column gets.
pub(super) fn remember_width(saved: &mut Vec<(String, f32)>, key: &str, width: f32) {
    match saved.iter_mut().find(|(k, _)| k == key) {
        Some((_, old)) => *old = width,
        None => saved.push((key.to_string(), width)),
    }
}

/// The columns shown now. `feed_cols` is the feed's own choice (Station always stays); without one the automatic set
/// applies: the settings' `visible_cols` (empty: every populated column except the URL, the playlist type and, unless
/// the list is `mixed` from several services, the source), the feed's `offered` fields, and the feed's own columns that
/// have values and are not hidden. `populated` says whether any row has a value.
#[allow(clippy::too_many_arguments)]
pub(super) fn visible_columns(columns: &[ColumnDef], feed_cols: Option<&[String]>, visible_cols: &[String], hidden_extra: &[String], extra: &[ExtraColumn], offered: Option<&[String]>, mixed: bool, populated: &dyn Fn(&Col) -> bool) -> Vec<ColumnDef> {
    if let Some(list) = feed_cols {
        return columns.iter().filter(|c| c.col == Col::Title || list.contains(&col_key(&c.col))).cloned().collect();
    }
    let starts_off = |col: &Col| matches!(col, Col::Url | Col::Listformat) || (*col == Col::Source && !mixed);
    columns
        .iter()
        .filter(|c| match &c.col {
            Col::Title => true,
            Col::Extra(k) => populated(&c.col) && !hidden_extra.contains(k) && extra.iter().find(|e| &e.key == k).is_none_or(|e| e.shown),
            col => {
                let name = col_key(col);
                let carried = ALWAYS_OFFERED.contains(&name.as_str()) || offered.is_none_or(|o| o.contains(&name));
                carried && if visible_cols.is_empty() { !starts_off(col) && populated(col) } else { visible_cols.contains(&name) }
            }
        })
        .cloned()
        .collect()
}

impl StationTable {
    /// Extra columns the user hid for this service (`hidden_extra_columns[cid]`, bare keys).
    pub fn set_hidden_extra(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
        self.hidden_extra = keys;
        cx.notify();
    }

    /// Which built-in fields the feed on screen really has; the automatic columns are limited to them.
    pub fn set_offered(&mut self, offered: Option<Vec<String>>, cx: &mut Context<Self>) {
        self.offered = offered;
        cx.notify();
    }

    pub fn set_mixed(&mut self, mixed: bool, cx: &mut Context<Self>) {
        self.mixed = mixed;
        cx.notify();
    }

    /// The columns the user chose for the feed on screen (`feed_columns[cid]`), or `None` for the automatic set.
    pub fn set_feed_columns(&mut self, cols: Option<Vec<String>>, cx: &mut Context<Self>) {
        self.feed_cols = cols;
        cx.notify();
    }

    /// The keys of the columns shown now.
    pub fn shown_keys(&self) -> Vec<String> {
        self.visible().iter().map(|c| col_key(&c.col)).collect()
    }

    /// Default widths and order for every column, keeping which columns are shown.
    pub fn reset_layout(&mut self, cx: &mut Context<Self>) {
        let defaults = builtin_columns();
        let mut ordered: Vec<ColumnDef> = Vec::new();
        for d in &defaults {
            if let Some(i) = self.columns.iter().position(|c| c.col == d.col) {
                ordered.push(self.columns.remove(i));
            }
        }
        ordered.append(&mut self.columns);
        self.columns = ordered;
        for c in &mut self.columns {
            c.width = defaults.iter().find(|d| d.col == c.col).map_or(100.0, |d| d.width);
        }
        self.width_hint.clear();
        self.order_hint.clear();
        cx.notify();
    }

    /// Every column the Columns menu lists: (key, label, shown now). Built-ins always; extras of the current service.
    pub fn column_choices(&self) -> Vec<(String, String, bool)> {
        let shown: Vec<String> = self.visible().iter().map(|c| col_key(&c.col)).collect();
        self.columns.iter().map(|c| (col_key(&c.col), c.label.clone(), shown.contains(&col_key(&c.col)))).collect()
    }

    /// Whether any loaded row has something in this column.
    pub fn field_has_data(&self, key: &str) -> bool {
        col_from_key(key).is_some_and(|c| self.list.has(&c))
    }

    /// Give every shown column the width its heading and cells need. The first 1000 rows of the list as shown are
    /// measured, which is enough to size a column and quick on a long list.
    pub fn fit_columns(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let theme = gpui_kit::component::Theme::global(cx);
        let (family, size) = (theme.font_family.clone(), theme.font_size);
        let measure = |text: &str, bold: bool| -> f32 {
            if text.is_empty() {
                return 0.0;
            }
            let line: SharedString = text.replace(['\n', '\r'], " ").into();
            let mut face = font(family.clone());
            if bold {
                face.weight = FontWeight::BOLD;
            }
            let run = TextRun { len: line.len(), font: face, color: Hsla::default(), background_color: None, underline: None, strikethrough: None };
            window.text_system().shape_line(line, size, &[run], None).width.into()
        };
        let mut widths = self.widths();
        for column in self.visible() {
            // the sort mark takes room beside the heading
            let mut need = measure(&format!("{} \u{25be}", column.label), true);
            let picture = if column.col == Col::Title { 22.0 } else { 0.0 };
            for &i in self.list.order.iter().take(1000) {
                let row = self.list.index.playing.get(&self.list.rows, i as usize);
                need = need.max(measure(&self.cell(row.as_ref(), &column.col), false) + picture);
            }
            let key = col_key(&column.col);
            if let Some((_, width)) = widths.iter_mut().find(|(k, _)| *k == key) {
                *width = fitted_width(need);
            }
        }
        self.set_widths(&widths, cx);
        cx.emit(TableEvent::ColumnsChanged);
    }

    /// Current widths by key, for `ui_columns`.
    pub fn widths(&self) -> Vec<(String, f32)> {
        self.columns.iter().map(|c| (col_key(&c.col), c.width)).collect()
    }

    pub fn set_widths(&mut self, w: &[(String, f32)], cx: &mut Context<Self>) {
        self.width_hint = w.to_vec();
        for c in &mut self.columns {
            if let Some((_, px)) = w.iter().find(|(k, _)| *k == col_key(&c.col)) {
                c.width = px.clamp(30.0, 3000.0);
            }
        }
        cx.notify();
    }

    /// Every column's key in its current order (built-ins and the feed's own fields), for the saved layout.
    pub fn order(&self) -> Vec<String> {
        self.columns.iter().map(|c| col_key(&c.col)).collect()
    }

    /// Apply a saved order. Columns it names come first in its order, the others follow in the order they have; Station
    /// stays first. A column that is created later (the feed's own fields) is placed by the same order.
    pub fn set_order(&mut self, keys: &[String], cx: &mut Context<Self>) {
        self.order_hint = keys.to_vec();
        self.apply_order();
        cx.notify();
    }

    pub(super) fn apply_order(&mut self) {
        if self.order_hint.is_empty() {
            return;
        }
        let mut rest: Vec<ColumnDef> = std::mem::take(&mut self.columns);
        let mut out: Vec<ColumnDef> = Vec::new();
        for k in &self.order_hint {
            if let Some(i) = rest.iter().position(|c| col_key(&c.col) == *k) {
                out.push(rest.remove(i));
            }
        }
        out.extend(rest);
        if let Some(i) = out.iter().position(|c| c.col == Col::Title) {
            let t = out.remove(i);
            out.insert(0, t);
        }
        self.columns = out;
    }

    /// A column's width as drawn: the last shown column also stretches to fill the pane, so that is the width a drag on
    /// its edge has to start from.
    pub(super) fn drawn_width(&self, key: &str) -> f32 {
        let vis = self.visible();
        let Some(i) = vis.iter().position(|c| col_key(&c.col) == key) else { return 100.0 };
        let w = vis[i].width;
        if i + 1 == vis.len() {
            let view: f32 = self.hscroll.bounds().size.width.into();
            let before: f32 = vis[..i].iter().map(|c| c.width).sum();
            w.max(view - before)
        } else {
            w
        }
    }

    /// Where a dragged column would be dropped for a mouse at window x: the index of the shown column it goes before
    /// (the count of columns means the end). Station stays first.
    pub(super) fn boundary_for(&self, widths: &[f32], x: f32) -> usize {
        let left: f32 = self.hscroll.bounds().origin.x.into();
        let scrolled: f32 = self.hscroll.offset().x.into();
        boundary_at(widths, x - left - scrolled)
    }

    /// Move a column to go before the shown column at `boundary` (or last). False when nothing changes.
    pub(super) fn drop_column(&mut self, key: &str, boundary: usize) -> bool {
        let vis = self.visible();
        let Some(from_v) = vis.iter().position(|c| col_key(&c.col) == key) else { return false };
        if key == "title" || boundary == from_v || boundary == from_v + 1 {
            return false;
        }
        let before = vis.get(boundary).map(|c| col_key(&c.col));
        let last = vis.last().map(|c| col_key(&c.col));
        let Some(from) = self.columns.iter().position(|c| col_key(&c.col) == key) else { return false };
        let moved = self.columns.remove(from);
        let to = match before {
            Some(k) => self.columns.iter().position(|c| col_key(&c.col) == k).unwrap_or(self.columns.len()),
            None => last.and_then(|k| self.columns.iter().position(|c| col_key(&c.col) == k)).map_or(self.columns.len(), |i| i + 1),
        };
        self.columns.insert(to.min(self.columns.len()), moved);
        self.order_hint = self.order();
        true
    }

    /// The mouse moved with the button held: widen or narrow the column, or carry a dragged header.
    pub(super) fn drag_to(&mut self, x: f32, cx: &mut Context<Self>) {
        self.drag_x = x;
        if let Some((_, x0, active)) = self.reorder.as_mut() {
            if !*active && (x - *x0).abs() > 6.0 {
                *active = true;
                self.suppress_click = true;
            }
        }
        if let Some((key, x0, w0)) = self.resizing.clone() {
            let w = (w0 + x - x0).clamp(30.0, 3000.0);
            if let Some(c) = self.columns.iter_mut().find(|c| col_key(&c.col) == key) {
                c.width = w;
            }
        }
        cx.notify();
    }

    /// The button was let go (anywhere): finish a resize or drop the dragged header.
    pub(super) fn drag_end(&mut self, x: f32, cx: &mut Context<Self>) {
        self.drag_x = x;
        if let Some((key, _, _)) = self.resizing.take() {
            if let Some(c) = self.columns.iter().find(|c| col_key(&c.col) == key) {
                remember_width(&mut self.width_hint, &key, c.width);
            }
            cx.emit(TableEvent::ColumnsChanged);
        }
        if let Some((key, _, active)) = self.reorder.take() {
            if active {
                let vis = self.visible();
                let last = vis.len().saturating_sub(1);
                let widths: Vec<f32> = vis.iter().enumerate().map(|(i, c)| if i == last { self.drawn_width(&col_key(&c.col)) } else { c.width }).collect();
                let boundary = self.boundary_for(&widths, x);
                if self.drop_column(&key, boundary) {
                    cx.emit(TableEvent::ColumnsChanged);
                }
            }
        }
        cx.notify();
    }

    /// Reset columns: default widths, order and automatic visibility.
    pub fn reset_columns(&mut self, cx: &mut Context<Self>) {
        let defaults = builtin_columns();
        let mut ordered: Vec<ColumnDef> = Vec::new();
        for d in &defaults {
            if let Some(i) = self.columns.iter().position(|c| c.col == d.col) {
                ordered.push(self.columns.remove(i));
            }
        }
        ordered.append(&mut self.columns);
        self.columns = ordered;
        for c in &mut self.columns {
            c.width = defaults.iter().find(|d| d.col == c.col).map_or(100.0, |d| d.width);
        }
        self.visible_cols.clear();
        self.hidden_extra.clear();
        self.feed_cols = None;
        self.width_hint.clear();
        self.order_hint.clear();
        cx.notify();
    }

    pub fn set_extra_columns(&mut self, extra: Vec<ExtraColumn>, cx: &mut Context<Self>) {
        // a column that was already there keeps its width; a new one takes the feed's saved width, or 100
        let kept: Vec<(String, f32)> = self.columns.iter().filter(|c| matches!(c.col, Col::Extra(_))).map(|c| (col_key(&c.col), c.width)).collect();
        self.extra = extra;
        self.columns.retain(|c| !matches!(c.col, Col::Extra(_)));
        for e in &self.extra {
            let key = format!("x:{}", e.key);
            let width = extra_width(&key, &kept, &self.width_hint);
            self.columns.push(ColumnDef { col: Col::Extra(e.key.clone()), label: e.label.clone(), width, numeric: matches!(e.kind, st_core::ExtraKind::Int | st_core::ExtraKind::Float) });
        }
        self.apply_order();
        self.list.narrow.numeric_extra = self.columns.iter().filter(|c| c.numeric && matches!(c.col, Col::Extra(_))).map(|c| c.col.clone()).collect();
        cx.notify();
    }

    /// `visible_columns` from the settings (empty: every populated column except the URL).
    pub fn set_visible_columns(&mut self, names: Vec<String>, cx: &mut Context<Self>) {
        self.visible_cols = names;
        cx.notify();
    }

    pub(super) fn visible(&self) -> Vec<ColumnDef> {
        visible_columns(&self.columns, self.feed_cols.as_deref(), &self.visible_cols, &self.hidden_extra, &self.extra, self.offered.as_deref(), self.mixed, &|c| self.list.has(c))
    }
}
