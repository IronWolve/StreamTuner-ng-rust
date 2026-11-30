//! The universal station row and its normalisation (the original's `station_row`).

use crate::compat::{self, cut};
use crate::security::*;
use serde_json::{Map, Number, Value};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtraKind {
    Text,
    Int,
    Float,
    Date,
}

impl ExtraKind {
    pub fn name(self) -> &'static str {
        match self {
            ExtraKind::Text => "text",
            ExtraKind::Int => "int",
            ExtraKind::Float => "float",
            ExtraKind::Date => "date",
        }
    }
}

/// One provider-declared extra table column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraColumn {
    pub label: String,
    pub key: String,
    pub kind: ExtraKind,
    /// Shown as a column until the user chooses otherwise; false: offered by the Fields box and the Columns menu only.
    pub shown: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExtraValue {
    Text(String),
    Int(i64),
    Float(f64),
}

impl ExtraValue {
    pub fn to_value(&self) -> Value {
        match self {
            ExtraValue::Text(s) => Value::String(s.clone()),
            ExtraValue::Int(i) => Value::Number((*i).into()),
            ExtraValue::Float(f) => Number::from_f64(*f).map_or(Value::Null, Value::Number),
        }
    }
}

impl ExtraColumn {
    pub fn new(label: &str, key: &str, kind: ExtraKind, shown: bool) -> ExtraColumn {
        ExtraColumn { label: label.into(), key: key.into(), kind, shown }
    }
}

/// A normalised station row. Field order of `to_value` is the stored order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Row {
    pub url: String,
    pub title: String,
    pub genre: String,
    pub country: String,
    pub format: String,
    pub description: String,
    pub playing: String,
    pub listformat: String,
    pub homepage: String,
    pub favicon: String,
    pub bitrate: u32,
    pub votes: u32,
    pub listeners: u32,
    pub extra: Vec<(String, ExtraValue)>,
    pub source: Option<String>,
}

impl Row {
    /// The provider row builder (`make_row`): `listformat` defaults to `pls`.
    pub fn make(title: &str, url: &str) -> Row {
        Row { title: compat::strip(title).to_string(), url: compat::strip(url).to_string(), listformat: "pls".into(), ..Row::default() }
    }

    /// Add one of the feed's own fields as the directory sent it. Nothing is added for a missing or empty value; the
    /// host then converts it to the kind the column declares.
    pub fn push_extra(&mut self, key: &str, value: Option<&Value>) {
        let value = match value {
            Some(Value::String(s)) if !s.is_empty() => ExtraValue::Text(s.clone()),
            Some(Value::Number(n)) => match (n.as_i64(), n.as_f64()) {
                (Some(i), _) => ExtraValue::Int(i),
                (None, Some(f)) => ExtraValue::Float(f),
                _ => return,
            },
            Some(Value::Bool(b)) => ExtraValue::Int(i64::from(*b)),
            _ => return,
        };
        self.extra.push((key.into(), value));
    }

    pub fn push_extra_text(&mut self, key: &str, text: impl Into<String>) {
        let text = text.into();
        if !text.is_empty() {
            self.extra.push((key.into(), ExtraValue::Text(text)));
        }
    }

    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("url".into(), self.url.clone().into());
        m.insert("title".into(), self.title.clone().into());
        m.insert("genre".into(), self.genre.clone().into());
        m.insert("country".into(), self.country.clone().into());
        m.insert("format".into(), self.format.clone().into());
        m.insert("description".into(), self.description.clone().into());
        m.insert("playing".into(), self.playing.clone().into());
        m.insert("listformat".into(), self.listformat.clone().into());
        m.insert("homepage".into(), self.homepage.clone().into());
        m.insert("favicon".into(), self.favicon.clone().into());
        m.insert("bitrate".into(), self.bitrate.into());
        m.insert("votes".into(), self.votes.into());
        m.insert("listeners".into(), self.listeners.into());
        if !self.extra.is_empty() {
            let mut e = Map::new();
            for (k, v) in &self.extra {
                e.insert(k.clone(), v.to_value());
            }
            m.insert("extra".into(), Value::Object(e));
        }
        if let Some(s) = &self.source {
            m.insert("_source".into(), s.clone().into());
        }
        Value::Object(m)
    }
}

pub(crate) const I31: i128 = (1 << 31) - 1;
const I53: i128 = 1 << 53;

/// Lenient integer conversion of a JSON value; `None` where the original rejects it.
pub fn lenient_int(v: &Value) -> Option<i128> {
    match v {
        Value::Bool(b) => Some(*b as i128),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(i as i128)
            } else if let Some(u) = n.as_u64() {
                Some(u as i128)
            } else {
                let f = n.as_f64()?;
                if f.is_finite() { Some(f.trunc() as i128) } else { None }
            }
        }
        Value::String(s) => compat::int_from_str(s),
        _ => None,
    }
}

/// A count field as the host reads it: lenient integer rules, clamped to 0..=2^31-1.
pub fn to_count(v: Option<&Value>) -> u32 {
    v.and_then(lenient_int).map_or(0, |i| i.clamp(0, I31) as u32)
}

