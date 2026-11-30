//! The station table (plan 4.9): a virtualised list with its own header, sort, filter and selection. Row identity is the
//! station URL; a permutation `order` maps displayed rows to `rows`, rebuilt when the data, sort or filter change.

use crate::theme::tokens;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::rc::Rc;
use st_core::compat::thousands;
use st_core::{ExtraColumn, ExtraValue, Row};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

pub const ROW_HEIGHT: f32 = 30.0;
pub const HEADER_HEIGHT: f32 = 30.0;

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

pub enum TableEvent {
    /// Double-click or Enter on a row.
    Activate(Row),
    /// Right-click on a row at a window position.
    Context(Row, Point<Pixels>),
    Selected(Option<Row>),
    /// A single mouse click on a row (not keyboard navigation): the status line shows its details.
    Clicked(Row),
    /// A header edge drag ended: the widths changed and should be saved.
    ColumnsChanged,
    /// Plain Space: play the selected station, or stop the one playing.
    Space,
    /// Delete: remove the selected station from Local or from Favorites.
    Delete,
    /// A list or a query that was prepared away from the screen is now shown: `counts` speaks of it.
    Narrowed,
}

pub type FavFn = Arc<dyn Fn(&str) -> bool + Send + Sync>;
/// Builds the right-click menu of a row.
pub type MenuFn = Rc<dyn Fn(PopupMenu, &Row, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;
/// The icon of a row, asked for only while the row is painted; `None` shows no icon.
pub type IconFn = Arc<dyn Fn(&Row) -> Option<Arc<RenderImage>> + Send + Sync>;
/// A short stand-in (the service's mark) drawn when a row has no picture yet.
pub type MarkFn = Arc<dyn Fn(&Row) -> Option<String> + Send + Sync>;
/// Builds the right-click menu of the header (the hidden-columns menu).
pub type HeaderMenuFn = Rc<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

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

/// A moment as the machine writes it (`2026-11-06T18:02:59Z`, or `2026-11-06 18:02:59` in UTC), if it reads as one.
fn parse_utc(text: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    let t = text.trim();
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(t) {
        return Some(d.with_timezone(&chrono::Utc));
    }
    chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%d %H:%M:%S").ok().map(|n| n.and_utc())
}

/// The day typed in a date filter: a four-digit year, month and day (those two may be one digit).
pub fn parse_day(text: &str) -> Option<chrono::NaiveDate> {
    let mut parts = text.trim().split('-');
    let (y, m, d) = (parts.next()?, parts.next()?, parts.next()?);
    let digits = |s: &str, lo: usize, hi: usize| (lo..=hi).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    if parts.next().is_some() || !digits(y, 4, 4) || !digits(m, 1, 2) || !digits(d, 1, 2) {
        return None;
    }
    chrono::NaiveDate::from_ymd_opt(y.parse().ok()?, m.parse().ok()?, d.parse().ok()?)
}

/// Is the stored moment (UTC text; a bare day counts as its start) on or after `day` as the zone `tz` counts days?
fn on_or_after<Tz: chrono::TimeZone>(text: &str, day: chrono::NaiveDate, tz: &Tz) -> bool {
    let t = text.trim();
    let moment = parse_utc(t)
        .or_else(|| ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M"].iter().find_map(|f| chrono::NaiveDateTime::parse_from_str(t, f).ok()).map(|n| n.and_utc()))
        .or_else(|| parse_day(t).and_then(|d| d.and_hms_opt(0, 0, 0)).map(|n| n.and_utc()));
    moment.is_some_and(|m| m.with_timezone(tz).date_naive() >= day)
}

/// A moment in a given time zone as people read it: `2026-11-06 1:45 PM`. A one-digit hour gets a figure space (as wide as
/// a digit) in front, so the minutes of a column of times line up.
pub fn format_time_in<Tz: chrono::TimeZone>(text: &str, tz: &Tz) -> Option<String>
where
    Tz::Offset: std::fmt::Display,
{
    Some(format_time(parse_utc(text)?.with_timezone(tz)))
}

fn format_time<Tz: chrono::TimeZone>(d: chrono::DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let hour = d.format("%-I").to_string();
    let pad = if hour.len() == 1 { "\u{2007}" } else { "" };
    format!("{} {pad}{hour}{}", d.format("%Y-%m-%d"), d.format(":%M %p"))
}

/// A moment in the time zone of the computer it is shown on; text that is not a moment is shown as it came.
pub fn local_time(text: &str) -> String {
    format_time_in(text, &chrono::Local).unwrap_or_else(|| text.to_string())
}

pub fn local_seconds(at: i64) -> Option<String> {
    Some(format_time(chrono::DateTime::from_timestamp(at, 0)?.with_timezone(&chrono::Local)))
}

/// The index of the column a header dropped at `at` (pixels from the left of the columns) goes before: in the left half
/// of a column means before it, in the right half after it. Station stays first; the count means the end.
fn boundary_at(widths: &[f32], at: f32) -> usize {
    let mut edge = 0.0;
    for (i, w) in widths.iter().enumerate() {
        if at < edge + w / 2.0 {
            return i.max(1);
        }
        edge += w;
    }
    widths.len()
}

/// Where a step of `delta` rows lands among `len` visible rows, clamped, never wrapping, and whether that is a different
/// row from `cur`. With nothing current a step forward lands on the first row and a step back on the last. None for an
/// empty list.
fn step_index(cur: Option<usize>, len: usize, delta: isize) -> Option<(usize, bool)> {
    if len == 0 {
        return None;
    }
    let next = match cur {
        None => if delta >= 0 { 0 } else { len - 1 },
        Some(i) => (i as isize + delta).clamp(0, len as isize - 1) as usize,
    };
    Some((next, cur != Some(next)))
}

/// What a field holds; it decides the filter control the Fields box offers for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    Text,
    Number,
    Date,
}

/// One field's filter. A row is shown only when it passes every filter of its feed.
#[derive(Debug, Clone, PartialEq)]
pub enum FieldFilter {
    /// The text contains the words typed (any case), or equals them when picked from the list of values.
    Text { text: String, exact: bool },
    /// A number between the bounds; either bound may be open.
    Range { min: Option<f64>, max: Option<f64> },
    /// A moment on or after the start of the day typed (YYYY-MM-DD, the computer's own days).
    Since(String),
}

impl FieldFilter {
    /// A filter that lets everything through is the same as no filter.
    pub fn is_empty(&self) -> bool {
        match self {
            FieldFilter::Text { text, .. } => text.trim().is_empty(),
            FieldFilter::Range { min, max } => min.is_none() && max.is_none(),
            // a half-typed day or other words filter nothing
            FieldFilter::Since(day) => parse_day(day).is_none(),
        }
    }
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

/// The number in a field, when the row has one. The built-in counts are always numbers (0 shows as blank).
fn num_opt(r: &Row, c: &Col) -> Option<f64> {
    match c {
        Col::Bitrate => Some(r.bitrate as f64),
        Col::Listeners => Some(r.listeners as f64),
        Col::Votes => Some(r.votes as f64),
        Col::Extra(k) => match r.extra.iter().find(|(x, _)| x == k).map(|(_, v)| v) {
            Some(ExtraValue::Int(i)) => Some(*i as f64),
            Some(ExtraValue::Float(f)) => Some(*f),
            Some(ExtraValue::Text(t)) => t.trim().parse().ok(),
            None => None,
        },
        _ => None,
    }
}

/// Does this row pass the filter of this field?
pub fn passes(r: &Row, col: &Col, f: &FieldFilter) -> bool {
    passes_prepared(r, col, &prepare_filter(f.clone()))
}

fn prepare_filter(filter: FieldFilter) -> FieldFilter {
    match filter {
        FieldFilter::Text { text, exact } => FieldFilter::Text { text: st_core::compat::case_fold(text.trim()), exact },
        other => other,
    }
}

fn passes_prepared(r: &Row, col: &Col, f: &FieldFilter) -> bool {
    if f.is_empty() {
        return true;
    }
    match f {
        FieldFilter::Text { text, exact } => {
            // folded as the search box folds, so "strasse" finds "Stra\u{df}e" in both
            let v = st_core::compat::case_fold(&StationTable::raw_text(r, col));
            if *exact { v == *text } else { v.contains(text) }
        }
        FieldFilter::Range { min, max } => match num_opt(r, col) {
            Some(n) => min.is_none_or(|m| n >= m) && max.is_none_or(|m| n <= m),
            None => false,
        },
        FieldFilter::Since(day) => parse_day(day).is_some_and(|d| on_or_after(&StationTable::raw_text(r, col), d, &chrono::Local)),
    }
}

/// Which columns have a value in at least one loaded row. Worked out when the rows change, so painting reads a flag
/// instead of scanning every row (a list can hold 100,000 and the table is painted every 40 ms while a station plays).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Populated {
    /// Any row at all: Station and URL have a value in every row.
    any_row: bool,
    genre: bool,
    bitrate: bool,
    format: bool,
    listeners: bool,
    votes: bool,
    country: bool,
    description: bool,
    playing: bool,
    homepage: bool,
    listformat: bool,
    /// The keys of the provider's own fields that some row has a value for.
    extra: HashSet<String>,
}

impl Populated {
    fn of(rows: &[Row]) -> Populated {
        let mut p = Populated::default();
        p.add(rows);
        p
    }

    /// Take more rows in. A flag only turns on here, so rows that were appended need no look at the old ones.
    fn add(&mut self, rows: &[Row]) {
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
    fn has(&self, c: &Col) -> bool {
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

/// The selected station: its address (a row's identity) and, kept beside it, where that row sits in `rows`, so the
/// window can ask for the row on every paint without a search through a list of 100,000. The place is a hint that is
/// checked on every use (the row there must still have the address, else the list is searched), so it can cost time
/// but never gives another row. `rows` changes only through `rows_replaced` and `rows_appended`; a Now Playing patch,
/// a sort and a filter do not move a row inside `rows` (the sort and the filter only change `order`), so the place
/// survives them. No place means the address is not in `rows`.
#[derive(Debug, Default)]
struct Selection {
    url: Option<String>,
    at: Option<usize>,
}

impl Selection {
    fn url(&self) -> Option<&str> {
        self.url.as_deref()
    }

    /// The first row with this address.
    fn find(rows: &[Row], url: &str) -> Option<usize> {
        rows.iter().position(|r| r.url == url)
    }

    /// Select another address (or none).
    fn set(&mut self, url: Option<String>, rows: &[Row]) {
        self.at = url.as_deref().and_then(|u| Self::find(rows, u));
        self.url = url;
    }

    /// `rows` was replaced by another list: look for the selected address in it.
    fn rows_replaced(&mut self, rows: &[Row]) {
        self.at = self.url.as_deref().and_then(|u| Self::find(rows, u));
    }

    /// `rows` grew at its end, from `base` on: a place that was found stays right; an address that was missing may be
    /// among the new rows.
    fn rows_appended(&mut self, rows: &[Row], base: usize) {
        if self.at.is_none() {
            self.at = self.url.as_deref().and_then(|u| rows.get(base..).and_then(|tail| Self::find(tail, u))).map(|i| i + base);
        }
    }

    /// Where the selected row is in `rows`: the remembered place if the row there still has the address, otherwise
    /// a search (a place that went stale).
    fn index(&self, rows: &[Row]) -> Option<usize> {
        let url = self.url.as_deref()?;
        let at = self.at?;
        if rows.get(at).is_some_and(|r| r.url == url) { Some(at) } else { Self::find(rows, url) }
    }
}

/// The width of an extra column that is (re)created: the one it has now, else the feed's saved one, else 100.
fn extra_width(key: &str, current: &[(String, f32)], saved: &[(String, f32)]) -> f32 {
    current.iter().chain(saved).find(|(k, _)| k == key).map_or(100.0, |(_, w)| *w)
}

/// Note a width the user has just given a column, so that it is the one a re-created column gets.
fn remember_width(saved: &mut Vec<(String, f32)>, key: &str, width: f32) {
    match saved.iter_mut().find(|(k, _)| k == key) {
        Some((_, old)) => *old = width,
        None => saved.push((key.to_string(), width)),
    }
}

/// How long after the last character a word is still being spelled.
const FIND_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1000);

/// The word being spelled on the table to jump to a row.
#[derive(Debug, Default)]
struct Find {
    typed: String,
    at: Option<std::time::Instant>,
    /// The last look found no row.
    missed: bool,
}

impl Find {
    fn active(&self, now: std::time::Instant) -> bool {
        !self.typed.is_empty() && self.at.is_some_and(|t| now.saturating_duration_since(t) <= FIND_TIMEOUT)
    }

    /// What to look for, and whether the search starts after the current row: a first letter, and the same letter
    /// again and again, step on to the next entry; a longer word may stay on the current one.
    fn target(&self) -> (String, bool) {
        let first = self.typed.chars().next();
        let n = self.typed.chars().count();
        let repeated = n > 1 && self.typed.chars().all(|c| Some(c) == first);
        let prefix = if repeated { first.into_iter().collect() } else { self.typed.clone() };
        (prefix, n == 1 || repeated)
    }

    fn push(&mut self, c: &str, now: std::time::Instant) -> (String, bool) {
        if !self.active(now) {
            self.typed.clear();
        }
        self.at = Some(now);
        self.typed.push_str(&st_core::compat::case_fold(c));
        self.target()
    }

    /// Take the last character back; None once nothing is left. The current row stays if it still matches.
    fn pop(&mut self, now: std::time::Instant) -> Option<(String, bool)> {
        self.typed.pop();
        self.at = Some(now);
        (!self.typed.is_empty()).then(|| (self.target().0, false))
    }
}

/// The first of `n` shown rows that matches, looking from the current one (or after it) and wrapping.
fn find_from(n: usize, cur: Option<usize>, after: bool, matches: impl Fn(usize) -> bool) -> Option<usize> {
    if n == 0 {
        return None;
    }
    let start = match cur {
        None => 0,
        Some(i) if after => i + 1,
        Some(i) => i,
    };
    (0..n).map(|k| (start + k) % n).find(|&i| matches(i))
}

/// The column typing searches: the one last clicked while it is shown, else Station.
fn find_column(wanted: &Col, shown: &[ColumnDef]) -> Col {
    if shown.iter().any(|c| c.col == *wanted) { wanted.clone() } else { Col::Title }
}

/// What typing is compared with: the text in the cell, without the favourite star and the thousands commas.
fn match_text(cell: &str, col: &Col, numeric: bool) -> String {
    let text = match col {
        Col::Title => cell.strip_prefix("\u{2605} ").unwrap_or(cell).to_string(),
        _ if numeric => cell.replace(',', ""),
        _ => cell.to_string(),
    };
    st_core::compat::case_fold(&text)
}

/// The shown place to select after the row at `old` leaves a list that now has `shown` rows.
fn place_after_removal(old: usize, shown: usize) -> Option<usize> {
    if shown == 0 { None } else { Some(old.min(shown - 1)) }
}

/// A list this long or longer is indexed and put in order on a background thread.
const BACKGROUND_ROWS: usize = 8_192;

/// What is worked out once from a set of rows: the search text of each, the address index that takes live titles and
/// which columns have a value.
#[derive(Default)]
struct Index {
    haystack: Arc<Vec<String>>,
    playing: PlayingRows,
    populated: Populated,
}

impl Index {
    fn of(rows: &[Row]) -> Index {
        let mut playing = PlayingRows::default();
        playing.append(rows, 0);
        Index { haystack: Arc::new(rows.iter().map(StationTable::search_text).collect()), playing, populated: Populated::of(rows) }
    }
}

/// How the list is narrowed and ordered.
#[derive(Debug, Clone, Default)]
struct Narrow {
    /// The search box, case-folded.
    filter: String,
    /// The Fields box's filters, prepared for matching.
    fields: Vec<(Col, FieldFilter)>,
    sort: Option<(Col, bool)>,
    /// The feed's own columns that hold numbers (they sort as numbers).
    numeric_extra: Vec<Col>,
}

impl Narrow {
    fn query(&self) -> Query<'_> {
        let sort = self.sort.as_ref().map(|(col, desc)| (col, *desc, builtin_kind(col) == FieldKind::Number || self.numeric_extra.contains(col)));
        Query { filter: &self.filter, fields: &self.fields, sort }
    }
}

/// The work a background thread does for a long list.
struct Job {
    revision: u64,
    rows: Arc<Vec<Row>>,
    /// The search text of the rows, when they are already indexed.
    text: Option<Arc<Vec<String>>>,
    titles: std::collections::HashMap<usize, String>,
    narrow: Narrow,
}

struct Done {
    revision: u64,
    rows: Arc<Vec<Row>>,
    index: Option<Index>,
    order: Vec<u32>,
}

impl Job {
    fn run(self) -> Done {
        let (index, order) = match &self.text {
            Some(text) => (None, projected_order(&self.rows, text, &self.narrow.query(), &self.titles)),
            None => {
                let index = Index::of(&self.rows);
                let order = projected_order(&self.rows, &index.haystack, &self.narrow.query(), &self.titles);
                (Some(index), order)
            }
        };
        Done { revision: self.revision, rows: self.rows, index, order }
    }
}

/// A long list that is not on screen yet.
struct Incoming {
    rows: Arc<Vec<Row>>,
    index: Option<Index>,
}

/// The data of the table, apart from the window. `rows`, `index` and `order` always belong together and are what is on
/// screen; a long list is prepared beside them and swapped in whole, so the screen never shows a half-made one.
#[derive(Default)]
struct ListModel {
    rows: Arc<Vec<Row>>,
    index: Index,
    order: Vec<u32>,
    /// The column flags of the last list that had rows: an empty list keeps its columns.
    kept: Populated,
    incoming: Option<Incoming>,
    narrow: Narrow,
    selected: Selection,
    revision: u64,
    job_active: bool,
    /// `order` or the rows on screen are behind what was last asked for.
    waiting: bool,
    pending_titles: Vec<(String, String)>,
    /// A row's place to select once the list that was asked for is shown.
    select_after: Option<usize>,
}

impl ListModel {
    fn set_rows(&mut self, rows: Arc<Vec<Row>>) {
        self.pending_titles.clear();
        self.select_after = None;
        if rows.len() < BACKGROUND_ROWS {
            self.incoming = None;
            let index = Index::of(&rows);
            self.install(rows, index);
        } else {
            self.incoming = Some(Incoming { rows, index: None });
        }
        self.rebuild();
    }

    fn install(&mut self, rows: Arc<Vec<Row>>, index: Index) {
        if rows.is_empty() && !self.rows.is_empty() {
            self.kept = self.index.populated.clone();
        }
        // an order of the old rows must never address the new ones
        self.order.clear();
        self.rows = rows;
        self.index = index;
        self.selected.rows_replaced(&self.rows);
    }

    /// Keep the existing index when an addition arrives after it was prepared.
    fn append_rows(&mut self, rows: Arc<Vec<Row>>, base: usize) {
        if self.incoming.is_some() || base != self.rows.len() || self.index.haystack.len() != base || rows.len() < base || self.job_active {
            return self.set_rows(rows);
        }
        Arc::make_mut(&mut self.index.haystack).extend(rows[base..].iter().map(StationTable::search_text));
        self.index.playing.append(&rows[base..], base);
        self.index.populated.add(&rows[base..]);
        self.index.populated.playing = self.index.playing.nonempty != 0;
        self.selected.rows_appended(&rows, base);
        self.rows = rows;
        self.rebuild();
    }

    /// Does this column have a value, as far as the choice of columns goes?
    fn has(&self, c: &Col) -> bool {
        if self.rows.is_empty() { self.kept.has(c) } else { self.index.populated.has(c) }
    }

    fn rebuild(&mut self) {
        self.revision += 1;
        self.waiting = self.incoming.is_some() || self.rows.len() >= BACKGROUND_ROWS;
        if !self.waiting {
            self.order = projected_order(&self.rows, &self.index.haystack, &self.narrow.query(), &self.index.playing.titles);
        }
    }

    /// The next background work, if some is wanted and none is running.
    fn take_job(&mut self) -> Option<Job> {
        if self.job_active || !self.waiting {
            return None;
        }
        self.job_active = true;
        let (rows, text, titles) = match &self.incoming {
            Some(next) => (next.rows.clone(), next.index.as_ref().map(|i| i.haystack.clone()), std::collections::HashMap::new()),
            None => (self.rows.clone(), Some(self.index.haystack.clone()), self.index.playing.titles.clone()),
        };
        Some(Job { revision: self.revision, rows, text, titles, narrow: self.narrow.clone() })
    }

    /// Take a finished job in. True when what was last asked for is now shown.
    fn finish(&mut self, done: Done) -> bool {
        self.job_active = false;
        let for_next = self.incoming.as_ref().is_some_and(|n| Arc::ptr_eq(&n.rows, &done.rows));
        if done.revision != self.revision {
            // only the search or the sort moved on: the index of the same rows is still good
            if let (true, Some(index), Some(next)) = (for_next, done.index, self.incoming.as_mut()) {
                next.index = Some(index);
            }
            return false;
        }
        self.waiting = false;
        if for_next {
            if let Some(index) = done.index.or_else(|| self.incoming.take().and_then(|n| n.index)) {
                self.incoming = None;
                self.install(done.rows, index);
            }
        }
        self.order = done.order;
        let titles = std::mem::take(&mut self.pending_titles);
        self.patch_playing(&titles);
        !self.waiting
    }

    /// New Now Playing texts for rows, by address; kept back while a job is still to come.
    fn patch_playing(&mut self, patches: &[(String, String)]) -> Patched {
        if patches.is_empty() {
            return Patched::Nothing;
        }
        if self.waiting {
            for (url, title) in patches {
                if let Some((_, old)) = self.pending_titles.iter_mut().find(|(saved, _)| saved == url) {
                    old.clone_from(title);
                } else {
                    self.pending_titles.push((url.clone(), title.clone()));
                }
            }
            return Patched::Nothing;
        }
        let query = self.narrow.query();
        let index = &mut self.index;
        let out = index.playing.patch(&self.rows, Arc::make_mut(&mut index.haystack).as_mut_slice(), &mut self.order, &mut index.populated, &query, patches);
        if out == Patched::Order {
            self.rebuild();
        }
        out
    }
}

/// The tooltip of a cell whose text does not fit.
struct NoTip;

impl Render for NoTip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// The full text of a cell, offered only when the cell cuts it off: measured when the mouse rests on it, not on every paint.
fn clipped_tip(text: &str, room: f32, window: &mut Window, cx: &mut App) -> AnyView {
    let theme = gpui_kit::component::Theme::global(cx);
    let (family, size) = (theme.font_family.clone(), theme.font_size);
    let line: SharedString = text.replace(['\n', '\r'], " ").into();
    let run = TextRun { len: line.len(), font: font(family), color: Hsla::default(), background_color: None, underline: None, strikethrough: None };
    let width: f32 = window.text_system().shape_line(line.clone(), size, &[run], None).width.into();
    if !line.is_empty() && width > room {
        Tooltip::new(line).build(window, cx)
    } else {
        cx.new(|_| NoTip).into()
    }
}

pub struct StationTable {
    list: ListModel,
    columns: Vec<ColumnDef>,
    extra: Vec<ExtraColumn>,
    scroll: UniformListScrollHandle,
    /// Horizontal scrolling of the header and the rows together, for when the columns are wider than the pane.
    hscroll: ScrollHandle,
    /// Saved widths of this feed's columns, kept for the extra columns that are created when its rows load.
    width_hint: Vec<(String, f32)>,
    /// The column the last click was in: letters typed afterwards jump to its entries.
    find_col: Col,
    find: Find,
    focus: FocusHandle,
    is_fav: FavFn,
    visible_cols: Vec<String>,
    hidden_extra: Vec<String>,
    /// This feed's own choice of columns (column keys); `None`: the automatic set from the settings and the feed's defaults.
    feed_cols: Option<Vec<String>>,
    /// The built-in fields the feed's data really carries (`None`: every one); the default columns never go beyond them.
    offered: Option<Vec<String>>,
    /// The rows come from several services (Favorites, Local, a search of every service): Source starts shown.
    mixed: bool,
    /// A header-edge drag: (column key, mouse x at the start, width at the start).
    resizing: Option<(String, f32, f32)>,
    /// A header drag that may reorder a column: (key, mouse x at the start, past the 6 px threshold).
    reorder: Option<(String, f32, bool)>,
    suppress_click: bool,
    /// Where the mouse is (window x) while a header drag is on.
    drag_x: f32,
    /// The saved order of the columns (all keys); columns that are created later take their place from it.
    order_hint: Vec<String>,
    menu: Option<MenuFn>,
    header_menu: Option<HeaderMenuFn>,
    icons: Option<IconFn>,
    marks: Option<MarkFn>,
}

impl EventEmitter<TableEvent> for StationTable {}

/// The columns shown now. `feed_cols` is the feed's own choice (Station always stays); without one the automatic set
/// applies: the settings' `visible_cols` (empty: every populated column except the URL, the playlist type and, unless
/// the list is `mixed` from several services, the source), the feed's `offered` fields, and the feed's own columns that
/// have values and are not hidden. `populated` says whether any row has a value.
#[allow(clippy::too_many_arguments)]
fn visible_columns(columns: &[ColumnDef], feed_cols: Option<&[String]>, visible_cols: &[String], hidden_extra: &[String], extra: &[ExtraColumn], offered: Option<&[String]>, mixed: bool, populated: &dyn Fn(&Col) -> bool) -> Vec<ColumnDef> {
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

/// How the loaded rows are narrowed and ordered: the search box, the Fields box and the sort `(column, descending,
/// numeric)`.
struct Query<'a> {
    filter: &'a str,
    fields: &'a [(Col, FieldFilter)],
    sort: Option<(&'a Col, bool, bool)>,
}

/// Does a row (with its search text) pass the search box and the Fields box?
fn row_shown(r: &Row, haystack: &str, q: &Query) -> bool {
    (q.filter.is_empty() || haystack.contains(q.filter)) && q.fields.iter().all(|(c, f)| passes_prepared(r, c, f))
}

/// Where the selected row is in `rows`, only while the search and the Fields box show it. A row they hide stays
/// remembered (its highlight comes back with it), but no command may act on a station that is not on screen.
fn shown_selection(sel: &Selection, rows: &[Row], haystack: &[String], playing: &PlayingRows, q: &Query) -> Option<usize> {
    let i = sel.index(rows)?;
    row_shown(&playing.get(rows, i), haystack.get(i)?, q).then_some(i)
}

/// The displayed rows: indices into `rows`, filtered and sorted (ties keep the order of the list).
#[cfg(test)]
fn build_order(rows: &[Row], haystack: &[String], q: &Query) -> Vec<u32> {
    projected_order(rows, haystack, q, &std::collections::HashMap::new())
}

fn projected_order(rows: &[Row], haystack: &[String], q: &Query, titles: &std::collections::HashMap<usize, String>) -> Vec<u32> {
    let filter_playing = q.fields.iter().any(|(col, _)| *col == Col::Playing);
    let order: Vec<u32> = (0..rows.len() as u32).filter(|i| {
        let i = *i as usize;
        if let Some(title) = titles.get(&i).filter(|_| filter_playing) {
            row_shown(&Row { playing: title.clone(), ..rows[i].clone() }, &haystack[i], q)
        } else {
            row_shown(&rows[i], &haystack[i], q)
        }
    }).collect();
    let Some((col, desc, numeric)) = q.sort else { return order };
    // One stable sort over the rows that are shown, each carrying its key (a sort key costs a lowered copy of the text,
    // so none is made for a row the search hides). Descending reverses the comparison, not the result, so rows with
    // equal keys keep the order of the list in both directions.
    if numeric {
        let mut keyed: Vec<(f64, u32)> = order.iter().map(|&i| (StationTable::key_num(&rows[i as usize], col), i)).collect();
        if desc {
            keyed.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
        } else {
            keyed.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(Ordering::Equal));
        }
        keyed.into_iter().map(|(_, i)| i).collect()
    } else {
        let mut keyed: Vec<(String, u32)> = order.iter().map(|&i| {
            let at = i as usize;
            let key = if *col == Col::Playing { titles.get(&at).unwrap_or(&rows[at].playing).to_lowercase() } else { StationTable::key_text(&rows[at], col) };
            (key, i)
        }).collect();
        if desc {
            keyed.sort_by(|a, b| b.0.cmp(&a.0));
        } else {
            keyed.sort_by(|a, b| a.0.cmp(&b.0));
        }
        keyed.into_iter().map(|(_, i)| i).collect()
    }
}

/// What a Now Playing patch left to do.
#[derive(Debug, PartialEq, Eq)]
enum Patched {
    /// No row carried another text: nothing changed.
    Nothing,
    /// Cells changed and the displayed order is already right.
    Cells,
    /// A changed row now passes or fails the search or the Fields box: the displayed order has to be built again.
    Order,
}

/// Live metadata is indexed separately from the shared catalog rows.
#[derive(Default)]
struct PlayingRows {
    indices: std::collections::HashMap<String, Vec<usize>>,
    titles: std::collections::HashMap<usize, String>,
    nonempty: usize,
}

impl PlayingRows {
    fn append(&mut self, rows: &[Row], start: usize) {
        for (offset, row) in rows.iter().enumerate() {
            self.indices.entry(row.url.clone()).or_default().push(start + offset);
            self.nonempty += usize::from(!row.playing.is_empty());
        }
    }

    fn text<'a>(&'a self, rows: &'a [Row], index: usize) -> &'a str {
        self.titles.get(&index).map_or(rows[index].playing.as_str(), String::as_str)
    }

    fn get<'a>(&'a self, rows: &'a [Row], index: usize) -> std::borrow::Cow<'a, Row> {
        match self.titles.get(&index) {
            Some(title) => std::borrow::Cow::Owned(Row { playing: title.clone(), ..rows[index].clone() }),
            None => std::borrow::Cow::Borrowed(&rows[index]),
        }
    }

    fn patch(&mut self, rows: &[Row], haystack: &mut [String], order: &mut Vec<u32>, populated: &mut Populated, q: &Query, patches: &[(String, String)]) -> Patched {
        let mut hits = std::collections::HashMap::new();
        for (url, title) in patches {
            if let Some(indices) = self.indices.get(url) {
                hits.extend(indices.iter().map(|&i| (i, title)));
            }
        }
        let sorted_by_playing = q.sort.is_some_and(|(c, _, _)| *c == Col::Playing);
        let (mut changed, mut rebuild) = (false, false);
        for (i, title) in hits {
            let old = self.text(rows, i);
            if old == title {
                continue;
            }
            let was_shown = row_shown(&self.get(rows, i), &haystack[i], q);
            self.nonempty = self.nonempty - usize::from(!old.is_empty()) + usize::from(!title.is_empty());
            if rows[i].playing == *title {
                self.titles.remove(&i);
            } else {
                self.titles.insert(i, title.clone());
            }
            let row = self.get(rows, i);
            haystack[i] = StationTable::search_text(&row);
            let now_shown = row_shown(&row, &haystack[i], q);
            changed = true;
            if was_shown != now_shown {
                rebuild = true;
            } else if now_shown && sorted_by_playing && !rebuild {
                self.move_by_playing(order, rows, i as u32, q.sort.is_some_and(|(_, desc, _)| desc));
            }
        }
        if !changed {
            return Patched::Nothing;
        }
        populated.playing = self.nonempty != 0;
        if rebuild { Patched::Order } else { Patched::Cells }
    }

    fn move_by_playing(&self, order: &mut Vec<u32>, rows: &[Row], i: u32, desc: bool) {
        let Some(from) = order.iter().position(|x| *x == i) else { return };
        order.remove(from);
        let key = self.text(rows, i as usize).to_lowercase();
        let at = order.partition_point(|&j| {
            let other = self.text(rows, j as usize).to_lowercase();
            (if desc { key.cmp(&other) } else { other.cmp(&key) }).then(j.cmp(&i)) == Ordering::Less
        });
        order.insert(at, i);
    }
}

fn extra_text(r: &Row, key: &str, numeric_int: bool) -> String {
    match r.extra.iter().find(|(k, _)| k == key).map(|(_, v)| v) {
        Some(ExtraValue::Text(s)) => s.clone(),
        Some(ExtraValue::Int(i)) if numeric_int => {
            let magnitude = thousands(i.unsigned_abs());
            if *i < 0 { format!("-{magnitude}") } else { magnitude }
        }
        Some(ExtraValue::Int(i)) => i.to_string(),
        Some(ExtraValue::Float(f)) => format!("{f}"),
        None => String::new(),
    }
}

impl StationTable {
    pub fn new(is_fav: FavFn, cx: &mut Context<Self>) -> StationTable {
        StationTable {
            list: ListModel::default(),
            columns: builtin_columns(),
            extra: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            hscroll: ScrollHandle::new(),
            width_hint: Vec::new(),
            find_col: Col::Title,
            find: Find::default(),
            focus: cx.focus_handle(),
            is_fav,
            visible_cols: Vec::new(),
            hidden_extra: Vec::new(),
            feed_cols: None,
            offered: None,
            mixed: false,
            resizing: None,
            reorder: None,
            suppress_click: false,
            drag_x: 0.0,
            order_hint: Vec::new(),
            menu: None,
            header_menu: None,
            icons: None,
            marks: None,
        }
    }

    pub fn set_context_menu(&mut self, f: MenuFn) {
        self.menu = Some(f);
    }

    pub fn set_icon_provider(&mut self, f: IconFn) {
        self.icons = Some(f);
    }

    /// Shown in the title cell only while `icons` has no picture for the row.
    pub fn set_icon_mark(&mut self, f: MarkFn) {
        self.marks = Some(f);
    }

    pub fn set_header_menu(&mut self, f: HeaderMenuFn) {
        self.header_menu = Some(f);
    }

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

    fn apply_order(&mut self) {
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
    fn drawn_width(&self, key: &str) -> f32 {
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
    fn boundary_for(&self, widths: &[f32], x: f32) -> usize {
        let left: f32 = self.hscroll.bounds().origin.x.into();
        let scrolled: f32 = self.hscroll.offset().x.into();
        boundary_at(widths, x - left - scrolled)
    }

    /// Move a column to go before the shown column at `boundary` (or last). False when nothing changes.
    fn drop_column(&mut self, key: &str, boundary: usize) -> bool {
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
    fn drag_to(&mut self, x: f32, cx: &mut Context<Self>) {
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
    fn drag_end(&mut self, x: f32, cx: &mut Context<Self>) {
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

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    fn search_text(r: &Row) -> String {
        let extra_len: usize = r.extra.iter().map(|(_, v)| match v { ExtraValue::Text(t) => 1 + t.len(), _ => 0 }).sum();
        let cap = r.title.len() + r.genre.len() + r.country.len() + r.description.len() + r.playing.len() + 4 + extra_len;
        let mut s = String::with_capacity(cap);
        for (i, part) in [&r.title, &r.genre, &r.country, &r.description, &r.playing].into_iter().enumerate() {
            if i > 0 {
                s.push(' ');
            }
            st_core::compat::push_case_folded(&mut s, part);
        }
        for (_, v) in &r.extra {
            if let ExtraValue::Text(t) = v {
                s.push(' ');
                st_core::compat::push_case_folded(&mut s, t);
            }
        }
        s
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

    pub fn set_rows(&mut self, rows: Arc<Vec<Row>>, cx: &mut Context<Self>) {
        self.list.set_rows(rows);
        self.start_job(cx);
    }

    /// Keep the existing index when an addition arrives after it was prepared.
    pub fn append_rows(&mut self, rows: Arc<Vec<Row>>, base: usize, cx: &mut Context<Self>) {
        self.list.append_rows(rows, base);
        self.start_job(cx);
    }

    pub fn set_filter(&mut self, text: &str, cx: &mut Context<Self>) {
        self.list.narrow.filter = st_core::compat::case_fold(text.trim());
        self.rebuild(cx);
    }

    /// Replace the Fields box's filters (empty ones are dropped).
    pub fn set_field_filters(&mut self, filters: Vec<(Col, FieldFilter)>, cx: &mut Context<Self>) {
        self.list.narrow.fields = filters.into_iter().filter(|(_, f)| !f.is_empty()).map(|(col, f)| (col, prepare_filter(f))).collect();
        self.rebuild(cx);
    }

    /// True while a list, a search or a sort is still being prepared: `counts` is behind until `Narrowed`.
    pub fn settling(&self) -> bool {
        self.list.waiting
    }

    /// The most common values of a text field among the loaded stations, with their counts (for the pick list).
    pub fn value_counts(&self, col: &Col, limit: usize) -> Vec<(String, usize)> {
        let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for r in self.list.rows.iter() {
            let v = Self::raw_text(r, col);
            if !v.is_empty() {
                *counts.entry(v).or_insert(0) += 1;
            }
        }
        let mut out: Vec<(String, usize)> = counts.into_iter().collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out.truncate(limit);
        out
    }

    pub fn set_sort(&mut self, sort: Option<(Col, bool)>, cx: &mut Context<Self>) {
        self.list.narrow.sort = sort;
        self.rebuild(cx);
    }

    pub fn default_sort(&mut self, column: Option<(&str, bool)>, cx: &mut Context<Self>) {
        let col = column.and_then(|(name, desc)| {
            let c = match name {
                "title" => Col::Title,
                "genre" => Col::Genre,
                "bitrate" => Col::Bitrate,
                "format" => Col::Format,
                "listeners" => Col::Listeners,
                "votes" => Col::Votes,
                "country" => Col::Country,
                "description" => Col::Description,
                "playing" => Col::Playing,
                "homepage" => Col::Homepage,
                "listformat" => Col::Listformat,
                "source" => Col::Source,
                _ => return None,
            };
            Some((c, desc))
        });
        self.set_sort(col, cx);
    }

    fn key_num(r: &Row, c: &Col) -> f64 {
        match c {
            Col::Bitrate => r.bitrate as f64,
            Col::Listeners => r.listeners as f64,
            Col::Votes => r.votes as f64,
            Col::Extra(k) => match r.extra.iter().find(|(x, _)| x == k).map(|(_, v)| v) {
                Some(ExtraValue::Int(i)) => *i as f64,
                Some(ExtraValue::Float(f)) => *f,
                // text such as "nan" or "inf" parses but cannot be ordered: it counts as 0, so a sort never meets a NaN
                Some(ExtraValue::Text(t)) => t.parse::<f64>().ok().filter(|f| f.is_finite()).unwrap_or(0.0),
                None => 0.0,
            },
            _ => 0.0,
        }
    }

    fn raw_str<'a>(r: &'a Row, c: &Col) -> Option<std::borrow::Cow<'a, str>> {
        use std::borrow::Cow::Borrowed;
        match c {
            Col::Title => Some(Borrowed(&r.title)),
            Col::Genre => Some(Borrowed(&r.genre)),
            Col::Format => Some(Borrowed(&r.format)),
            Col::Country => Some(Borrowed(&r.country)),
            Col::Description => Some(Borrowed(&r.description)),
            Col::Playing => Some(Borrowed(&r.playing)),
            Col::Url => Some(crate::address::shown(&r.url)),
            Col::Homepage => Some(Borrowed(&r.homepage)),
            Col::Listformat => Some(Borrowed(&r.listformat)),
            Col::Source => Some(std::borrow::Cow::Owned(crate::address::source_of(r))),
            _ => None,
        }
    }

    fn raw_text(r: &Row, c: &Col) -> String {
        if let Some(s) = Self::raw_str(r, c) {
            return s.into_owned();
        }
        match c {
            Col::Extra(k) => extra_text(r, k, false),
            _ => String::new(),
        }
    }

    fn key_text(r: &Row, c: &Col) -> String {
        match Self::raw_str(r, c) {
            Some(s) => s.to_lowercase(),
            None => Self::raw_text(r, c).to_lowercase(),
        }
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        self.list.rebuild();
        self.start_job(cx);
    }

    /// Start the background work the list asks for, if any, and repaint.
    fn start_job(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let Some(job) = self.list.take_job() else { return };
        cx.spawn(async move |this, cx| {
            let done = cx.background_executor().spawn(async move { job.run() }).await;
            let _ = this.update(cx, |this, cx| {
                if this.list.finish(done) {
                    if let Some(place) = this.list.select_after.take() {
                        this.select_displayed_index(place, cx);
                    }
                    cx.emit(TableEvent::Narrowed);
                }
                this.start_job(cx);
            });
        })
        .detach();
    }

    /// New Now Playing texts for rows, by address: `(url, text)`, the last text for an address wins. Only the rows that
    /// carry another text are touched: their search text is made again and, when the list is sorted by Now Playing,
    /// each is moved to its new place. Nothing else is rebuilt, so a song change on a long list costs next to nothing.
    pub fn set_rows_playing(&mut self, patches: &[(String, String)], cx: &mut Context<Self>) {
        match self.list.patch_playing(patches) {
            Patched::Nothing => {}
            Patched::Cells => cx.notify(),
            Patched::Order => self.start_job(cx),
        }
    }

    /// `(displayed rows, all rows)`.
    pub fn counts(&self) -> (usize, usize) {
        (self.list.order.len(), self.list.rows.len())
    }

    pub fn displayed(&self) -> usize {
        self.list.order.len()
    }

    pub fn total(&self) -> usize {
        self.list.rows.len()
    }

    /// The selected station, or None when there is none or the list as shown does not hold it.
    pub fn selected_row(&self) -> Option<Row> {
        let list = &self.list;
        let at = shown_selection(&list.selected, &list.rows, &list.index.haystack, &list.index.playing, &list.narrow.query())?;
        Some(list.index.playing.get(&list.rows, at).into_owned())
    }

    pub fn select_url(&mut self, url: Option<String>, cx: &mut Context<Self>) {
        self.list.select_after = None;
        self.list.selected.set(url, &self.list.rows);
        cx.emit(TableEvent::Selected(self.selected_row()));
        cx.notify();
    }

    /// The selected address, even when that row has just left the list.
    pub fn selected_url(&self) -> Option<&str> {
        self.list.selected.url()
    }

    /// Where this address sits in the list as shown, after the sort and the filter.
    pub fn displayed_index(&self, url: &str) -> Option<usize> {
        self.list.order.iter().position(|&i| self.list.rows.get(i as usize).is_some_and(|r| r.url == url))
    }

    /// Select the station that took the place of a removed row, or the last one when that place is gone.
    pub fn select_displayed_index(&mut self, old_place: usize, cx: &mut Context<Self>) {
        if self.list.waiting {
            self.list.select_after = Some(old_place);
            return;
        }
        let Some(i) = place_after_removal(old_place, self.list.order.len()) else {
            self.select_url(None, cx);
            return;
        };
        let url = self.list.rows.get(self.list.order[i] as usize).map(|r| r.url.clone());
        self.select_url(url, cx);
    }

    fn visible(&self) -> Vec<ColumnDef> {
        visible_columns(&self.columns, self.feed_cols.as_deref(), &self.visible_cols, &self.hidden_extra, &self.extra, self.offered.as_deref(), self.mixed, &|c| self.list.has(c))
    }

    fn cell(&self, r: &Row, c: &Col) -> String {
        match c {
            Col::Title => if (self.is_fav)(&r.url) { format!("\u{2605} {}", r.title) } else { r.title.clone() },
            Col::Genre => r.genre.clone(),
            Col::Bitrate => if r.bitrate > 0 { format!("{}k", r.bitrate) } else { String::new() },
            Col::Format => r.format.replace("audio/", ""),
            Col::Listeners => if r.listeners > 0 { thousands(r.listeners as u64) } else { String::new() },
            Col::Votes => if r.votes > 0 { thousands(r.votes as u64) } else { String::new() },
            Col::Country => r.country.clone(),
            Col::Description => r.description.clone(),
            Col::Playing => r.playing.clone(),
            Col::Url => st_core::security::display_url(&crate::address::shown(&r.url)),
            Col::Homepage => st_core::security::display_url(&r.homepage),
            Col::Listformat => r.listformat.to_uppercase(),
            Col::Source => crate::address::source_of(r),
            Col::Extra(k) => {
                let kind = self.extra.iter().find(|e| &e.key == k).map(|e| e.kind);
                let text = extra_text(r, k, kind == Some(st_core::ExtraKind::Int));
                // dates are stored as UTC text; the table shows them in the computer's own time zone
                if kind == Some(st_core::ExtraKind::Date) { local_time(&text) } else { text }
            }
        }
    }

    /// Next or previous row of the visible, sorted and filtered list; clamped, no wrap. Returns the row now selected, or
    /// None when the selection did not move (an end of the list, or no rows), so a caller that plays it does not restart it.
    pub fn select_relative(&mut self, delta: isize, cx: &mut Context<Self>) -> Option<Row> {
        if self.step_selection(delta, cx) { self.selected_row() } else { None }
    }

    /// What a row holds in a column, as typing compares it.
    fn typed_text(&self, r: &Row, c: &Col) -> String {
        let numeric = self.columns.iter().any(|d| d.col == *c && d.numeric);
        match_text(&self.cell(r, c), c, numeric)
    }

    /// Type-ahead: characters typed within a second pick the first entry of the clicked column that starts with them;
    /// the same letter again steps on to the next entry that starts with it.
    fn type_ahead(&mut self, typed: &str, cx: &mut Context<Self>) {
        let (prefix, after) = self.find.push(typed, std::time::Instant::now());
        self.jump(&prefix, after, cx);
    }

    fn jump(&mut self, prefix: &str, after: bool, cx: &mut Context<Self>) {
        let col = find_column(&self.find_col, &self.visible());
        let hit = find_from(self.list.order.len(), self.selected_place(), after, |vi| {
            let row = self.list.index.playing.get(&self.list.rows, self.list.order[vi] as usize);
            self.typed_text(&row, &col).starts_with(prefix)
        });
        self.find.missed = hit.is_none();
        if let Some(vi) = hit {
            let url = self.list.rows[self.list.order[vi] as usize].url.clone();
            self.select_url(Some(url), cx);
            // a row already on screen does not move; a long jump lands in the middle
            self.scroll.scroll_to_item(vi, ScrollStrategy::Center);
        }
        // repaint once more when the word has run out, so the note of it goes
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FIND_TIMEOUT + std::time::Duration::from_millis(50)).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        cx.notify();
    }

    /// Forget the word being spelled; true when there was one.
    pub fn end_find(&mut self, cx: &mut Context<Self>) -> bool {
        let was = self.find.active(std::time::Instant::now());
        self.find = Find::default();
        if was {
            cx.notify();
        }
        was
    }

    /// `Find in Genre:  ro` while a word is being spelled.
    fn find_note(&self) -> Option<(String, bool)> {
        if !self.find.active(std::time::Instant::now()) {
            return None;
        }
        let col = find_column(&self.find_col, &self.visible());
        let label = self.columns.iter().find(|c| c.col == col).map_or("", |c| c.label.as_str());
        let missed = if self.find.missed { "   \u{b7}   no match" } else { "" };
        Some((format!("Find in {label}:  {}{missed}", self.find.typed), self.find.missed))
    }

    fn on_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        let command = m.control || m.alt || m.platform;
        let now = std::time::Instant::now();
        let spelling = self.find.active(now);
        let key = ev.keystroke.key.as_str();
        let page = 15;
        match key {
            // a word being spelled keeps the space; otherwise a plain space is play and stop
            "space" if spelling && !command => self.type_ahead(" ", cx),
            "space" => {
                if !(command || m.shift) {
                    cx.emit(TableEvent::Space);
                }
            }
            "backspace" if spelling && !command => match self.find.pop(now) {
                Some((prefix, after)) => self.jump(&prefix, after, cx),
                None => cx.notify(),
            },
            "escape" => {
                self.end_find(cx);
            }
            "down" | "up" | "pagedown" | "pageup" | "home" | "end" | "enter" | "delete" => {
                self.end_find(cx);
                match key {
                    "down" => self.move_selection(1, cx),
                    "up" => self.move_selection(-1, cx),
                    "pagedown" => self.move_selection(page, cx),
                    "pageup" => self.move_selection(-page, cx),
                    "home" => self.move_selection(isize::MIN / 2, cx),
                    "end" => self.move_selection(isize::MAX / 2, cx),
                    "enter" => {
                        if let Some(r) = self.selected_row() {
                            cx.emit(TableEvent::Activate(r));
                        }
                    }
                    _ => {
                        if !(command || m.shift) {
                            cx.emit(TableEvent::Delete);
                        }
                    }
                }
            }
            _ if !command => {
                // a letter or a digit starts a word; once started, any character belongs to it
                let typed = ev.keystroke.key_char.as_deref().filter(|c| c.chars().count() == 1 && c.chars().all(|ch| ch.is_alphanumeric() || (spelling && !ch.is_control())));
                if let Some(c) = typed {
                    self.type_ahead(&c.to_string(), cx);
                }
            }
            _ => {}
        }
    }

    /// Where the selected row is in the list as shown.
    fn selected_place(&self) -> Option<usize> {
        let idx = self.list.selected.index(&self.list.rows)?;
        self.list.order.iter().position(|&i| i == idx as u32)
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.step_selection(delta, cx);
    }

    /// Moves the selection by `delta` rows; false when it stayed on the row it was on.
    fn step_selection(&mut self, delta: isize, cx: &mut Context<Self>) -> bool {
        let Some((next, moved)) = step_index(self.selected_place(), self.list.order.len(), delta) else {
            return false;
        };
        let url = self.list.rows[self.list.order[next] as usize].url.clone();
        self.select_url(Some(url), cx);
        self.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
        moved
    }
}

impl Render for StationTable {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx).clone();
        let focused = self.focus.is_focused(window);
        let cols = self.visible();
        let total_w: f32 = cols.iter().map(|c| c.width).sum();
        let sort = self.list.narrow.sort.clone();
        let last = cols.len().saturating_sub(1);
        let header_menu = self.header_menu.clone();
        // while a header is carried: which column it is, where it would land and the label that follows the mouse
        let dragged: Option<String> = self.reorder.as_ref().filter(|(_, _, active)| *active).map(|(k, _, _)| k.clone());
        let drawn: Vec<f32> = cols.iter().enumerate().map(|(i, c)| if i == last { self.drawn_width(&col_key(&c.col)) } else { c.width }).collect();
        let drop_x: Option<f32> = dragged.as_ref().map(|_| drawn[..self.boundary_for(&drawn, self.drag_x).min(drawn.len())].iter().sum());
        let ghost: Option<(f32, f32, String)> = dragged.as_ref().and_then(|k| {
            let i = cols.iter().position(|c| col_key(&c.col) == *k)?;
            let left: f32 = self.hscroll.bounds().origin.x.into();
            let scrolled: f32 = self.hscroll.offset().x.into();
            Some((self.drag_x - left - scrolled - drawn[i] / 2.0, drawn[i], cols[i].label.clone()))
        });
        let dragging = self.resizing.is_some() || self.reorder.is_some();
        let me = cx.entity();
        let header = div()
            .id("table-header")
            .relative()
            .flex()
            .flex_row()
            .h(px(HEADER_HEIGHT))
            .w_full()
            .min_w(px(total_w))
            .bg(t.panel2)
            .children(cols.iter().enumerate().map(|(i, c)| {
                let col = c.col.clone();
                let key = col_key(&c.col);
                let width = c.width;
                let active = sort.as_ref().filter(|(s, _)| *s == col).map(|(_, d)| *d);
                let label = match active {
                    Some(true) => format!("{} \u{25be}", c.label),
                    Some(false) => format!("{} \u{25b4}", c.label),
                    None => c.label.clone(),
                };
                let being_dragged = dragged.as_deref() == Some(key.as_str());
                let cell = div()
                    .id(("hdr", i))
                    .relative()
                    .when(being_dragged, |d| d.opacity(0.4))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px_2()
                    .border_r_1()
                    .border_color(t.bg)
                    .text_color(t.text)
                    .when(active.is_some(), |d| d.font_weight(FontWeight::BOLD))
                    .overflow_hidden()
                    .when(i == last, |d| d.flex_1().min_w(px(width)))
                    .when(i != last, |d| d.flex_none().w(px(width)))
                    .child(label)
                    .tooltip({
                        let tip: SharedString = format!("{}\nClick to sort \u{b7} then type to jump to a row\nRight-click to choose fields \u{b7} drag to reorder", c.label).into();
                        move |window, cx| Tooltip::new(tip.clone()).build(window, cx)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener({
                            let key = col_key(&c.col);
                            move |this, ev: &MouseDownEvent, _w, cx| {
                                this.suppress_click = false;
                                this.reorder = Some((key.clone(), ev.position.x.into(), false));
                                this.drag_x = ev.position.x.into();
                                cx.notify();
                            }
                        }),
                    )
                    .child(
                        div()
                            .id(("grip", i))
                            .absolute()
                            .right_0()
                            .top_0()
                            .h_full()
                            .w(px(5.0))
                            .cursor_col_resize()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _w, cx| {
                                    let x: f32 = ev.position.x.into();
                                    // start from the width the column is drawn at (the last one stretches), not the stored one
                                    let drawn_now = this.drawn_width(&key);
                                    this.resizing = Some((key.clone(), x, drawn_now));
                                    this.reorder = None;
                                    this.drag_x = x;
                                    cx.notify();
                                    cx.stop_propagation();
                                }),
                            ),
                    )
                    .on_click(cx.listener(move |this, _ev, w, cx| {
                        if std::mem::take(&mut this.suppress_click) {
                            return;
                        }
                        this.find_col = col.clone();
                        w.focus(&this.focus, cx);
                        let next = match &this.list.narrow.sort {
                            Some((s, desc)) if *s == col => Some((col.clone(), !*desc)),
                            _ => Some((col.clone(), false)),
                        };
                        this.set_sort(next, cx);
                    }));
                cell.into_any_element()
            }))
            .when_some(drop_x, |d, x| d.child(div().absolute().top_0().left(px((x - 1.0).max(0.0))).w(px(2.0)).h_full().bg(t.accent)))
            .when_some(ghost, |d, (x, w, label)| {
                d.child(div().absolute().top_0().left(px(x.max(0.0))).w(px(w)).h_full().flex().items_center().justify_center().bg(t.on).text_color(t.on_text).opacity(0.85).child(label))
            });
        let header = match header_menu {
            Some(f) => header.context_menu(move |menu, window, cx| f(menu, window, cx)).into_any_element(),
            None => header.into_any_element(),
        };
        let count = self.list.order.len();
        let cols2 = cols.clone();
        let widths = drawn.clone();
        let list = uniform_list(
            "station-rows",
            count,
            cx.processor(move |this, range: Range<usize>, _window, cx| {
                let t = tokens(cx).clone();
                // the list can have been swapped for a shorter one since the count was taken
                range
                    .filter(|vi| *vi < this.list.order.len())
                    .map(|vi| {
                        let effective = this.list.index.playing.get(&this.list.rows, this.list.order[vi] as usize);
                        let r = effective.as_ref();
                        let selected = this.list.selected.url() == Some(r.url.as_str());
                        let url = r.url.clone();
                        let row_for_click = r.clone();
                        let row_for_ctx = r.clone();
                        let el = div()
                            .id(("row", vi))
                            .flex()
                            .flex_row()
                            .h(px(ROW_HEIGHT))
                            .w_full()
                            .min_w(px(total_w))
                            .border_b_1()
                            .border_color(t.grid)
                            .when(selected, |d| d.bg(t.on).text_color(t.on_text))
                            .when(!selected, |d| d.text_color(t.text).hover(|h| h.bg(t.panel2)))
                            .children(cols2.iter().enumerate().map(|(ci, c)| {
                                let icon = if c.col == Col::Title { this.icons.as_ref().and_then(|f| f(r)) } else { None };
                                // the service mark stands in until the station's own picture arrives
                                let mark = if icon.is_none() && c.col == Col::Title { this.marks.as_ref().and_then(|f| f(r)) } else { None };
                                let text: SharedString = this.cell(r, &c.col).into();
                                // what the text has to fit into: the column without its padding, border and picture
                                let picture = if icon.is_some() || mark.is_some() { 22.0 } else { 0.0 };
                                let room = widths[ci] - 17.0 - picture;
                                let cell = div()
                                    .id(("cell", ci))
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .px_2()
                                    .border_r_1()
                                    .border_color(t.grid)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener({
                                            let col = c.col.clone();
                                            move |this, _ev: &MouseDownEvent, _w, _cx| this.find_col = col.clone()
                                        }),
                                    )
                                    .children(icon.map(|i| gpui_kit::img(ImageSource::Render(i)).w(px(16.0)).h(px(16.0)).flex_none().object_fit(ObjectFit::Contain)))
                                    .children(mark.map(|s| div().w(px(16.0)).h(px(16.0)).flex_none().flex().items_center().justify_center().text_size(px(13.0)).child(s)))
                                    .child(div().flex_1().min_w(px(0.0)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(text.clone()))
                                    .tooltip(move |window, cx| clipped_tip(&text, room, window, cx));
                                if ci + 1 == cols2.len() { cell.flex_1().min_w(px(c.width)) } else { cell.flex_none().w(px(c.width)) }
                            }))
                            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                window.focus(&this.focus, cx);
                                this.select_url(Some(url.clone()), cx);
                                if ev.click_count() >= 2 {
                                    cx.emit(TableEvent::Activate(row_for_click.clone()));
                                } else {
                                    cx.emit(TableEvent::Clicked(row_for_click.clone()));
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                    window.focus(&this.focus, cx);
                                    this.select_url(Some(row_for_ctx.url.clone()), cx);
                                    cx.emit(TableEvent::Context(row_for_ctx.clone(), ev.position));
                                }),
                            )
                            ;
                        match this.menu.clone() {
                            Some(f) => {
                                let row = r.clone();
                                el.context_menu(move |menu, window, cx| f(menu, &row, window, cx)).into_any_element()
                            }
                            None => el.into_any_element(),
                        }
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .w_full()
        .flex_1();
        div()
            .id("station-table")
            .track_focus(&self.focus)
            .key_context("StationTable")
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _w, cx| this.on_key(ev, cx)))
            .size_full()
            .flex()
            .flex_col()
            .bg(t.panel)
            .border_1()
            .border_color(if focused { t.accent } else { t.panel2 })
            .relative()
            // a drag of a header or of a header's edge follows the mouse over the whole window, not just over the table
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        if dragging {
                            let moving = me.clone();
                            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _w, cx| {
                                if phase != DispatchPhase::Bubble {
                                    return;
                                }
                                let x: f32 = ev.position.x.into();
                                let held = ev.pressed_button == Some(MouseButton::Left);
                                moving.update(cx, |this, cx| if held { this.drag_to(x, cx) } else { this.drag_end(x, cx) });
                            });
                            let done = me.clone();
                            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _w, cx| {
                                if phase == DispatchPhase::Bubble && ev.button == MouseButton::Left {
                                    let x: f32 = ev.position.x.into();
                                    done.update(cx, |this, cx| this.drag_end(x, cx));
                                }
                            });
                        }
                    },
                )
                .absolute()
                .size_0(),
            )
            // the rows and columns scroll in their own area; the two scroll bars sit in strips of their own beside and below it,
            // so the last row and the last column end before the bars instead of running under them
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .flex()
                            .flex_row()
                            .child(
                                div()
                                    .id("table-x")
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .h_full()
                                    .overflow_x_scroll()
                                    // a vertical wheel notch is for the rows (the list inside), not a sideways move of this strip
                                    .restrict_scroll_to_axis()
                                    .track_scroll(&self.hscroll)
                                    .child(div().min_w(px(total_w)).h_full().flex().flex_col().child(header).child(list)),
                            )
                            .child(div().w(Scrollbar::width()).flex_none().h_full()),
                    )
                    .child(div().h(Scrollbar::width()).flex_none().w_full()),
            )
            .child(div().absolute().top_0().right_0().w(Scrollbar::width()).h(px(HEADER_HEIGHT)).bg(t.panel2))
            .child(
                div()
                    .absolute()
                    .top(px(HEADER_HEIGHT))
                    .right_0()
                    .bottom(Scrollbar::width())
                    .w(Scrollbar::width())
                    .child(Scrollbar::vertical(&self.scroll).mode(ScrollbarMode::Always).viewport_from_layout()),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right(Scrollbar::width())
                    .bottom_0()
                    .h(Scrollbar::width())
                    .child(Scrollbar::horizontal(&self.hscroll).mode(ScrollbarMode::Always).viewport_from_layout()),
            )
            .when_some(self.find_note(), |d, (note, missed)| {
                d.child(div().absolute().left(px(12.0)).bottom(px(24.0)).px(px(14.0)).py(px(5.0)).rounded(px(12.0)).bg(t.panel2).border_1().border_color(if missed { rgb(0xcd5f5f).into() } else { t.accent }).text_color(t.text).font_weight(FontWeight::SEMIBOLD).child(note))
            })
    }
}

#[allow(dead_code)]
fn _unused(_: &FocusHandle) {}

#[cfg(test)]
include!("table.tests.rs");
