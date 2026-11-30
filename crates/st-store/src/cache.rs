//! The on-disk category cache (plan 6.3): `cache/<cid>__<sha1(cat)[:16]>.json`.

use crate::error::{Result, StoreError};
use crate::files::{atomic_write, atomic_write_with, encode, write_spaced, Layout, SCHEMA};
use crate::lists::{migrate_legacy_urls, SerializeRows};
use serde::de::{Deserialize, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use sha1::{Digest, Sha1};
use st_core::compat::{cut, int_from_str, strip};
use st_core::row::{clean_extra, station_rows, Row};
use st_core::security::{
    contains_prem, redact_url, tokenized_url, valid_id, valid_url, MAX_CACHE_BYTES, MAX_CACHE_DISK_BYTES,
    MAX_CACHE_FILES, MAX_ROWS,
};
use std::borrow::Cow;
use std::collections::HashSet;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub const CATEGORIES_KEY: &str = "__categories__";
/// The refusal of a write that started before the cache was cleared; not a failure to report.
pub const CLEARED: &str = "Cache was cleared";

#[derive(Debug, Clone, PartialEq)]
pub enum Payload {
    Rows(Vec<Row>),
    Categories(Vec<String>),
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
    revision: Arc<AtomicU64>,
    gate: Arc<RwLock<()>>,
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
        DiskCache {
            dir: data_dir.join("cache"),
            max_bytes: MAX_CACHE_BYTES,
            max_disk_bytes: MAX_CACHE_DISK_BYTES,
            max_files: MAX_CACHE_FILES,
            revision: Arc::new(AtomicU64::new(0)),
            gate: Arc::new(RwLock::new(())),
        }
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
        self.revision.load(Ordering::Acquire)
    }

    pub fn save_at(&self, cid: &str, cat: &str, payload: &Payload, revision: u64) -> Result<()> {
        match payload {
            Payload::Rows(r) => self.save_rows_at(cid, cat, r, revision),
            Payload::Categories(c) => self.save_document(cid, cat, Self::category_names(c), revision),
        }
    }

    pub fn save_rows_at(&self, cid: &str, cat: &str, rows: &[Row], revision: u64) -> Result<()> {
        self.save_document(cid, cat, SerializeRows(rows), revision)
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
            let guard = self.gate.read().unwrap_or_else(|e| e.into_inner());
            if self.revision.load(Ordering::Acquire) != revision {
                return Err(StoreError::msg(CLEARED));
            }
            if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(StoreError::msg("Refusing to overwrite a symlinked data file"));
            }
            commit = Some(guard);
            Ok(())
        })?;
        drop(commit);
        self.trim(Some(&path));
        Ok(())
    }

    /// Every list saved on disk as `(feed id, category)`, read from each file's header without loading its stations (the
    /// categories file of a feed is left out). For "Reload all".
    pub fn entries(&self) -> Vec<(String, String)> {
        self.files()
            .into_iter()
            .filter_map(|p| {
                let file = fs::File::open(&p).ok()?;
                read_head(std::io::BufReader::new(file))
            })
            .filter(|(_, cat)| cat != CATEGORIES_KEY)
            .collect()
    }

    /// Cache files this app generated: `<valid id>__<16 lowercase hex>.json`, regular, not symlinks.
    fn files(&self) -> Vec<PathBuf> {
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
            })
            .collect()
    }

    fn trim(&self, protect: Option<&Path>) {
        let mut sized: Vec<(SystemTime, PathBuf, u64)> = self
            .files()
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
        self.load_with_local(cid, cat, false)
    }

    /// `(payload, age_seconds)`, or `None` for a miss; `local` admits `file://` URLs for local-file providers.
    pub fn load_with_local(&self, cid: &str, cat: &str, local: bool) -> Option<(Payload, f64)> {
        let revision = self.revision();
        let path = self.path(cid, cat).ok()?;
        let meta = fs::symlink_metadata(&path).ok()?;
        if meta.file_type().is_symlink() || meta.len() > self.max_bytes {
            return None;
        }
        let bytes = fs::read(&path).ok()?;
        // Fast streaming path: no `prem` substring means no legacy URL rewrite is possible, so avoid a `Value` DOM.
        if !contains_prem(&bytes) {
            return load_streamed(&bytes, cat == CATEGORIES_KEY, local);
        }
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
        if migrate_legacy_urls(&mut v, 0) {
            let text = encode(&v, Layout::Spaced);
            let mut commit = None;
            let _ = atomic_write(&path, text.as_bytes(), false, &mut || {
                let guard = self.gate.read().unwrap_or_else(|e| e.into_inner());
                if self.revision.load(Ordering::Acquire) != revision {
                    return Err(StoreError::msg(CLEARED));
                }
                commit = Some(guard);
                Ok(())
            });
            drop(commit);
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
            Payload::Rows(station_rows(v.get("rows").unwrap_or(&Value::Null), local, None, None, None))
        };
        Some((payload, age))
    }

    pub fn clear_disk(&self) -> usize {
        let _guard = self.gate.write().unwrap_or_else(|e| e.into_inner());
        self.revision.fetch_add(1, Ordering::AcqRel);
        self.files().into_iter().filter(|p| fs::remove_file(p).is_ok()).count()
    }

}

