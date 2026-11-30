//! The record of songs heard: each entry keeps when it was heard, the song as the station announced it, the station and
//! the feed it came from, and what is needed to play that station again. It is saved in the data folder
//! (`song_history.json`, beside the settings, so it travels with a portable app) and survives a restart. The newest
//! entry comes first in the file and nothing is dropped: the list is kept until the user clears it. In memory the list
//! is held oldest first (a new song is a push at the end) behind an `Arc` that the save job and the history window share.
//! A history written by the original app (`{"version":1,"entries":[…]}`) is converted when it is first loaded.

use serde_json::{json, Value};
use st_core::row::station_row;
use st_store::files::atomic_write_with;
use st_store::StoreError;
use std::borrow::Borrow;
use std::collections::{HashMap, HashSet};
use std::io::{BufReader, BufWriter, ErrorKind, Write};
use std::ops::Index;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use crate::pool::Pool;

pub const FILE: &str = "song_history.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SongEntry {
    /// The song as announced, usually `Artist - Title`.
    pub song: String,
    /// The station's name.
    pub station: String,
    /// The feed's name, as its source titles it.
    pub source: String,
    /// The feed's id and the station's stored address and list format: enough to play it again.
    pub cid: String,
    pub url: String,
    pub listformat: String,
    /// When it was heard: seconds since 1970 (UTC).
    pub at: i64,
}

impl SongEntry {
    /// `(artist, title)`: split at the first ` - `, en dash or em dash. A song without one has no artist.
    pub fn artist_title(&self) -> (&str, &str) {
        let best = [" - ", " \u{2013} ", " \u{2014} "]
            .into_iter()
            .filter_map(|sep| self.song.find(sep).map(|i| (i, sep.len())))
            .min_by_key(|&(i, _)| i);
        match best {
            Some((i, len)) => (self.song[..i].trim(), self.song[i + len..].trim()),
            None => ("", self.song.trim()),
        }
    }
}

/// The list as stored, oldest first. Each entry is shared, so copying the list never copies an entry's text.
pub type Songs = Vec<Arc<SongEntry>>;

/// The history in memory: oldest first, so a new song is a push at the end, and behind an `Arc`, so the save job and the
/// history window share the list instead of copying it. A change copies the list (its pointers, not the entries) only
/// while one of them still holds the previous version. Everything the app reads counts from the newest entry, the way the
/// file and the window list them: `iter`, `first` and indexing. `snapshot` is the list as stored, oldest first.
#[derive(Debug, Clone, Default)]
pub struct SongHistory(Arc<Songs>);

impl SongHistory {
    /// From a list that is already oldest first (what `load` returns).
    pub fn from_oldest_first(list: Vec<SongEntry>) -> SongHistory {
        SongHistory(Arc::new(list.into_iter().map(Arc::new).collect()))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The newest entry.
    pub fn first(&self) -> Option<&SongEntry> {
        self.0.last().map(Arc::as_ref)
    }

    /// Newest first.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &SongEntry> + ExactSizeIterator {
        self.0.iter().rev().map(Arc::as_ref)
    }

    /// The list as stored (oldest first), shared, not copied.
    pub fn snapshot(&self) -> Arc<Songs> {
        self.0.clone()
    }

    /// A new newest entry.
    pub fn push(&mut self, entry: SongEntry) {
        Arc::make_mut(&mut self.0).push(Arc::new(entry));
    }

    /// Forget the newest entry with this time, song and station; false when there is none.
    pub fn remove(&mut self, at: i64, song: &str, station: &str) -> bool {
        let Some(i) = self.0.iter().rposition(|e| e.at == at && e.song == song && e.station == station) else { return false };
        Arc::make_mut(&mut self.0).remove(i);
        true
    }

    /// Forget one entry for each `(time, song, station)` given, the newest that reads so, in one pass; how many went.
    pub fn remove_all(&mut self, keys: &[(i64, String, String)]) -> usize {
        let mut wanted: HashMap<(i64, &str, &str), usize> = HashMap::new();
        for (at, song, station) in keys {
            *wanted.entry((*at, song.as_str(), station.as_str())).or_default() += 1;
        }
        let mut gone = HashSet::new();
        for (i, e) in self.0.iter().enumerate().rev() {
            if let Some(left) = wanted.get_mut(&(e.at, e.song.as_str(), e.station.as_str())).filter(|left| **left > 0) {
                *left -= 1;
                gone.insert(i);
            }
        }
        if !gone.is_empty() {
            let mut i = 0;
            Arc::make_mut(&mut self.0).retain(|_| {
                i += 1;
                !gone.contains(&(i - 1))
            });
        }
        gone.len()
    }

