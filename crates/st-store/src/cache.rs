//! The on-disk category cache (plan 6.3): `cache/<cid>__<sha1(cat)[:16]>.json`.

use crate::error::{Result, StoreError};
use crate::files::{atomic_write, atomic_write_with, encode, write_spaced, Layout, SCHEMA};
use crate::lists::migrate_legacy_urls;
use serde_json::Value;
use sha1::{Digest, Sha1};
use st_core::compat::cut;
use st_core::row::{station_rows, Row};
use st_core::security::{valid_id, MAX_CACHE_BYTES, MAX_CACHE_DISK_BYTES, MAX_CACHE_FILES, MAX_ROWS};
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub const CATEGORIES_KEY: &str = "__categories__";
/// The refusal of a write that started before the cache was cleared; not a failure to report.
pub const CLEARED: &str = "Cache was cleared";

#[derive(Debug, Clone, PartialEq)]
pub enum Payload {
    Rows(Vec<Row>),
    Categories(Vec<String>),
}

struct StationRows<'a>(&'a [Row]);

impl serde::Serialize for StationRows<'_> {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = ser.serialize_seq(Some(self.0.len()))?;
        for row in self.0 {
            seq.serialize_element(&row.to_value())?;
        }
        seq.end()
    }
}

struct CacheDocument<'a, T> {
    cid: &'a str,
    cat: &'a str,
    rows: T,
}

impl<T: serde::Serialize> serde::Serialize for CacheDocument<'_, T> {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = ser.serialize_map(Some(5))?;
        map.serialize_entry("schema", &SCHEMA)?;
        map.serialize_entry("cid", self.cid)?;
        map.serialize_entry("cat", self.cat)?;
        map.serialize_entry("ts", &now())?;
        map.serialize_entry("rows", &self.rows)?;
        map.end()
    }
}

struct LimitedWriter<W> {
    inner: W,
    remaining: u64,
}

impl<W: Write> Write for LimitedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.remaining {
            return Err(io::Error::other("JSON file exceeds the supported cache size limit"));
        }
        let n = self.inner.write(bytes)?;
        self.remaining -= n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[derive(Debug, Clone)]
pub struct DiskCache {
    dir: PathBuf,
    max_bytes: u64,
    max_disk_bytes: u64,
    max_files: usize,
    revision: Arc<Mutex<u64>>,
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// How old a list stamped `ts` is at `now` (both seconds since 1970). A stamp that is not a real clock reading (not a
/// number, before 1970, or more than a day ahead of now, as a clock set back would leave it) is a damaged file: no age,
/// so the list counts as a miss and is fetched again.
fn age_of(ts: f64, now: f64) -> Option<f64> {
    if !ts.is_finite() || ts < 0.0 || ts > now + 86_400.0 {
        return None;
    }
    Some((now - ts).max(0.0))
}

impl DiskCache {
    pub fn new(data_dir: &Path) -> DiskCache {
        DiskCache { dir: data_dir.join("cache"), max_bytes: MAX_CACHE_BYTES, max_disk_bytes: MAX_CACHE_DISK_BYTES, max_files: MAX_CACHE_FILES, revision: Arc::default() }
    }

    /// Test hook: smaller budgets.
    pub fn with_budgets(mut self, files: usize, disk_bytes: u64) -> DiskCache {
        self.max_files = files;
        self.max_disk_bytes = disk_bytes;
        self
    }

    pub fn path(&self, cid: &str, cat: &str) -> Result<PathBuf> {
        use std::fmt::Write as _;
        if !valid_id(cid) {
            return Err(StoreError::msg("Invalid cache identifier"));
        }
        let h = Sha1::digest(cat.as_bytes());
        let mut hex = String::with_capacity(16);
        for b in h.iter().take(8) {
            let _ = write!(hex, "{b:02x}");
        }
        Ok(self.dir.join(format!("{cid}__{hex}.json")))
    }