fn clean_extra_text_owned(mut s: String, lim: usize) -> String {
    if s.bytes().any(|b| b < 0x20 || b == 0x7f) {
        s = compat::control_to_space(&s);
    }
    if s.len() > lim {
        if let Some((i, _)) = s.char_indices().nth(lim) {
            s.truncate(i);
        }
    }
    let (start, len) = {
        let stripped = compat::strip(&s);
        (stripped.as_ptr() as usize - s.as_ptr() as usize, stripped.len())
    };
    if len == 0 {
        s.clear();
    } else if len < s.len() {
        s.truncate(start + len);
        if start > 0 {
            s.drain(..start);
        }
    }
    s
}

/// Typed equivalent of `coerce_extra(&value.to_value(), kind)` operating in-place on `Text` without JSON round-trips.
pub(crate) fn coerce_extra_owned(value: ExtraValue, kind: Option<ExtraKind>) -> Option<ExtraValue> {
    match kind {
        Some(ExtraKind::Int) => match value {
            ExtraValue::Int(i) => Some(ExtraValue::Int((i as i128).clamp(-I53, I53) as i64)),
            ExtraValue::Float(f) => f.is_finite().then(|| ExtraValue::Int((f.trunc() as i128).clamp(-I53, I53) as i64)),
            ExtraValue::Text(s) => compat::int_from_str(&s).map(|i| ExtraValue::Int(i.clamp(-I53, I53) as i64)),
        },
        Some(ExtraKind::Float) => {
            let f = match value {
                ExtraValue::Int(i) => Some(i as f64),
                ExtraValue::Float(f) => Some(f),
                ExtraValue::Text(s) => compat::float_from_str(&s),
            }?;
            f.is_finite().then_some(ExtraValue::Float(f))
        }
        Some(k @ (ExtraKind::Text | ExtraKind::Date)) => {
            let lim = if k == ExtraKind::Date { 32 } else { MAX_EXTRA_TEXT };
            let s = match value {
                ExtraValue::Text(s) => clean_extra_text_owned(s, lim),
                ExtraValue::Int(i) => i.to_string(),
                ExtraValue::Float(f) => {
                    if !f.is_finite() {
                        return None;
                    }
                    clean_extra_text_owned(compat::float_repr(f), lim)
                }
            };
            Some(ExtraValue::Text(s))
        }
        None => match value {
            ExtraValue::Text(s) => Some(ExtraValue::Text(clean_extra_text_owned(s, MAX_EXTRA_TEXT))),
            ExtraValue::Int(i) => Some(ExtraValue::Int((i as i128).clamp(-I53, I53) as i64)),
            ExtraValue::Float(f) => f.is_finite().then_some(ExtraValue::Float(f)),
        },
    }
}

pub(crate) fn coerce_extra(value: &Value, kind: Option<ExtraKind>) -> Option<ExtraValue> {
    // bool counts as int
    let as_int_bool;
    let value = if let Value::Bool(b) = value {
        as_int_bool = Value::Number((*b as i64).into());
        &as_int_bool
    } else {
        value
    };
    match kind {
        Some(ExtraKind::Int) => lenient_int(value).map(|i| ExtraValue::Int(i.clamp(-I53, I53) as i64)),
        Some(ExtraKind::Float) => {
            let f = match value {
                Value::Number(n) => n.as_f64(),
                Value::String(s) => compat::float_from_str(s),
                _ => None,
            }?;
            f.is_finite().then_some(ExtraValue::Float(f))
        }
        Some(k @ (ExtraKind::Text | ExtraKind::Date)) => {
            let s = match value {
                Value::String(s) => s.clone(),
                Value::Number(n) => {
                    if n.is_f64() { compat::float_repr(n.as_f64()?) } else { n.to_string() }
                }
                _ => return None,
            };
            let lim = if k == ExtraKind::Date { 32 } else { MAX_EXTRA_TEXT };
            Some(ExtraValue::Text(compat::strip(&cut(&compat::control_to_space(&s), lim)).to_string()))
        }
        None => match value {
            Value::String(s) => Some(ExtraValue::Text(compat::strip(&cut(&compat::control_to_space(s), MAX_EXTRA_TEXT)).to_string())),
            Value::Number(n) => {
                if n.is_f64() {
                    let f = n.as_f64()?;
                    f.is_finite().then_some(ExtraValue::Float(f))
                } else {
                    lenient_int(value).map(|i| ExtraValue::Int(i.clamp(-I53, I53) as i64))
                }
            }
            _ => None,
        },
    }
}

/// Bound a row's `extra` object. With `columns` only declared keys survive.
pub fn clean_extra(value: Option<&Value>, columns: Option<&[ExtraColumn]>) -> Vec<(String, ExtraValue)> {
    let Some(Value::Object(m)) = value else { return Vec::new() };
    let mut out = Vec::new();
    for (key, raw) in m {
        if out.len() >= MAX_EXTRA_COLUMNS {
            break;
        }
        let declared = columns.map(|c| c.iter().find(|d| &d.key == key));
        if !valid_extra_key(key)
            || RESERVED_ROW_KEYS.contains(&key.as_str())
            || is_secret_key(key)
            || matches!(declared, Some(None))
        {
            continue;
        }
        let kind = declared.flatten().map(|d| d.kind);
        if let Some(c) = coerce_extra(raw, kind) {
            if c != ExtraValue::Text(String::new()) {
                out.push((key.clone(), c));
            }
        }
    }
    out
}