const I31: i128 = (1 << 31) - 1;

fn drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> std::result::Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

fn drain_map<'de, A: MapAccess<'de>>(mut map: A) -> std::result::Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

struct JsonKey<'de>(Cow<'de, str>);

impl<'de> Deserialize<'de> for JsonKey<'de> {
    fn deserialize<D: Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = JsonKey<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON key")
            }
            fn visit_borrowed_str<E: serde::de::Error>(self, v: &'de str) -> std::result::Result<Self::Value, E> {
                Ok(JsonKey(Cow::Borrowed(v)))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                Ok(JsonKey(Cow::Owned(v.to_owned())))
            }
            fn visit_string<E: serde::de::Error>(self, v: String) -> std::result::Result<Self::Value, E> {
                Ok(JsonKey(Cow::Owned(v)))
            }
        }
        de.deserialize_str(V)
    }
}

struct SchemaVal(bool);

impl<'de> Deserialize<'de> for SchemaVal {
    fn deserialize<D: Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = SchemaVal;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a schema version")
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> { Ok(SchemaVal(false)) }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> std::result::Result<Self::Value, E> { Ok(SchemaVal((1..=SCHEMA).contains(&v))) }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> { Ok(SchemaVal(v >= 1 && v <= SCHEMA as u64)) }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> { Ok(SchemaVal(false)) }
            fn visit_str<E: serde::de::Error>(self, _: &str) -> std::result::Result<Self::Value, E> { Ok(SchemaVal(false)) }
            fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> { Ok(SchemaVal(false)) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> std::result::Result<Self::Value, A::Error> { drain_seq(seq)?; Ok(SchemaVal(false)) }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> std::result::Result<Self::Value, A::Error> { drain_map(map)?; Ok(SchemaVal(false)) }
        }
        de.deserialize_any(V)
    }
}

struct TsVal(Option<f64>);

impl<'de> Deserialize<'de> for TsVal {
    fn deserialize<D: Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = TsVal;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a timestamp")
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> { Ok(TsVal(None)) }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> std::result::Result<Self::Value, E> { Ok(TsVal(Some(v as f64))) }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> { Ok(TsVal(Some(v as f64))) }
            fn visit_f64<E: serde::de::Error>(self, v: f64) -> std::result::Result<Self::Value, E> { Ok(TsVal(Some(v))) }
            fn visit_str<E: serde::de::Error>(self, _: &str) -> std::result::Result<Self::Value, E> { Ok(TsVal(None)) }
            fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> { Ok(TsVal(None)) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> std::result::Result<Self::Value, A::Error> { drain_seq(seq)?; Ok(TsVal(None)) }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> std::result::Result<Self::Value, A::Error> { drain_map(map)?; Ok(TsVal(None)) }
        }
        de.deserialize_any(V)
    }
}

struct CutStr(String);