    /// Forget everything. The old list is let go, not copied first.
    pub fn clear(&mut self) {
        self.0 = Arc::default();
    }
}

/// Indexing counts from the newest entry: `history[0]` is the newest.
impl Index<usize> for SongHistory {
    type Output = SongEntry;
    fn index(&self, i: usize) -> &SongEntry {
        &self.0[self.0.len().checked_sub(i + 1).expect("song history index out of range")]
    }
}

/// Collects a list that is newest first.
impl FromIterator<SongEntry> for SongHistory {
    fn from_iter<I: IntoIterator<Item = SongEntry>>(newest_first: I) -> SongHistory {
        let mut list: Vec<SongEntry> = newest_first.into_iter().collect();
        list.reverse();
        SongHistory::from_oldest_first(list)
    }
}

/// Seconds since 1970 now.
pub fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn text(o: &serde_json::Map<String, Value>, k: &str) -> String {
    o.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// What a load found.
#[derive(Debug, Default)]
pub struct Loaded {
    /// The saved history, oldest first.
    pub entries: Vec<SongEntry>,
    /// What the user has to be told about the file.
    pub note: Option<String>,
    /// The file is there but could not be opened or read: nothing may be saved over it, and the load is worth another try.
    pub unread: bool,
}

/// Move a history file that cannot be read as a list to `song_history.json.bad-<n>` (the first number not taken), so the
/// damaged bytes are kept and no later save or earlier set-aside file is overwritten. The name is claimed first with an
/// empty file, which the move then replaces.
fn set_aside(root: &Path) -> std::io::Result<String> {
    let from = root.join(FILE);
    for n in 1..=u32::MAX {
        let name = format!("{FILE}.bad-{n}");
        let to = root.join(&name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&to) {
            Ok(claim) => {
                drop(claim);
                return std::fs::rename(&from, &to).map(|()| name).inspect_err(|_| {
                    let _ = std::fs::remove_file(&to);
                });
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no free name for the damaged song history"))
}

/// The data folders whose damaged history file could not be moved aside yet: nothing is saved there until it is.
fn stuck() -> &'static Mutex<HashSet<PathBuf>> {
    static STUCK: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    STUCK.get_or_init(Default::default)
}

/// Set a damaged file aside and say where it went.
fn keep_aside(root: &Path) -> Loaded {
    let note = match set_aside(root) {
        Ok(name) => format!("The song history file is damaged. It was kept as {name} in the data folder and a new history was started."),
        Err(e) => {
            stuck().lock().unwrap_or_else(|e| e.into_inner()).insert(root.to_path_buf());
            format!("{FILE} is damaged and could not be moved aside ({e}); it is not saved over.")
        }
    };
    Loaded { note: Some(note), ..Loaded::default() }
}

/// The data folders whose history file could not be opened or read: nothing is saved there until a load reads it.
fn unread() -> &'static Mutex<HashSet<PathBuf>> {
    static UNREAD: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    UNREAD.get_or_init(Default::default)
}

fn cannot_read(root: &Path, why: &dyn std::fmt::Display) -> Loaded {
    unread().lock().unwrap_or_else(|e| e.into_inner()).insert(root.to_path_buf());
    let note = format!("{FILE} could not be read ({why}). It was left as it is; songs heard now are saved once it can be read.");
    Loaded { entries: Vec::new(), note: Some(note), unread: true }
}

/// The songs of sessions that ended while the history could not be read are in `song_history.json.unsaved-<n>`.
const UNSAVED: &str = ".unsaved-";

/// Those files, oldest session first.
fn unsaved_files(root: &Path) -> Vec<(u32, PathBuf)> {
    let prefix = format!("{FILE}{UNSAVED}");
    let mut found: Vec<(u32, PathBuf)> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|e| Some((e.file_name().to_str()?.strip_prefix(&prefix)?.parse().ok()?, e.path())))
        .collect();
    found.sort();
    found
}

/// Keep the songs heard while the saved history could not be read in a file of their own, for the next load that
/// succeeds (history saves always). `replace`: the history was cleared meanwhile, so what was kept before goes too.
/// `entries` is oldest first.
pub fn keep_unsaved(root: &Path, entries: &[Arc<SongEntry>], replace: bool) -> std::io::Result<()> {
    if replace {
        for (_, path) in unsaved_files(root) {
            std::fs::remove_file(path)?;
        }
    }
    if entries.is_empty() {
        return Ok(());
    }
    let first = unsaved_files(root).last().map_or(1, |(n, _)| n.saturating_add(1));
    for n in first..=u32::MAX {
        let to = root.join(format!("{FILE}{UNSAVED}{n}"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&to) {
            Ok(claim) => {
                drop(claim);
                return write_list(&to, entries).inspect_err(|_| {
                    let _ = std::fs::remove_file(&to);
                });
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no free name for the unsaved songs"))
}

/// Put the songs kept aside into a history that was read, and let their files go once the history file holds them.
fn take_unsaved(root: &Path, mut found: Loaded) -> Loaded {
    let mut seen: HashSet<(i64, String, String)> = found.entries.iter().map(|e| (e.at, e.song.clone(), e.station.clone())).collect();
    let (mut taken, mut added) = (Vec::new(), 0);
    for (_, path) in unsaved_files(root) {
        let Ok(file) = std::fs::File::open(&path) else { continue };
        use serde::Deserializer as _;
        let Ok(kept) = serde_json::Deserializer::from_reader(BufReader::new(file)).deserialize_any(HistoryVisitor) else { continue };
        for e in kept.entries {
            if seen.insert((e.at, e.song.clone(), e.station.clone())) {
                found.entries.push(e);
                added += 1;
            }
        }
        taken.push(path);
    }
    if taken.is_empty() {
        return found;
    }
    found.entries.sort_by_key(|e| e.at);
    let blocked = stuck().lock().unwrap_or_else(|e| e.into_inner()).contains(root);
    if !blocked && write_list(&root.join(FILE), &found.entries).is_ok() {
        for path in taken {
            let _ = std::fs::remove_file(path);
        }
    }
    if added > 0 {
        let said = format!("{added} songs heard while the song history could not be read were added to it.");
        found.note = Some(found.note.map_or_else(|| said.clone(), |n| format!("{n} {said}")));
    }
    found
}

/// The saved history, oldest first (the file lists the newest first). A missing file gives an empty list. A file whose
/// contents are not a list is damaged: it is moved aside (see `set_aside`) and the history starts empty, so the next
/// save can never replace it. A file that cannot be opened or read may well be good: it stays where it is and nothing is
/// saved over it. An entry that cannot be read inside a good list is skipped. Songs kept aside by `keep_unsaved` join a
/// history that was read.
pub fn load(root: &Path) -> Loaded {
    let found = load_file(root);
    if found.unread { found } else { take_unsaved(root, found) }
}

fn load_file(root: &Path) -> Loaded {
    written().lock().unwrap_or_else(|e| e.into_inner()).remove(root);
    stuck().lock().unwrap_or_else(|e| e.into_inner()).remove(root);
    unread().lock().unwrap_or_else(|e| e.into_inner()).remove(root);
    let path = root.join(FILE);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => return cannot_read(root, &"song_history.json is a symlink"),
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Loaded::default(),
        Err(e) => return cannot_read(root, &e),
    }
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Loaded::default(),
        Err(e) => return cannot_read(root, &e),
    };
    let mut deserializer = serde_json::Deserializer::from_reader(BufReader::new(file));
    use serde::Deserializer as _;
    match deserializer.deserialize_any(HistoryVisitor).and_then(|found| deserializer.end().map(|()| found)) {
        Ok(Found { entries, original: false }) => Loaded { entries, ..Loaded::default() },
        Ok(Found { entries, original: true }) => {
            drop(deserializer);
            convert(root, entries)
        }
        Err(e) => {
            drop(deserializer);
            if e.is_io() { cannot_read(root, &e) } else { keep_aside(root) }
        }
    }
}

/// Keep the original app's file under another name, byte for byte, then write its songs in this program's format. When
/// either step fails the file stays as it was and counts as not read.
fn convert(root: &Path, entries: Vec<SongEntry>) -> Loaded {
    let target = root.join(FILE);
    let kept = keep_copy(root).and_then(|name| {
        write_list(&target, &entries).inspect_err(|_| {
            let _ = std::fs::remove_file(root.join(&name));
        })?;
        Ok(name)
    });
    match kept {
        Ok(name) => {
            let note = format!("The song history of the original app was brought over ({} songs); its file was kept as {name} in the data folder.", entries.len());
            Loaded { entries, note: Some(note), unread: false }
        }
        Err(e) => cannot_read(root, &e),
    }
}

/// Copy the history file to `song_history.json.original-<n>` (the first number not taken) and say which.
fn keep_copy(root: &Path) -> std::io::Result<String> {
    let mut from = std::fs::File::open(root.join(FILE))?;
    for n in 1..=u32::MAX {
        let name = format!("{FILE}.original-{n}");
        let to = root.join(&name);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.open(&to) {
            Ok(mut copy) => {
                return std::io::copy(&mut from, &mut copy).and_then(|_| copy.sync_all()).map(|()| name).inspect_err(|_| {
                    let _ = std::fs::remove_file(&to);
                });
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no free name for the original song history"))
}

/// One entry of the original app's file: `t` (seconds), `song`, `station`, `service` and what plays the station again
/// in `row`. None for one the original would not have shown either.
fn original_entry(value: &Value) -> Option<SongEntry> {
    let o = value.as_object()?;
    let plain = |k: &str| text(o, k).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(300).collect::<String>();
    let song = plain("song");
    let at = o.get("t").and_then(Value::as_f64).filter(|t| *t > 0.0 && *t < 4e9)?;
    if song.is_empty() {
        return None;
    }
    let station = plain("station");
    let row = o.get("row").and_then(|r| {
        let title = r.get("title").and_then(Value::as_str).filter(|t| !t.is_empty()).unwrap_or(&station);
        station_row(&json!({ "title": title, "url": r.get("url"), "_source": r.get("_source") }), false, None)
    });
    let (url, cid) = row.map(|r| (r.url, r.source.unwrap_or_default())).unwrap_or_default();
    Some(SongEntry { song, station, source: plain("service"), cid, url, listformat: String::new(), at: at as i64 })
}

/// The entries of a history file and whose format it was in.
struct Found {
    /// Oldest first.
    entries: Vec<SongEntry>,
    original: bool,
}

/// Zero-copy borrowing serializer for one entry in `song_history.json`.
struct WireSong<'a>(&'a SongEntry);

impl serde::Serialize for WireSong<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut s = serializer.serialize_struct("WireSong", 7)?;
        s.serialize_field("song", &self.0.song)?;
        s.serialize_field("station", &self.0.station)?;
        s.serialize_field("source", &self.0.source)?;
        s.serialize_field("cid", &self.0.cid)?;
        s.serialize_field("url", &self.0.url)?;
        s.serialize_field("lf", &self.0.listformat)?;
        s.serialize_field("at", &self.0.at)?;
        s.end()
    }
}

enum SongField {
    Song,
    Station,
    Source,
    Cid,
    Url,
    Lf,
    At,
    Other,
}

impl<'de> serde::Deserialize<'de> for SongField {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl serde::de::Visitor<'_> for V {
            type Value = SongField;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a song entry field name")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(match v {
                    "song" => SongField::Song,
                    "station" => SongField::Station,
                    "source" => SongField::Source,
                    "cid" => SongField::Cid,
                    "url" => SongField::Url,
                    "lf" => SongField::Lf,
                    "at" => SongField::At,
                    _ => SongField::Other,
                })
            }
        }
        deserializer.deserialize_str(V)
    }
}

