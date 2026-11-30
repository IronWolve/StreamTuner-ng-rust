//! Rows that are already typed, held to the rules of `station_row` without a trip through JSON: the fields move into
//! the result instead of being copied twice.

use crate::compat::{self, cut};
use crate::row::{coerce_extra_owned, ExtraColumn, ExtraValue, Row, I31};
use crate::security::*;
use std::collections::hash_map::{Entry, RandomState};
use std::collections::{BTreeSet, HashMap};
use std::hash::BuildHasher;

/// What a provider's list came to.
#[derive(Debug, Default)]
pub struct Checked {
    pub rows: Vec<Row>,
    /// One reason per rejected row.
    pub rejected: Vec<String>,
    /// Extra keys the provider did not declare.
    pub ignored: BTreeSet<String>,
    /// A homepage, or a picture address, was given but was not a web address and was left empty on some rows.
    pub blank_homepage: bool,
    pub blank_favicon: bool,
    /// Rows that repeated an address already listed.
    pub duplicates: usize,
}

impl Checked {
    /// Lines for the provider's log about what a list lost without being rejected.
    pub fn notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        let blanked: Vec<&str> = [(self.blank_favicon, "favicon"), (self.blank_homepage, "homepage")].iter().filter(|(lost, _)| *lost).map(|(_, name)| *name).collect();
        if !blanked.is_empty() {
            notes.push(format!("{} given as something other than an http or https address was left empty on some rows", blanked.join(" and ")));
        }
        if self.duplicates > 0 {
            notes.push(format!("{} row(s) repeated a station address already listed and were dropped", self.duplicates));
        }
        notes
    }
}

enum UrlSlot {
    One(usize),
    Many(Vec<usize>),
}

fn cut_str(s: &str, n: usize) -> &str {
    if s.len() <= n {
        return s;
    }
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// Check a provider's rows: the first row of an address wins, at most `MAX_ROWS` are looked at.
pub fn check_rows(rows: Vec<Row>, local: bool, columns: &[ExtraColumn]) -> Checked {
    let mut out = Checked::default();
    let limit = rows.len().min(MAX_ROWS);
    out.rows.reserve(limit);
    let hasher = RandomState::new();
    let mut seen: HashMap<u64, UrlSlot> = HashMap::with_capacity(limit);
    for candidate in rows.into_iter().take(MAX_ROWS) {
        for (key, _) in &candidate.extra {
            if !columns.iter().any(|c| &c.key == key) {
                let name = cut_str(key, 24);
                if !out.ignored.contains(name) {
                    out.ignored.insert(name.to_string());
                }
            }
        }
        let given = (!candidate.homepage.is_empty(), !candidate.favicon.is_empty());
        match check_row(candidate, local, Some(columns)) {
            Ok(row) => {
                out.blank_homepage |= given.0 && row.homepage.is_empty();
                out.blank_favicon |= given.1 && row.favicon.is_empty();
                let hash = hasher.hash_one(row.url.as_str());
                let is_dup = match seen.entry(hash) {
                    Entry::Vacant(e) => {
                        e.insert(UrlSlot::One(out.rows.len()));
                        false
                    }
                    Entry::Occupied(mut e) => {
                        let slot = e.get_mut();
                        let dup = match slot {
                            UrlSlot::One(idx) => out.rows[*idx].url == row.url,
                            UrlSlot::Many(indices) => indices.iter().any(|&idx| out.rows[idx].url == row.url),
                        };
                        if !dup {
                            let new_idx = out.rows.len();
                            let prev_one = match slot {
                                UrlSlot::One(idx) => Some(*idx),
                                UrlSlot::Many(indices) => {
                                    indices.push(new_idx);
                                    None
                                }
                            };
                            if let Some(prev) = prev_one {
                                *slot = UrlSlot::Many(vec![prev, new_idx]);
                            }
                        }
                        dup
                    }
                };
                if is_dup {
                    out.duplicates += 1;
                } else {
                    out.rows.push(row);
                }
            }
            Err(refused) => out.rejected.push(reject_reason_url(&refused.url)),
        }
    }
    if out.rows.capacity() > 1024 && out.rows.len() * 2 < out.rows.capacity() {
        out.rows.shrink_to_fit();
    }
    out
}

fn limited(text: String) -> String {
    // a short text cannot hold more characters than it has bytes
    if text.len() <= 4096 { text } else { cut(&text, 4096) }
}

/// `station_row` of a typed row; a refused row comes back unchanged.
pub fn check_row(row: Row, local: bool, columns: Option<&[ExtraColumn]>) -> Result<Row, Row> {
    let url = tokenized_url(compat::strip(&row.url));
    if !valid_url(&url, true, false, local) {
        return Err(row);
    }
    let title = limited(row.title);
    let stripped = compat::strip(&title);
    let title = if stripped.is_empty() {
        redact_url(&url)
    } else if stripped.len() == title.len() {
        title
    } else {
        stripped.to_string()
    };
    let web = |address: String| if valid_url(&address, false, true, false) { address } else { String::new() };
    let count = |n: u32| n.min(I31 as u32);
    let source = if url.starts_with("audioaddict://") { Some("audioaddict".into()) } else { row.source.filter(|s| valid_id(s)) };
    Ok(Row {
        title,
        genre: limited(row.genre),
        country: limited(row.country),
        format: limited(row.format),
        description: limited(row.description),
        playing: limited(row.playing),
        listformat: limited(row.listformat),
        homepage: web(row.homepage),
        favicon: web(row.favicon),
        bitrate: count(row.bitrate),
        votes: count(row.votes),
        listeners: count(row.listeners),
        extra: check_extra(row.extra, columns),
        source,
        url,
    })
}

fn check_extra(mut extra: Vec<(String, ExtraValue)>, columns: Option<&[ExtraColumn]>) -> Vec<(String, ExtraValue)> {
    if extra.is_empty() {
        return extra;
    }
    if matches!(columns, Some([])) {
        extra.clear();
        return extra;
    }
    // Phase 1: keep only allowed keys, deduplicating in-place (a key given twice keeps its first place and its last value).
    let mut merged_len = 0usize;
    let total = extra.len();
    for read in 0..total {
        let key = &extra[read].0;
        if !valid_extra_key(key)
            || RESERVED_ROW_KEYS.contains(&key.as_str())
            || is_secret_key(key)
            || columns.is_some_and(|c| !c.iter().any(|d| d.key == *key))
        {
            continue;
        }
        if let Some(pos) = extra[..merged_len].iter().position(|(have, _)| have == key) {
            extra.swap(pos, read);
        } else {
            if merged_len != read {
                extra.swap(merged_len, read);
            }
            merged_len += 1;
        }
    }
    extra.truncate(merged_len);

    // Phase 2: coerce in-place, dropping invalid or empty text values, capped at MAX_EXTRA_COLUMNS.
    let mut out_len = 0usize;
    for read in 0..extra.len() {
        if out_len >= MAX_EXTRA_COLUMNS {
            break;
        }
        let kind = columns.and_then(|c| c.iter().find(|d| d.key == extra[read].0)).map(|d| d.kind);
        let raw = std::mem::replace(&mut extra[read].1, ExtraValue::Int(0));
        if let Some(coerced) = coerce_extra_owned(raw, kind) {
            if !matches!(&coerced, ExtraValue::Text(s) if s.is_empty()) {
                extra[read].1 = coerced;
                if out_len != read {
                    extra.swap(out_len, read);
                }
                out_len += 1;
            }
        }
    }
    extra.truncate(out_len);
    extra
}

#[cfg(test)]
include!("candidates.tests.rs");