impl<'de> Deserialize<'de> for CutStr {
    fn deserialize<D: Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = CutStr;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a text field")
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> { Ok(CutStr(String::new())) }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> { Ok(CutStr(String::new())) }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> { Ok(CutStr(String::new())) }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> { Ok(CutStr(String::new())) }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> { Ok(CutStr(cut(v, 4096))) }
            fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> { Ok(CutStr(String::new())) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> std::result::Result<Self::Value, A::Error> { drain_seq(seq)?; Ok(CutStr(String::new())) }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> std::result::Result<Self::Value, A::Error> { drain_map(map)?; Ok(CutStr(String::new())) }
        }
        de.deserialize_any(V)
    }
}

struct WebUrlStr(String);

impl<'de> Deserialize<'de> for WebUrlStr {
    fn deserialize<D: Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WebUrlStr;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a web URL")
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> { Ok(WebUrlStr(String::new())) }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> { Ok(WebUrlStr(String::new())) }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> { Ok(WebUrlStr(String::new())) }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> { Ok(WebUrlStr(String::new())) }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                Ok(WebUrlStr(if valid_url(v, false, true, false) { v.to_owned() } else { String::new() }))
            }
            fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> { Ok(WebUrlStr(String::new())) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> std::result::Result<Self::Value, A::Error> { drain_seq(seq)?; Ok(WebUrlStr(String::new())) }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> std::result::Result<Self::Value, A::Error> { drain_map(map)?; Ok(WebUrlStr(String::new())) }
        }
        de.deserialize_any(V)
    }
}

struct SourceStr(Option<String>);

impl<'de> Deserialize<'de> for SourceStr {
    fn deserialize<D: Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = SourceStr;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a source id")
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> { Ok(SourceStr(None)) }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> { Ok(SourceStr(None)) }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> { Ok(SourceStr(None)) }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> { Ok(SourceStr(None)) }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                Ok(SourceStr(if valid_id(v) { Some(v.to_owned()) } else { None }))
            }
            fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> { Ok(SourceStr(None)) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> std::result::Result<Self::Value, A::Error> { drain_seq(seq)?; Ok(SourceStr(None)) }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> std::result::Result<Self::Value, A::Error> { drain_map(map)?; Ok(SourceStr(None)) }
        }
        de.deserialize_any(V)
    }
}

struct OptStr(Option<String>);

impl<'de> Deserialize<'de> for OptStr {
    fn deserialize<D: Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = OptStr;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an optional string")
            }
            fn visit_bool<E: serde::de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> { Ok(OptStr(None)) }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> { Ok(OptStr(None)) }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> { Ok(OptStr(None)) }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> { Ok(OptStr(None)) }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> { Ok(OptStr(Some(v.to_owned()))) }
            fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> { Ok(OptStr(None)) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> std::result::Result<Self::Value, A::Error> { drain_seq(seq)?; Ok(OptStr(None)) }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> std::result::Result<Self::Value, A::Error> { drain_map(map)?; Ok(OptStr(None)) }
        }
        de.deserialize_any(V)
    }
}

struct LenientCount(u32);

impl<'de> Deserialize<'de> for LenientCount {
    fn deserialize<D: Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = LenientCount;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a count")
            }
            fn visit_bool<E: serde::de::Error>(self, b: bool) -> std::result::Result<Self::Value, E> { Ok(LenientCount(u32::from(b))) }
            fn visit_i64<E: serde::de::Error>(self, i: i64) -> std::result::Result<Self::Value, E> {
                Ok(LenientCount((i as i128).clamp(0, I31) as u32))
            }
            fn visit_u64<E: serde::de::Error>(self, u: u64) -> std::result::Result<Self::Value, E> {
                Ok(LenientCount((u as i128).clamp(0, I31) as u32))
            }
            fn visit_f64<E: serde::de::Error>(self, f: f64) -> std::result::Result<Self::Value, E> {
                Ok(LenientCount(if f.is_finite() { (f.trunc() as i128).clamp(0, I31) as u32 } else { 0 }))
            }
            fn visit_str<E: serde::de::Error>(self, s: &str) -> std::result::Result<Self::Value, E> {
                Ok(LenientCount(int_from_str(s).map_or(0, |i| i.clamp(0, I31) as u32)))
            }
            fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> { Ok(LenientCount(0)) }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> std::result::Result<Self::Value, A::Error> { drain_seq(seq)?; Ok(LenientCount(0)) }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> std::result::Result<Self::Value, A::Error> { drain_map(map)?; Ok(LenientCount(0)) }
        }
        de.deserialize_any(V)
    }
}