/// Deserialize any valid JSON value, keeping only strings and discarding any other type.
struct OptString(Option<String>);

impl<'de> serde::Deserialize<'de> for OptString {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = OptString;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(OptString(Some(v.to_string())))
            }
            fn visit_string<E: serde::de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(OptString(Some(v)))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(OptString(None))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(OptString(None))
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(OptString(None))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(OptString(None))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(OptString(None))
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(OptString(None))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(OptString(None))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?.is_some() {}
                Ok(OptString(None))
            }
        }
        deserializer.deserialize_any(V)
    }
}

/// Deserialize any valid JSON value, keeping only integers that fit in `i64`.
struct OptI64(Option<i64>);

impl<'de> serde::Deserialize<'de> for OptI64 {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = OptI64;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
                Ok(OptI64(Some(v)))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
                Ok(OptI64(i64::try_from(v).ok()))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(OptI64(None))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(OptI64(None))
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(OptI64(None))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(OptI64(None))
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(OptI64(None))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(OptI64(None))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?.is_some() {}
                Ok(OptI64(None))
            }
        }
        deserializer.deserialize_any(V)
    }
}

/// One element of a `song_history.json` array: valid objects with a non-empty `song` become `Some`, while non-objects
/// and entries with a missing or empty `song` are silently skipped without building intermediate DOM maps.
struct MaybeSongEntry(Option<SongEntry>);

