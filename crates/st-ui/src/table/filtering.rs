//! What narrows the list: the search text of a row, the field filters and the values they read.

use super::*;

/// A moment as the machine writes it (`2026-11-06T18:02:59Z`, or `2026-11-06 18:02:59` in UTC), if it reads as one.
pub(super) fn parse_utc(text: &str) -> Option<chrono::DateTime<chrono::Utc>> {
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
pub(super) fn on_or_after<Tz: chrono::TimeZone>(text: &str, day: chrono::NaiveDate, tz: &Tz) -> bool {
    let t = text.trim();
    let moment = parse_utc(t)
        .or_else(|| ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M"].iter().find_map(|f| chrono::NaiveDateTime::parse_from_str(t, f).ok()).map(|n| n.and_utc()))
        .or_else(|| parse_day(t).and_then(|d| d.and_hms_opt(0, 0, 0)).map(|n| n.and_utc()));
    moment.is_some_and(|m| m.with_timezone(tz).date_naive() >= day)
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

/// The number in a field, when the row has one. The built-in counts are always numbers (0 shows as blank).
pub(super) fn num_opt(r: &Row, c: &Col) -> Option<f64> {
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

pub(super) fn prepare_filter(filter: FieldFilter) -> FieldFilter {
    match filter {
        FieldFilter::Text { text, exact } => FieldFilter::Text { text: st_core::compat::case_fold(text.trim()), exact },
        other => other,
    }
}

pub(super) fn passes_prepared(r: &Row, col: &Col, f: &FieldFilter) -> bool {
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

/// How the loaded rows are narrowed and ordered: the search box, the Fields box and the sort `(column, descending,
/// numeric)`.
pub(super) struct Query<'a> {
    pub(super) filter: &'a str,
    pub(super) fields: &'a [(Col, FieldFilter)],
    pub(super) sort: Option<(&'a Col, bool, bool)>,
}

/// Does a row (with its search text) pass the search box and the Fields box?
pub(super) fn row_shown(r: &Row, haystack: &str, q: &Query) -> bool {
    (q.filter.is_empty() || haystack.contains(q.filter)) && q.fields.iter().all(|(c, f)| passes_prepared(r, c, f))
}

pub(super) fn extra_text(r: &Row, key: &str, numeric_int: bool) -> String {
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
    pub(super) fn search_text(r: &Row) -> String {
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

    pub fn set_filter(&mut self, text: &str, cx: &mut Context<Self>) {
        self.list.narrow.filter = st_core::compat::case_fold(text.trim());
        self.rebuild(cx);
    }

    /// Replace the Fields box's filters (empty ones are dropped).
    pub fn set_field_filters(&mut self, filters: Vec<(Col, FieldFilter)>, cx: &mut Context<Self>) {
        self.list.narrow.fields = filters.into_iter().filter(|(_, f)| !f.is_empty()).map(|(col, f)| (col, prepare_filter(f))).collect();
        self.rebuild(cx);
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

    pub(super) fn raw_str<'a>(r: &'a Row, c: &Col) -> Option<std::borrow::Cow<'a, str>> {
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

    pub(super) fn raw_text(r: &Row, c: &Col) -> String {
        if let Some(s) = Self::raw_str(r, c) {
            return s.into_owned();
        }
        match c {
            Col::Extra(k) => extra_text(r, k, false),
            _ => String::new(),
        }
    }

    pub(super) fn key_text(r: &Row, c: &Col) -> String {
        match Self::raw_str(r, c) {
            Some(s) => s.to_lowercase(),
            None => Self::raw_text(r, c).to_lowercase(),
        }
    }
}