struct RowSeed {
    local: bool,
}

impl<'de> DeserializeSeed<'de> for RowSeed {
    type Value = Option<Row>;
    fn deserialize<D: Deserializer<'de>>(self, de: D) -> std::result::Result<Self::Value, D::Error> {
        de.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for RowSeed {
    type Value = Option<Row>;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a station row")
    }
    fn visit_bool<E: serde::de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> { Ok(None) }
    fn visit_i64<E: serde::de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> { Ok(None) }
    fn visit_u64<E: serde::de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> { Ok(None) }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> { Ok(None) }
    fn visit_str<E: serde::de::Error>(self, _: &str) -> std::result::Result<Self::Value, E> { Ok(None) }
    fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> { Ok(None) }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> std::result::Result<Self::Value, A::Error> { drain_seq(seq)?; Ok(None) }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Self::Value, A::Error> {
        let mut raw_url: Option<String> = None;
        let mut title = String::new();
        let mut genre = String::new();
        let mut country = String::new();
        let mut format = String::new();
        let mut description = String::new();
        let mut playing = String::new();
        let mut listformat = String::new();
        let mut homepage = String::new();
        let mut favicon = String::new();
        let mut bitrate = 0u32;
        let mut votes = 0u32;
        let mut listeners = 0u32;
        let mut extra = Vec::new();
        let mut source: Option<String> = None;

        while let Some(JsonKey(key)) = map.next_key::<JsonKey<'de>>()? {
            match key.as_ref() {
                "url" => raw_url = map.next_value::<OptStr>()?.0,
                "title" => title = map.next_value::<CutStr>()?.0,
                "genre" => genre = map.next_value::<CutStr>()?.0,
                "country" => country = map.next_value::<CutStr>()?.0,
                "format" => format = map.next_value::<CutStr>()?.0,
                "description" => description = map.next_value::<CutStr>()?.0,
                "playing" => playing = map.next_value::<CutStr>()?.0,
                "listformat" => listformat = map.next_value::<CutStr>()?.0,
                "homepage" => homepage = map.next_value::<WebUrlStr>()?.0,
                "favicon" => favicon = map.next_value::<WebUrlStr>()?.0,
                "bitrate" => bitrate = map.next_value::<LenientCount>()?.0,
                "votes" => votes = map.next_value::<LenientCount>()?.0,
                "listeners" => listeners = map.next_value::<LenientCount>()?.0,
                "extra" => {
                    let v = map.next_value::<Value>()?;
                    extra = clean_extra(Some(&v), None);
                }
                "_source" => source = map.next_value::<SourceStr>()?.0,
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }

        let Some(raw) = raw_url else { return Ok(None) };
        let url = if strip(&raw).len() == raw.len() && !contains_prem(raw.as_bytes()) {
            raw
        } else {
            tokenized_url(strip(&raw))
        };
        if !valid_url(&url, true, false, self.local) {
            return Ok(None);
        }
        let title = match strip(&title).len() {
            0 => redact_url(&url),
            n if n == title.len() => title,
            _ => strip(&title).to_string(),
        };
        if url.starts_with("audioaddict://") {
            source = Some("audioaddict".into());
        }
        Ok(Some(Row {
            url,
            title,
            genre,
            country,
            format,
            description,
            playing,
            listformat,
            homepage,
            favicon,
            bitrate,
            votes,
            listeners,
            extra,
            source,
        }))
    }
}

enum StreamRows {
    Rows(Vec<Row>),
    Categories(Vec<String>),
}

struct RowsSeed {
    is_categories: bool,
    local: bool,
}

impl RowsSeed {
    fn empty(self) -> StreamRows {
        if self.is_categories { StreamRows::Categories(Vec::new()) } else { StreamRows::Rows(Vec::new()) }
    }
}