impl<'de> serde::Deserialize<'de> for MaybeSongEntry {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = MaybeSongEntry;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a song history element")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let (mut song, mut station, mut source, mut cid, mut url, mut listformat, mut at) =
                    (String::new(), String::new(), String::new(), String::new(), String::new(), String::new(), 0i64);
                while let Some(key) = map.next_key::<SongField>()? {
                    match key {
                        SongField::Song => song = map.next_value::<OptString>()?.0.unwrap_or_default(),
                        SongField::Station => station = map.next_value::<OptString>()?.0.unwrap_or_default(),
                        SongField::Source => source = map.next_value::<OptString>()?.0.unwrap_or_default(),
                        SongField::Cid => cid = map.next_value::<OptString>()?.0.unwrap_or_default(),
                        SongField::Url => url = map.next_value::<OptString>()?.0.unwrap_or_default(),
                        SongField::Lf => listformat = map.next_value::<OptString>()?.0.unwrap_or_default(),
                        SongField::At => at = map.next_value::<OptI64>()?.0.unwrap_or(0),
                        SongField::Other => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(MaybeSongEntry((!song.is_empty()).then_some(SongEntry { song, station, source, cid, url, listformat, at })))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(MaybeSongEntry(None))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(MaybeSongEntry(None))
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(MaybeSongEntry(None))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(MaybeSongEntry(None))
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(MaybeSongEntry(None))
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(MaybeSongEntry(None))
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(MaybeSongEntry(None))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(MaybeSongEntry(None))
            }
        }
        deserializer.deserialize_any(V)
    }
}