    fn category_names(items: &[String]) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        items
            .iter()
            .take(MAX_ROWS)
            .filter(|s| !st_core::compat::strip(s).is_empty())
            .map(|s| cut(s, 256))
            .filter(|s| seen.insert(s.clone()))
            .collect()
    }

    pub fn save(&self, cid: &str, cat: &str, payload: &Payload) -> Result<()> {
        self.save_at(cid, cat, payload, self.revision())
    }

    pub fn revision(&self) -> u64 {
        *self.revision.lock().unwrap()
    }

    pub fn save_at(&self, cid: &str, cat: &str, payload: &Payload, revision: u64) -> Result<()> {
        match payload {
            Payload::Rows(r) => self.save_rows_at(cid, cat, r, revision),
            Payload::Categories(c) => self.save_document(cid, cat, Self::category_names(c), revision),
        }
    }

    pub fn save_rows_at(&self, cid: &str, cat: &str, rows: &[Row], revision: u64) -> Result<()> {
        self.save_document(cid, cat, StationRows(rows), revision)
    }

    fn save_document(&self, cid: &str, cat: &str, rows: impl serde::Serialize, revision: u64) -> Result<()> {
        if revision != self.revision() {
            return Ok(());
        }
        let path = self.path(cid, cat)?;
        let document = CacheDocument { cid, cat, rows };
        let mut commit = None;
        atomic_write_with(&path, false, |file| {
            let mut out = LimitedWriter { inner: BufWriter::new(file), remaining: self.max_bytes };
            write_spaced(&mut out, &document).map_err(|e| StoreError::msg(e.to_string()))?;
            Ok(out.flush()?)
        }, &mut || {
            let current = self.revision.lock().unwrap();
            if *current != revision {
                return Err(StoreError::msg(CLEARED));
            }
            if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(StoreError::msg("Refusing to overwrite a symlinked data file"));
            }
            commit = Some(current);
            Ok(())
        })?;
        drop(commit);
        self.trim(Some(&path));
        Ok(())
    }

    /// Every list saved on disk as `(feed id, category)`, read from each file's header without loading its stations (the
    /// categories file of a feed is left out). For "Reload all".
    pub fn entries(&self) -> Vec<(String, String)> {
        self.files(None)
            .into_iter()
            .filter_map(|p| {
                let file = fs::File::open(&p).ok()?;
                read_head(std::io::BufReader::new(file))
            })
            .filter(|(_, cat)| cat != CATEGORIES_KEY)
            .collect()
    }

    /// Cache files this app generated: `<valid id>__<16 lowercase hex>.json`, regular, not symlinks.
    fn files(&self, cid: Option<&str>) -> Vec<PathBuf> {
        let Ok(rd) = fs::read_dir(&self.dir) else { return Vec::new() };
        rd.filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file() && !t.is_symlink()))
            .map(|e| e.path())
            .filter(|p| {
                let Some(stem) = p.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".json")) else { return false };
                let Some((id, digest)) = stem.rsplit_once("__") else { return false };
                valid_id(id)
                    && digest.len() == 16
                    && digest.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    && cid.is_none_or(|c| c == id)
            })
            .collect()
    }

    fn trim(&self, protect: Option<&Path>) {
        let mut sized: Vec<(SystemTime, PathBuf, u64)> = self
            .files(None)
            .into_iter()
            .filter_map(|p| fs::metadata(&p).ok().map(|m| (m.modified().unwrap_or(UNIX_EPOCH), p, m.len())))
            .collect();
        let mut total: u64 = sized.iter().map(|s| s.2).sum();
        let mut count = sized.len();
        sized.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, p, size) in sized {
            if total <= self.max_disk_bytes && count <= self.max_files {
                break;
            }
            if Some(p.as_path()) == protect {
                continue;
            }
            if fs::remove_file(&p).is_ok() {
                total = total.saturating_sub(size);
                count -= 1;
            }
        }
    }

    /// `(payload, age_seconds)`, or `None` for a miss.
    pub fn load(&self, cid: &str, cat: &str) -> Option<(Payload, f64)> {
        let revision = self.revision();
        let path = self.path(cid, cat).ok()?;
        let meta = fs::symlink_metadata(&path).ok()?;
        if meta.file_type().is_symlink() || meta.len() > self.max_bytes {
            return None;
        }
        let bytes = fs::read(&path).ok()?;
        let mut v: Value = serde_json::from_slice(&bytes).ok()?;
        if !v.is_object() {
            return None;
        }
        if let Some(s) = v.get("schema") {
            match s.as_i64() {
                Some(n) if n > SCHEMA => return None,
                Some(n) if n >= 1 => {}
                _ => return None,
            }
        }
        // only an old premium address (prem<n>.<domain>) is ever rewritten
        if st_core::security::contains_prem(&bytes) && migrate_legacy_urls(&mut v, 0) {
            let text = encode(&v, Layout::Spaced);
            let mut commit = None;
            let _ = atomic_write(&path, text.as_bytes(), false, &mut || {
                let current = self.revision.lock().unwrap();
                if *current != revision {
                    return Err(StoreError::msg(CLEARED));
                }
                commit = Some(current);
                Ok(())
            });
        }
        let ts = match v.get("ts") {
            None => 0.0,
            Some(Value::Number(n)) => n.as_f64()?,
            Some(_) => return None,
        };
        let age = age_of(ts, now())?;
        let payload = if cat == CATEGORIES_KEY {
            let names: Vec<String> = match v.get("rows") {
                Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
                _ => Vec::new(),
            };
            let names = Self::category_names(&names);
            if names.is_empty() {
                return None;
            }
            Payload::Categories(names)
        } else {
            Payload::Rows(station_rows(v.get("rows").unwrap_or(&Value::Null), false, None, None, None))
        };
        Some((payload, age))
    }

    pub fn clear_disk(&self) -> usize {
        let mut revision = self.revision.lock().unwrap();
        *revision += 1;
        self.files(None).into_iter().filter(|p| fs::remove_file(p).is_ok()).count()
    }

    pub fn delete(&self, cid: &str, cat: &str) {
        if let Ok(p) = self.path(cid, cat) {
            let _ = fs::remove_file(p);
        }
    }

    pub fn clear_channel(&self, cid: &str) -> usize {
        self.files(Some(cid)).into_iter().filter(|p| fs::remove_file(p).is_ok()).count()
    }
}

