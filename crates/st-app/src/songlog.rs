//! The record of songs heard: each entry keeps when it was heard, the song as the station announced it, the station and
//! the feed it came from, and what is needed to play that station again. It is saved in the data folder
//! (`song_history.json`, beside the settings, so it travels with a portable app) and survives a restart. The newest
//! entry comes first and nothing is dropped: the list is kept until the user clears it.

use serde_json::{json, Value};
use st_store::files::atomic_write;
use st_store::StoreError;
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const FILE: &str = "song_history.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SongEntry {
    /// The song as announced, usually `Artist - Title`.
    pub song: String,
    /// The station's name.
    pub station: String,
    /// The feed's name (TuneIn, SomaFM, ...).
    pub source: String,
    /// The feed's id and the station's stored address and list format: enough to play it again.
    pub cid: String,
    pub url: String,
    pub listformat: String,
    /// When it was heard: seconds since 1970 (UTC).
    pub at: i64,
}

impl SongEntry {
    /// `(artist, title)`: split at the first ` - `; a song without one has no artist.
    pub fn artist_title(&self) -> (&str, &str) {
        match self.song.split_once(" - ") {
            Some((a, t)) => (a.trim(), t.trim()),
            None => ("", self.song.trim()),
        }
    }
}

/// Seconds since 1970 now.
pub fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn text(o: &serde_json::Map<String, Value>, k: &str) -> String {
    o.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// Move a history file that cannot be read as a list to `song_history.json.bad-<n>` (the first number not taken), so the
/// damaged bytes are kept and no later save or earlier set-aside file is overwritten. The name is claimed first with an
/// empty file, which the move then replaces.
fn set_aside(root: &Path) -> std::io::Result<()> {
    let from = root.join(FILE);
    for n in 1..=u32::MAX {
        let to = root.join(format!("{FILE}.bad-{n}"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&to) {
            Ok(claim) => {
                drop(claim);
                return std::fs::rename(&from, &to).inspect_err(|_| {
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

fn keep_aside(root: &Path) {
    if set_aside(root).is_err() {
        stuck().lock().unwrap_or_else(|e| e.into_inner()).insert(root.to_path_buf());
    }
}

/// The saved history. A missing file gives an empty list. A file that cannot be read as a list is damaged: it is moved
/// aside (see `set_aside`) and the history starts empty, so the next save can never replace it. An entry that cannot be
/// read inside a good list is skipped.
pub fn load(root: &Path) -> Vec<SongEntry> {
    let raw = match std::fs::read_to_string(root.join(FILE)) {
        Ok(raw) => raw,
        Err(e) if e.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(_) => {
            keep_aside(root);
            return Vec::new();
        }
    };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&raw) else {
        keep_aside(root);
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|v| {
            let o = v.as_object()?;
            let song = text(o, "song");
            if song.is_empty() {
                return None;
            }
            Some(SongEntry { song, station: text(o, "station"), source: text(o, "source"), cid: text(o, "cid"), url: text(o, "url"), listformat: text(o, "lf"), at: o.get("at").and_then(Value::as_i64).unwrap_or(0) })
        })
        .collect()
}

/// The newest version written so far for each data folder: a save of an older version (a background job that ran
/// late) never replaces a newer one (the save on quit).
fn written() -> &'static Mutex<HashMap<PathBuf, u64>> {
    static LAST: OnceLock<Mutex<HashMap<PathBuf, u64>>> = OnceLock::new();
    LAST.get_or_init(Default::default)
}

/// Save the history as version `rev` through the store's atomic writer: a uniquely named private file beside the target,
/// flushed to disk, then moved into place, so a crash never leaves half a file and a linked history file is refused.
/// A version older than one already saved is skipped.
pub fn save(root: &Path, entries: &[SongEntry], rev: u64) -> std::io::Result<()> {
    let mut last = written().lock().unwrap_or_else(|e| e.into_inner());
    if last.get(root).is_some_and(|w| *w > rev) {
        return Ok(());
    }
    // a damaged file that is still in place: try to move it aside again, and never write over it
    if stuck().lock().unwrap_or_else(|e| e.into_inner()).contains(root) {
        match set_aside(root) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        stuck().lock().unwrap_or_else(|e| e.into_inner()).remove(root);
    }
    let items: Vec<Value> = entries.iter().map(|e| json!({ "song": e.song, "station": e.station, "source": e.source, "cid": e.cid, "url": e.url, "lf": e.listformat, "at": e.at })).collect();
    let body = serde_json::to_string(&Value::Array(items)).unwrap_or_else(|_| "[]".into());
    let target = root.join(FILE);
    atomic_write(&target, body.as_bytes(), &mut || {
        if std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(StoreError::msg("Refusing to overwrite a symlinked data file"));
        }
        Ok(())
    })
    .map_err(|e| std::io::Error::other(e.to_string()))?;
    last.insert(root.to_path_buf(), rev);
    Ok(())
}

#[cfg(test)]
include!("songlog.tests.rs");