/// Validate a provider's `extra_columns` declaration; `problems` receives a short reason per bad entry.
pub fn valid_columns(decl: &[ExtraColumn], problems: &mut Vec<String>) -> Vec<ExtraColumn> {
    let mut out: Vec<ExtraColumn> = Vec::new();
    for item in decl {
        if out.len() >= MAX_EXTRA_COLUMNS {
            problems.push(format!("more than {MAX_EXTRA_COLUMNS} extra columns; the rest are ignored"));
            break;
        }
        let label = compat::strip(&compat::control_to_space(&item.label)).to_string();
        if label.is_empty() || label.chars().count() > 24 {
            problems.push("column label must be 1-24 characters".into());
        } else if !valid_extra_key(&item.key) {
            problems.push(format!("column key '{}' must be lowercase letters, digits or _ (max 24)", cut(&item.key, 30)));
        } else if RESERVED_ROW_KEYS.contains(&item.key.as_str()) {
            problems.push(format!("column key '{}' is a built-in field name", item.key));
        } else if is_secret_key(&item.key) {
            problems.push(format!("column key '{}' looks like a credential name", item.key));
        } else if out.iter().any(|d| d.key == item.key) {
            problems.push(format!("column key '{}' is declared twice", item.key));
        } else {
            out.push(ExtraColumn { label, key: item.key.clone(), kind: item.kind, shown: item.shown });
        }
    }
    out
}

fn text_field(m: &Map<String, Value>, key: &str) -> String {
    match m.get(key) {
        Some(Value::String(s)) => cut(s, 4096),
        _ => String::new(),
    }
}

/// Normalise one candidate row (`local` admits `file://` URLs for providers that declared them).
pub fn station_row(value: &Value, local: bool, columns: Option<&[ExtraColumn]>) -> Option<Row> {
    let m = value.as_object()?;
    let Value::String(raw) = m.get("url")? else { return None };
    let url = tokenized_url(compat::strip(raw));
    if !valid_url(&url, true, false, local) {
        return None;
    }
    let mut row = Row {
        genre: text_field(m, "genre"),
        country: text_field(m, "country"),
        format: text_field(m, "format"),
        description: text_field(m, "description"),
        playing: text_field(m, "playing"),
        listformat: text_field(m, "listformat"),
        ..Row::default()
    };
    let title = text_field(m, "title");
    let title = compat::strip(&title);
    row.title = if title.is_empty() { redact_url(&url) } else { title.to_string() };
    for (key, slot) in [("homepage", &mut row.homepage), ("favicon", &mut row.favicon)] {
        if let Some(Value::String(s)) = m.get(key) {
            if valid_url(s, false, true, false) {
                *slot = s.clone();
            }
        }
    }
    row.bitrate = to_count(m.get("bitrate"));
    row.votes = to_count(m.get("votes"));
    row.listeners = to_count(m.get("listeners"));
    row.extra = clean_extra(m.get("extra"), columns);
    if let Some(Value::String(s)) = m.get("_source") {
        if valid_id(s) {
            row.source = Some(s.clone());
        }
    }
    if url.starts_with("audioaddict://") {
        row.source = Some("audioaddict".into());
    }
    row.url = url;
    Some(row)
}

/// Normalise a list of candidates: first URL wins, at most `MAX_ROWS`.
pub fn station_rows(
    value: &Value,
    local: bool,
    rejected: Option<&mut Vec<String>>,
    columns: Option<&[ExtraColumn]>,
    ignored: Option<&mut BTreeSet<String>>,
) -> Vec<Row> {
    let Value::Array(list) = value else { return Vec::new() };
    station_candidates(list, local, rejected, columns, ignored)
}

pub fn station_candidates<T: std::borrow::Borrow<Value>>(
    candidates: impl IntoIterator<Item = T>,
    local: bool,
    mut rejected: Option<&mut Vec<String>>,
    columns: Option<&[ExtraColumn]>,
    mut ignored: Option<&mut BTreeSet<String>>,
) -> Vec<Row> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for candidate in candidates.into_iter().take(MAX_ROWS) {
        let cand = candidate.borrow();
        let row = station_row(cand, local, columns);
        if let (Some(ign), Some(cols), Some(Value::Object(extra))) =
            (ignored.as_deref_mut(), columns, cand.get("extra"))
        {
            for k in extra.keys() {
                if !cols.iter().any(|c| &c.key == k) {
                    ign.insert(cut(k, 24));
                }
            }
        }
        if row.is_none() {
            if let Some(r) = rejected.as_deref_mut() {
                r.push(reject_reason(cand));
            }
        }
        if let Some(row) = row {
            if seen.insert(row.url.clone()) {
                out.push(row);
            }
        }
    }
    out
}