/// `(cid, cat)` of a cache file, skipping its stations without building them. Reading stops as soon as both are found:
/// `save` writes them before `rows`, so a list of 100,000 stations is not read through (a file with another order is
/// still read to the end, as before).
fn read_head<R: std::io::Read>(reader: R) -> Option<(String, String)> {
    use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
    struct Head<'a>(&'a mut Option<(String, String)>);
    impl<'de> Visitor<'de> for Head<'_> {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a cache file")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Self::Value, A::Error> {
            let (mut cid, mut cat) = (None, None);
            while let Some(key) = map.next_key::<String>()? {
                match key.as_str() {
                    "cid" => cid = Some(map.next_value::<String>()?),
                    "cat" => cat = Some(map.next_value::<String>()?),
                    _ => {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                if let (Some(a), Some(b)) = (&cid, &cat) {
                    // the parser would go on to the closing brace; an error ends it here, the answer is already kept
                    *self.0 = Some((a.clone(), b.clone()));
                    return Err(serde::de::Error::custom("head read"));
                }
            }
            Err(serde::de::Error::custom("not a cache file"))
        }
    }
    let mut found = None;
    let _ = serde_json::Deserializer::from_reader(reader).deserialize_map(Head(&mut found));
    found
}

#[cfg(test)]
include!("cache.tests.rs");