impl<'de> DeserializeSeed<'de> for RowsSeed {
    type Value = StreamRows;
    fn deserialize<D: Deserializer<'de>>(self, de: D) -> std::result::Result<Self::Value, D::Error> {
        de.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for RowsSeed {
    type Value = StreamRows;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a rows field")
    }
    fn visit_bool<E: serde::de::Error>(self, _: bool) -> std::result::Result<Self::Value, E> { Ok(self.empty()) }
    fn visit_i64<E: serde::de::Error>(self, _: i64) -> std::result::Result<Self::Value, E> { Ok(self.empty()) }
    fn visit_u64<E: serde::de::Error>(self, _: u64) -> std::result::Result<Self::Value, E> { Ok(self.empty()) }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> std::result::Result<Self::Value, E> { Ok(self.empty()) }
    fn visit_str<E: serde::de::Error>(self, _: &str) -> std::result::Result<Self::Value, E> { Ok(self.empty()) }
    fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> { Ok(self.empty()) }
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> std::result::Result<Self::Value, A::Error> { drain_map(map)?; Ok(self.empty()) }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error> {
        if self.is_categories {
            let mut names = Vec::new();
            while let Some(OptStr(opt)) = seq.next_element::<OptStr>()? {
                if let Some(s) = opt {
                    if names.len() < MAX_ROWS {
                        names.push(s);
                    }
                }
            }
            Ok(StreamRows::Categories(names))
        } else {
            let mut out = Vec::new();
            let mut seen = HashSet::new();
            let mut count = 0usize;
            while count < MAX_ROWS {
                let Some(row) = seq.next_element_seed(RowSeed { local: self.local })? else {
                    return Ok(StreamRows::Rows(out));
                };
                count += 1;
                if let Some(row) = row {
                    if seen.insert(row.url.clone()) {
                        out.push(row);
                    }
                }
            }
            drain_seq(seq)?;
            Ok(StreamRows::Rows(out))
        }
    }
}

struct StreamDoc {
    schema_ok: bool,
    ts: Option<Option<f64>>,
    rows: Option<StreamRows>,
}

struct CacheDocSeed {
    is_categories: bool,
    local: bool,
}

impl<'de> DeserializeSeed<'de> for CacheDocSeed {
    type Value = StreamDoc;
    fn deserialize<D: Deserializer<'de>>(self, de: D) -> std::result::Result<Self::Value, D::Error> {
        de.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for CacheDocSeed {
    type Value = StreamDoc;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a cache document")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<Self::Value, A::Error> {
        let mut schema_ok = true;
        let mut ts = None;
        let mut rows = None;
        while let Some(JsonKey(key)) = map.next_key::<JsonKey<'de>>()? {
            match key.as_ref() {
                "schema" => schema_ok = map.next_value::<SchemaVal>()?.0,
                "ts" => ts = Some(map.next_value::<TsVal>()?.0),
                "rows" => rows = Some(map.next_value_seed(RowsSeed { is_categories: self.is_categories, local: self.local })?),
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(StreamDoc { schema_ok, ts, rows })
    }
}

fn load_streamed(bytes: &[u8], is_categories: bool, local: bool) -> Option<(Payload, f64)> {
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let doc = CacheDocSeed { is_categories, local }.deserialize(&mut de).ok()?;
    de.end().ok()?;
    if !doc.schema_ok {
        return None;
    }
    let ts = match doc.ts {
        None => 0.0,
        Some(Some(t)) => t,
        Some(None) => return None,
    };
    let age = age_of(ts, now())?;
    let payload = if is_categories {
        let names = match doc.rows {
            Some(StreamRows::Categories(v)) => DiskCache::category_names(&v),
            _ => Vec::new(),
        };
        if names.is_empty() {
            return None;
        }
        Payload::Categories(names)
    } else {
        let rows = match doc.rows {
            Some(StreamRows::Rows(r)) => r,
            _ => Vec::new(),
        };
        Payload::Rows(rows)
    };
    Some((payload, age))
}

/// `(cid, cat)` of a cache file, skipping its stations without building them. Reading stops as soon as both are found:
/// `save` writes them before `rows`, so a list of 100,000 stations is not read through (a file with another order is
/// still read to the end, as before).
fn read_head<R: std::io::Read>(reader: R) -> Option<(String, String)> {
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
