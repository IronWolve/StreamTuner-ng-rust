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

fn parse_moment_utc(t: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    parse_utc(t).or_else(|| {
        ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M"]
            .iter()
            .find_map(|f| chrono::NaiveDateTime::parse_from_str(t, f).ok())
            .map(|n| n.and_utc())
    })
}

/// Is the stored moment (UTC text; a bare calendar date is compared directly as a day) on or after `day` as the zone
/// `tz` counts days?
pub(super) fn on_or_after<Tz: chrono::TimeZone>(text: &str, day: chrono::NaiveDate, tz: &Tz) -> bool {
    let t = text.trim();
    if let Some(d) = parse_day(t) {
        return d >= day;
    }
    parse_moment_utc(t).is_some_and(|m| m.with_timezone(tz).date_naive() >= day)
}

/// UTC instant corresponding to local midnight on `day`, when no offset change occurs within two hours on either side.
fn local_midnight_utc(day: chrono::NaiveDate) -> Option<chrono::DateTime<chrono::Utc>> {
    use chrono::TimeZone as _;
    let naive = day.and_hms_opt(0, 0, 0)?;
    match chrono::Local.from_local_datetime(&naive) {
        chrono::LocalResult::Single(dt) => {
            let utc = dt.with_timezone(&chrono::Utc);
            let before = (utc - chrono::TimeDelta::hours(2)).with_timezone(&chrono::Local);
            let after = (utc + chrono::TimeDelta::hours(2)).with_timezone(&chrono::Local);
            if before.offset() == dt.offset() && after.offset() == dt.offset() {
                Some(utc)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn on_or_after_local(text: &str, day: chrono::NaiveDate, utc_cutoff: Option<chrono::DateTime<chrono::Utc>>) -> bool {
    let Some(cut) = utc_cutoff else {
        return on_or_after(text, day, &chrono::Local);
    };
    let t = text.trim();
    if let Some(d) = parse_day(t) {
        return d >= day;
    }
    parse_moment_utc(t).is_some_and(|m| m >= cut)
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
            Some(ExtraValue::Float(f)) => f.is_finite().then_some(*f),
            Some(ExtraValue::Text(t)) => t.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
            None => None,
        },
        _ => None,
    }
}

/// Pre-parsed execution form of a `FieldFilter`, compiled once per rebuild instead of per row.
pub(super) enum PreparedFilter {
    Empty,
    Text { folded: String, exact: bool, ascii: bool },
    Range { min: Option<f64>, max: Option<f64> },
    Since { day: chrono::NaiveDate, utc_cutoff: Option<chrono::DateTime<chrono::Utc>> },
}

impl PreparedFilter {
    pub(super) fn compile(f: &FieldFilter) -> PreparedFilter {
        match f {
            FieldFilter::Text { text, exact } => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    return PreparedFilter::Empty;
                }
                let folded = if trimmed.is_ascii() {
                    trimmed.to_ascii_lowercase()
                } else {
                    st_core::compat::case_fold(trimmed)
                };
                let ascii = folded.is_ascii();
                PreparedFilter::Text { folded, exact: *exact, ascii }
            }
            FieldFilter::Range { min, max } => {
                if min.is_none() && max.is_none() {
                    PreparedFilter::Empty
                } else {
                    PreparedFilter::Range { min: *min, max: *max }
                }
            }
            FieldFilter::Since(day) => match parse_day(day) {
                Some(d) => PreparedFilter::Since { day: d, utc_cutoff: local_midnight_utc(d) },
                None => PreparedFilter::Empty,
            },
        }
    }
}

fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.len() < needle_lower.len() {
        return false;
    }
    let first = needle_lower[0];
    let last_start = haystack.len() - needle_lower.len();
    for i in 0..=last_start {
        if haystack[i].to_ascii_lowercase() == first && haystack[i..i + needle_lower.len()].eq_ignore_ascii_case(needle_lower) {
            return true;
        }
    }
    false
}

/// Does this row pass the filter of this field?
pub fn passes(r: &Row, col: &Col, f: &FieldFilter) -> bool {
    let compiled = PreparedFilter::compile(f);
    let source = if *col == Col::Source { crate::address::source_provider() } else { None };
    passes_compiled(r, col, &compiled, None, source.as_ref())
}

pub(super) fn prepare_filter(filter: FieldFilter) -> FieldFilter {
    match filter {
        FieldFilter::Text { text, exact } => FieldFilter::Text { text: st_core::compat::case_fold(text.trim()), exact },
        other => other,
    }
}