struct HistoryVisitor;

impl<'de> serde::de::Visitor<'de> for HistoryVisitor {
    type Value = Found;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a song history")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut list = None;
        while let Some(key) = map.next_key::<String>()? {
            if key == "entries" {
                list = Some(map.next_value::<Vec<Value>>()?);
            } else {
                map.next_value::<serde::de::IgnoredAny>()?;
            }
        }
        let Some(list) = list else { return Err(serde::de::Error::custom("not a song history")) };
        let mut entries: Vec<SongEntry> = list.iter().filter_map(original_entry).collect();
        entries.sort_by_key(|e| e.at);
        Ok(Found { entries, original: true })
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut entries = Vec::new();
        while let Some(MaybeSongEntry(entry)) = seq.next_element::<MaybeSongEntry>()? {
            if let Some(entry) = entry {
                entries.push(entry);
            }
        }
        entries.reverse();
        Ok(Found { entries, original: false })
    }
}

/// The newest version written so far for each data folder: a save of an older version (a background job that ran
/// late) never replaces a newer one (the save on quit).
fn written() -> &'static Mutex<HashMap<PathBuf, u64>> {
    static LAST: OnceLock<Mutex<HashMap<PathBuf, u64>>> = OnceLock::new();
    LAST.get_or_init(Default::default)
}

/// Save the history as version `rev` through the store's atomic writer: a uniquely named private file beside the target,
/// flushed to disk, then moved into place, so a crash never leaves half a file and a linked history file is refused.
/// A version already saved, or an older one, is skipped, so quitting does not write the file again.
/// `entries` is oldest first; the file lists the newest first.
pub fn save(root: &Path, entries: &[SongEntry], rev: u64) -> std::io::Result<()> {
    save_list(root, entries, rev)
}

