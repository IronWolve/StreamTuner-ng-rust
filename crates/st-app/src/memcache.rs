//! The in-memory LRU of loaded station lists (plan 5.4): 24 entries, 100,000 rows in total, 128 MiB estimated.
//! Ages are monotonic; a disk hit records the file's age; "mark stale" sets an explicit never-fetched state.

use st_core::Row;
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_ENTRIES: usize = 24;
const MAX_ROWS: usize = 100_000;
const MAX_BYTES: usize = 128 << 20;

/// When a snapshot was fetched: a monotonic stamp, an aged disk-cache stamp, or none (never fetched / expired by a Reload).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stamp {
    At(Instant),
    Aged { recorded: Instant, prior_age: Duration },
    Stale,
}

impl Stamp {
    /// A stamp for data that is `age_secs` old now (a disk hit). An age that is not a number or does not fit a
    /// `Duration` (a damaged cache stamp) counts as expired; the panicking constructor is never used.
    pub fn aged(age_secs: f64) -> Stamp {
        if age_secs.is_nan() {
            return Stamp::Stale;
        }
        let Ok(prior_age) = Duration::try_from_secs_f64(age_secs.max(0.0)) else { return Stamp::Stale };
        Stamp::Aged { recorded: Instant::now(), prior_age }
    }

    fn age_at(&self, now: Instant) -> Option<Duration> {
        match *self {
            Stamp::At(recorded) => Some(now.saturating_duration_since(recorded)),
            Stamp::Aged { recorded, prior_age } => Some(prior_age.saturating_add(now.saturating_duration_since(recorded))),
            Stamp::Stale => None,
        }
    }

    pub fn age(&self) -> Option<Duration> {
        self.age_at(Instant::now())
    }

    /// Fresh enough to serve without a background refresh (under six hours).
    pub fn is_fresh(&self) -> bool {
        self.age().is_some_and(|a| a < Duration::from_secs(6 * 3600))
    }
}

/// `512 + sum over the top-level string fields of (64 + 4 * chars)`; `extra` is not counted.
pub fn row_cost(r: &Row) -> usize {
    let s = |x: &str| 64 + 4 * x.chars().count();
    512 + s(&r.url) + s(&r.title) + s(&r.genre) + s(&r.country) + s(&r.format) + s(&r.description) + s(&r.playing) + s(&r.listformat) + s(&r.homepage) + s(&r.favicon)
}

pub struct Entry {
    pub key: (String, String),
    pub rows: Arc<Vec<Row>>,
    pub stamp: Stamp,
    cost: usize,
}

#[derive(Default)]
pub struct MemCache {
    entries: Vec<Entry>, // most recent last
}

impl MemCache {
    pub fn new() -> MemCache {
        MemCache::default()
    }

    /// Insert; a list over the row or byte limit is rejected and the previous snapshot kept.
    pub fn put(&mut self, cid: &str, cat: &str, rows: Arc<Vec<Row>>, stamp: Stamp) -> bool {
        let cost: usize = rows.iter().map(row_cost).sum();
        self.put_prepared(cid, cat, rows, stamp, cost)
    }

    pub(crate) fn put_prepared(&mut self, cid: &str, cat: &str, rows: Arc<Vec<Row>>, stamp: Stamp, cost: usize) -> bool {
        if rows.len() > MAX_ROWS || cost > MAX_BYTES {
            return false;
        }
        let key = (cid.to_string(), cat.to_string());
        self.entries.retain(|e| e.key != key);
        self.entries.push(Entry { key, rows, stamp, cost });
        loop {
            let total_rows: usize = self.entries.iter().map(|e| e.rows.len()).sum();
            let total_cost: usize = self.entries.iter().map(|e| e.cost).sum();
            if self.entries.len() <= MAX_ENTRIES && total_rows <= MAX_ROWS && total_cost <= MAX_BYTES {
                break;
            }
            if self.entries.len() <= 1 {
                break;
            }
            self.entries.remove(0);
        }
        true
    }

    /// A read moves the entry to most-recent.
    pub fn get(&mut self, cid: &str, cat: &str) -> Option<(Arc<Vec<Row>>, Stamp)> {
        let i = self.entries.iter().position(|e| e.key.0 == cid && e.key.1 == cat)?;
        let e = self.entries.remove(i);
        let out = (e.rows.clone(), e.stamp);
        self.entries.push(e);
        Some(out)
    }

    pub fn peek_stamp(&self, cid: &str, cat: &str) -> Option<Stamp> {
        self.entries.iter().find(|e| e.key.0 == cid && e.key.1 == cat).map(|e| e.stamp)
    }

    pub(crate) fn peek_rows(&self, cid: &str, cat: &str) -> Option<Arc<Vec<Row>>> {
        self.entries.iter().find(|e| e.key.0 == cid && e.key.1 == cat).map(|e| e.rows.clone())
    }

    /// Mark every snapshot of a source stale (Reload keeps the rows but they count as expired).
    pub fn mark_stale(&mut self, cid: &str) {
        for e in self.entries.iter_mut().filter(|e| e.key.0 == cid) {
            e.stamp = Stamp::Stale;
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The union of a source's category snapshots at least as new as `all`'s, ordered by stamp, de-duplicated by URL
    /// (the later row replaces the earlier at its first-seen position).
    pub fn union_for_all(&self, cid: &str, all_cat: &str) -> Option<Vec<Row>> {
        let parts = self.parts_for_all(cid, all_cat);
        (!parts.is_empty()).then(|| Self::merge_parts(&parts).into_iter().cloned().collect())
    }

    pub(crate) fn parts_for_all(&self, cid: &str, all_cat: &str) -> Vec<Arc<Vec<Row>>> {
        let now = Instant::now();
        let all_age = self.entries.iter().find(|e| e.key.0 == cid && e.key.1 == all_cat).map(|e| e.stamp.age_at(now));
        let mut parts: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|e| e.key.0 == cid && !e.key.1.starts_with('\u{2605}') || (e.key.0 == cid && e.key.1 == all_cat))
            .filter(|e| match (all_age, e.stamp.age_at(now)) {
                (Some(Some(a)), Some(s)) => s <= a,
                (Some(None), _) => true,
                (_, None) => false,
                (None, Some(_)) => true,
            })
            .collect();
        parts.sort_by_key(|e| e.stamp.age_at(now).map(std::cmp::Reverse));
        parts.into_iter().map(|entry| entry.rows.clone()).collect()
    }

    pub(crate) fn merge_parts(parts: &[Arc<Vec<Row>>]) -> Vec<&Row> {
        let mut index: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        let mut out = Vec::new();
        for e in parts {
            for r in e.iter() {
                match index.get(r.url.as_str()) {
                    Some(&i) => out[i] = r,
                    None => {
                        index.insert(r.url.as_str(), out.len());
                        out.push(r);
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
include!("memcache.tests.rs");
