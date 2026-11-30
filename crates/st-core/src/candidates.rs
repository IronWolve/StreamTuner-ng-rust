//! Rows that are already typed, held to the rules of `station_row` without a trip through JSON: the fields move into
//! the result instead of being copied twice.

use crate::compat::{self, cut};
use crate::row::{coerce_extra, ExtraColumn, ExtraValue, Row, I31};
use crate::security::*;
use std::collections::{BTreeSet, HashSet};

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

/// Check a provider's rows: the first row of an address wins, at most `MAX_ROWS` are looked at.
pub fn check_rows(rows: Vec<Row>, local: bool, columns: &[ExtraColumn]) -> Checked {
    let mut out = Checked::default();
    let mut seen = HashSet::new();
    for candidate in rows.into_iter().take(MAX_ROWS) {
        for (key, _) in &candidate.extra {
            if !columns.iter().any(|c| &c.key == key) {
                out.ignored.insert(cut(key, 24));
            }
        }
        let given = (!candidate.homepage.is_empty(), !candidate.favicon.is_empty());
        match check_row(candidate, local, Some(columns)) {
            Ok(row) => {
                out.blank_homepage |= given.0 && row.homepage.is_empty();
                out.blank_favicon |= given.1 && row.favicon.is_empty();
                if seen.insert(row.url.clone()) {
                    out.rows.push(row);
                } else {
                    out.duplicates += 1;
                }
            }
            Err(refused) => out.rejected.push(reject_reason(&refused.to_value())),
        }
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

fn check_extra(extra: Vec<(String, ExtraValue)>, columns: Option<&[ExtraColumn]>) -> Vec<(String, ExtraValue)> {
    // a key given twice keeps its first place and its last value
    let mut merged: Vec<(String, ExtraValue)> = Vec::with_capacity(extra.len());
    for (key, value) in extra {
        match merged.iter_mut().find(|(have, _)| *have == key) {
            Some(slot) => slot.1 = value,
            None => merged.push((key, value)),
        }
    }
    let checked = merged.into_iter().filter_map(|(key, value)| {
        let declared = columns.map(|c| c.iter().find(|d| d.key == key));
        if !valid_extra_key(&key) || RESERVED_ROW_KEYS.contains(&key.as_str()) || is_secret_key(&key) || matches!(declared, Some(None)) {
            return None;
        }
        let value = coerce_extra(&value.to_value(), declared.flatten().map(|d| d.kind))?;
        (value != ExtraValue::Text(String::new())).then_some((key, value))
    });
    checked.take(MAX_EXTRA_COLUMNS).collect()
}

#[cfg(test)]
include!("candidates.tests.rs");