pub(super) fn passes_compiled(
    r: &Row,
    col: &Col,
    f: &PreparedFilter,
    playing_override: Option<&str>,
    source: Option<&crate::address::SourceFn>,
) -> bool {
    match f {
        PreparedFilter::Empty => true,
        PreparedFilter::Text { folded, exact, ascii } => {
            let raw = match (*col == Col::Playing, playing_override) {
                (true, Some(p)) => std::borrow::Cow::Borrowed(p),
                _ => raw_str_with(r, col, source),
            };
            let v = raw.trim();
            if *ascii && v.is_ascii() {
                if *exact {
                    v.eq_ignore_ascii_case(folded)
                } else {
                    contains_ascii_ci(v.as_bytes(), folded.as_bytes())
                }
            } else {
                // folded as the search box folds, so "strasse" finds "Stra\u{df}e" in both
                let folded_v = st_core::compat::case_fold(v);
                if *exact { folded_v == *folded } else { folded_v.contains(folded.as_str()) }
            }
        }
        PreparedFilter::Range { min, max } => match num_opt(r, col) {
            Some(n) => min.is_none_or(|m| n >= m) && max.is_none_or(|m| n <= m),
            None => false,
        },
        PreparedFilter::Since { day, utc_cutoff } => {
            let raw = match (*col == Col::Playing, playing_override) {
                (true, Some(p)) => std::borrow::Cow::Borrowed(p),
                _ => raw_str_with(r, col, source),
            };
            on_or_after_local(&raw, *day, *utc_cutoff)
        }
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
    row_shown_with(r, haystack, q, None)
}

pub(super) fn row_shown_with(r: &Row, haystack: &str, q: &Query, playing_override: Option<&str>) -> bool {
    if !q.filter.is_empty() && !haystack.contains(q.filter) {
        return false;
    }
    if q.fields.is_empty() {
        return true;
    }
    let source = q.fields.iter().any(|(c, _)| *c == Col::Source).then(crate::address::source_provider).flatten();
    q.fields.iter().all(|(c, f)| passes_compiled(r, c, &PreparedFilter::compile(f), playing_override, source.as_ref()))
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

pub(super) fn raw_str_with<'a>(r: &'a Row, c: &Col, source: Option<&crate::address::SourceFn>) -> std::borrow::Cow<'a, str> {
    use std::borrow::Cow::{Borrowed, Owned};
    match c {
        Col::Title => Borrowed(&r.title),
        Col::Genre => Borrowed(&r.genre),
        Col::Format => Borrowed(&r.format),
        Col::Country => Borrowed(&r.country),
        Col::Description => Borrowed(&r.description),
        Col::Playing => Borrowed(&r.playing),
        Col::Url => crate::address::shown(&r.url),
        Col::Homepage => Borrowed(&r.homepage),
        Col::Listformat => Borrowed(&r.listformat),
        Col::Source => Owned(source.map(|f| f(r)).unwrap_or_default()),
        Col::Extra(k) => match r.extra.iter().find(|(x, _)| x == k).map(|(_, v)| v) {
            Some(ExtraValue::Text(s)) => Borrowed(s),
            Some(ExtraValue::Int(i)) => Owned(i.to_string()),
            Some(ExtraValue::Float(f)) => Owned(format!("{f}")),
            None => Borrowed(""),
        },
        _ => Borrowed(""),
    }
}

pub(super) fn list_value_counts(rows: &[Row], playing: &PlayingRows, col: &Col, limit: usize) -> Vec<(String, usize)> {
    if limit == 0 {
        return Vec::new();
    }
    let source = if *col == Col::Source { crate::address::source_provider() } else { None };
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (idx, r) in rows.iter().enumerate() {
        let raw = if *col == Col::Playing {
            std::borrow::Cow::Borrowed(playing.text(rows, idx))
        } else {
            raw_str_with(r, col, source.as_ref())
        };
        let v = raw.trim();
        if !v.is_empty() {
            if let Some(n) = counts.get_mut(v) {
                *n += 1;
            } else {
                let owned = match raw {
                    std::borrow::Cow::Owned(s) if v.len() == s.len() => s,
                    _ => v.to_string(),
                };
                counts.insert(owned, 1);
            }
        }
    }
    let cmp = |a: &(String, usize), b: &(String, usize)| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0));
    let mut out: Vec<(String, usize)> = counts.into_iter().collect();
    if out.len() > limit {
        out.select_nth_unstable_by(limit, cmp);
        out.truncate(limit);
    }
    out.sort_by(cmp);
    out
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
        let folded = st_core::compat::case_fold(text.trim());
        if folded == self.list.narrow.filter {
            return;
        }
        self.list.narrow.filter = folded;
        self.rebuild(cx);
    }

    /// Replace the Fields box's filters (empty ones are dropped).
    pub fn set_field_filters(&mut self, filters: Vec<(Col, FieldFilter)>, cx: &mut Context<Self>) {
        self.list.narrow.fields = filters.into_iter().filter(|(_, f)| !f.is_empty()).map(|(col, f)| (col, prepare_filter(f))).collect();
        self.rebuild(cx);
    }

    /// The most common values of a text field among the loaded stations, with their counts (for the pick list).
    pub fn value_counts(&self, col: &Col, limit: usize) -> Vec<(String, usize)> {
        list_value_counts(&self.list.rows, &self.list.index.playing, col, limit)
    }

    pub(super) fn key_text_with(r: &Row, c: &Col, source: Option<&crate::address::SourceFn>) -> String {
        raw_str_with(r, c, source).to_lowercase()
    }

    #[cfg(test)]
    pub(super) fn key_text(r: &Row, c: &Col) -> String {
        let source = if *c == Col::Source { crate::address::source_provider() } else { None };
        Self::key_text_with(r, c, source.as_ref())
    }
}
