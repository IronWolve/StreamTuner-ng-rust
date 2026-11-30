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

