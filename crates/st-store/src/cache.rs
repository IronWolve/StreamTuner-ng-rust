//! The on-disk category cache (plan 6.3): `cache/<cid>__<sha1(cat)[:16]>.json`.

use crate::error::{Result, StoreError};
use crate::files::{atomic_write, encode, Layout, SCHEMA};
use crate::lists::migrate_legacy_urls;
use serde_json::{Map, Value};
use sha1::{Digest, Sha1};
use st_core::compat::cut;
use st_core::row::{station_rows, Row};
use st_core::security::{valid_id, MAX_CACHE_BYTES, MAX_CACHE_DISK_BYTES, MAX_CACHE_FILES, MAX_ROWS};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const CATEGORIES_KEY: &str = "__categories__";

#[derive(Debug, Clone, PartialEq)]
pub enum Payload {
    Rows(Vec<Row>),
    Categories(Vec<String>),
}

#[derive(Debug, Clone)]
pub struct DiskCache {
    dir: PathBuf,
    max_bytes: u64,
    max_disk_bytes: u64,
    max_files: usize,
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
        DiskCache { dir: data_dir.join("cache"), max_bytes: MAX_CACHE_BYTES, max_disk_bytes: MAX_CACHE_DISK_BYTES, max_files: MAX_CACHE_FILES }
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
        let path = self.path(cid, cat)?;
        let rows = match payload {
            Payload::Rows(r) => Value::Array(r.iter().map(Row::to_value).collect()),
            Payload::Categories(c) => Value::Array(Self::category_names(c).into_iter().map(Value::String).collect()),
        };
        let mut m = Map::new();
        m.insert("schema".into(), SCHEMA.into());
        m.insert("cid".into(), cid.into());
        m.insert("cat".into(), cat.into());
        m.insert("ts".into(), serde_json::Number::from_f64(now()).map_or(Value::Null, Value::Number));
        m.insert("rows".into(), rows);
        let text = encode(&Value::Object(m), Layout::Spaced);
        if text.len() as u64 > self.max_bytes {
            return Err(StoreError::msg(format!("JSON file exceeds the supported {}-byte limit", self.max_bytes)));
        }
        atomic_write(&path, text.as_bytes(), false, &mut || {
            if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(StoreError::msg("Refusing to overwrite a symlinked data file"));
            }
            Ok(())
        })?;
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
            let _ = atomic_write(&path, text.as_bytes(), false, &mut || Ok(()));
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