/// `save` for the shared list the history holds.
pub fn save_shared(root: &Path, entries: &[Arc<SongEntry>], rev: u64) -> std::io::Result<()> {
    save_list(root, entries, rev)
}

fn save_list<E: Borrow<SongEntry>>(root: &Path, entries: &[E], rev: u64) -> std::io::Result<()> {
    let mut last = written().lock().unwrap_or_else(|e| e.into_inner());
    if last.get(root).is_some_and(|w| *w >= rev) {
        return Ok(());
    }
    if unread().lock().unwrap_or_else(|e| e.into_inner()).contains(root) {
        return Err(std::io::Error::other("the saved history could not be read yet"));
    }
    // a damaged file that is still in place: try to move it aside again, and never write over it
    if stuck().lock().unwrap_or_else(|e| e.into_inner()).contains(root) {
        match set_aside(root) {
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        stuck().lock().unwrap_or_else(|e| e.into_inner()).remove(root);
    }
    write_list(&root.join(FILE), entries)?;
    last.insert(root.to_path_buf(), rev);
    Ok(())
}

/// Write the list (oldest first) as the file's contents, newest first.
fn write_list<E: Borrow<SongEntry>>(target: &Path, entries: &[E]) -> std::io::Result<()> {
    atomic_write_with(target, true, |file| {
        let mut out = BufWriter::new(file);
        out.write_all(b"[")?;
        for (index, e) in entries.iter().rev().map(Borrow::borrow).enumerate() {
            if index != 0 {
                out.write_all(b",")?;
            }
            serde_json::to_writer(&mut out, &WireSong(e)).map_err(|e| StoreError::msg(e.to_string()))?;
        }
        out.write_all(b"]")?;
        Ok(out.flush()?)
    }, &mut || {
        if std::fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(StoreError::msg("Refusing to overwrite a symlinked data file"));
        }
        Ok(())
    })
    .map_err(|e| std::io::Error::other(e.to_string()))
}

/// Saves the history in the background without ever making the caller wait or write: only the newest version is kept
/// for the worker, so a burst of songs (or a busy queue) costs one write of the latest list, never one per song.
type SongWrite = dyn Fn(&[Arc<SongEntry>], u64) -> std::io::Result<()> + Send + Sync;

#[derive(Default)]
struct SaveState {
    latest: Option<(Arc<Songs>, u64)>,
    queued: bool,
    failed: bool,
    error: Option<String>,
}

pub struct Saver {
    write: Box<SongWrite>,
    state: Mutex<SaveState>,
}

impl Saver {
    pub fn new(root: &Path) -> Arc<Saver> {
        let root = root.to_path_buf();
        Arc::new(Saver { write: Box::new(move |list, rev| save_shared(&root, list, rev)), state: Mutex::default() })
    }

    #[cfg(test)]
    fn with_writer(write: Box<dyn Fn(&[Arc<SongEntry>], u64) + Send + Sync>) -> Arc<Saver> {
        Arc::new(Saver {
            write: Box::new(move |list, rev| {
                write(list, rev);
                Ok(())
            }),
            state: Mutex::default(),
        })
    }

    pub fn submit(self: &Arc<Saver>, pool: &Pool, list: Arc<Songs>, rev: u64) {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.latest = Some((list, rev));
            state.failed = false;
        }
        self.retry(pool);
    }

    pub fn retry_failed(self: &Arc<Saver>, pool: &Pool) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).failed = false;
        self.retry(pool);
    }

    pub fn unsaved(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.queued || state.latest.is_some()
    }

    pub fn take_error(&self) -> Option<String> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).error.take()
    }

    pub fn retry(self: &Arc<Saver>, pool: &Pool) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.latest.is_some() && !state.queued && !state.failed {
            let me = self.clone();
            state.queued = pool.submit(1, move || me.run()).is_ok();
        }
    }

    fn run(&self) {
        loop {
            let (list, rev) = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let Some(next) = state.latest.take() else {
                    state.queued = false;
                    return;
                };
                next
            };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.write)(&list, rev)))
                .unwrap_or_else(|_| Err(std::io::Error::other("song history writer stopped")));
            if let Err(error) = result {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.error = Some(format!("song_history.json save failed: {error}"));
                if state.latest.is_none() {
                    state.latest = Some((list, rev));
                    state.failed = true;
                    state.queued = false;
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
include!("songlog.tests.rs");
