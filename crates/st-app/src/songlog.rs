//! The record of songs heard: each entry keeps when it was heard, the song as the station announced it, the station and
//! the feed it came from, and what is needed to play that station again. It is saved in the data folder
//! (`song_history.json`, beside the settings, so it travels with a portable app) and survives a restart. The newest
//! entry comes first in the file and nothing is dropped: the list is kept until the user clears it. In memory the list
//! is held oldest first (a new song is a push at the end) behind an `Arc` that the save job and the history window share.

use serde_json::{json, Value};
use st_store::files::atomic_write;
use st_store::StoreError;
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::ops::Index;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::pool::Pool;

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
    /// `(artist, title)`: split at the first ` - `, en dash or em dash. A song without one has no artist.
    pub fn artist_title(&self) -> (&str, &str) {
        for sep in [" - ", " \u{2013} ", " \u{2014} "] {
            if let Some((a, t)) = self.song.split_once(sep) {
                return (a.trim(), t.trim());
            }
        }
        ("", self.song.trim())
    }
}

/// The history in memory: oldest first, so a new song is a push at the end, and behind an `Arc`, so the save job and the
/// history window share the list instead of copying it. A change copies the list only while one of them still holds the
/// previous version. Everything the app reads counts from the newest entry, the way the file and the window list them:
/// `iter`, `first` and indexing. `snapshot` is the list as stored, oldest first.
#[derive(Debug, Clone, Default)]
pub struct SongHistory(Arc<Vec<SongEntry>>);

impl SongHistory {
    /// From a list that is already oldest first (what `load` returns).
    pub fn from_oldest_first(list: Vec<SongEntry>) -> SongHistory {
        SongHistory(Arc::new(list))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The newest entry.
    pub fn first(&self) -> Option<&SongEntry> {
        self.0.last()
    }

    /// Newest first.
    pub fn iter(&self) -> std::iter::Rev<std::slice::Iter<'_, SongEntry>> {
        self.0.iter().rev()
    }

    /// The list as stored (oldest first), shared, not copied.
    pub fn snapshot(&self) -> Arc<Vec<SongEntry>> {
        self.0.clone()
    }

    /// A new newest entry.
    pub fn push(&mut self, entry: SongEntry) {
        Arc::make_mut(&mut self.0).push(entry);
    }

    /// Forget the newest entry with this time, song and station; false when there is none.
    pub fn remove(&mut self, at: i64, song: &str, station: &str) -> bool {
        let Some(i) = self.0.iter().rposition(|e| e.at == at && e.song == song && e.station == station) else { return false };
        Arc::make_mut(&mut self.0).remove(i);
        true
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
        SongHistory(Arc::new(list))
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

/// The saved history, oldest first (the file lists the newest first). A missing file gives an empty list. A file that
/// cannot be read as a list is damaged: it is moved aside (see `set_aside`) and the history starts empty, so the next
/// save can never replace it. An entry that cannot be read inside a good list is skipped.
pub fn load(root: &Path) -> Vec<SongEntry> {
    written().lock().unwrap_or_else(|e| e.into_inner()).remove(root);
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
        .rev()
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
/// A version already saved, or an older one, is skipped, so quitting does not write the file again.
/// `entries` is oldest first; the file lists the newest first.
pub fn save(root: &Path, entries: &[SongEntry], rev: u64) -> std::io::Result<()> {
    let mut last = written().lock().unwrap_or_else(|e| e.into_inner());
    if last.get(root).is_some_and(|w| *w >= rev) {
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
    let items: Vec<Value> = entries.iter().rev().map(|e| json!({ "song": e.song, "station": e.station, "source": e.source, "cid": e.cid, "url": e.url, "lf": e.listformat, "at": e.at })).collect();
    let body = serde_json::to_string(&Value::Array(items)).unwrap_or_else(|_| "[]".into());
    let target = root.join(FILE);
    atomic_write(&target, body.as_bytes(), true, &mut || {
        if std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(StoreError::msg("Refusing to overwrite a symlinked data file"));
        }
        Ok(())
    })
    .map_err(|e| std::io::Error::other(e.to_string()))?;
    last.insert(root.to_path_buf(), rev);
    Ok(())
}

/// Saves the history in the background without ever making the caller wait or write: only the newest version is kept
/// for the worker, so a burst of songs (or a busy queue) costs one write of the latest list, never one per song.
pub struct Saver {
    write: Box<dyn Fn(&[SongEntry], u64) + Send + Sync>,
    /// The newest version no job has taken yet: the list as stored (oldest first) and its revision.
    latest: Mutex<Option<(Arc<Vec<SongEntry>>, u64)>>,
    /// A job is queued or running and will look at `latest` once more before it ends.
    queued: AtomicBool,
}

impl Saver {
    /// A saver that writes `song_history.json` in `root` (see `save`).
    pub fn new(root: &Path) -> Arc<Saver> {
        let root = root.to_path_buf();
        Saver::with_writer(Box::new(move |list, rev| {
            let _ = save(&root, list, rev);
        }))
    }

    pub fn with_writer(write: Box<dyn Fn(&[SongEntry], u64) + Send + Sync>) -> Arc<Saver> {
        Arc::new(Saver { write, latest: Mutex::new(None), queued: AtomicBool::new(false) })
    }

    /// Make `list` version `rev` the one to write next, and see that a job on `pool` will write it. Never writes itself:
    /// when the queue is full the version waits, and `retry` queues the job later.
    pub fn submit(self: &Arc<Saver>, pool: &Pool, list: Arc<Vec<SongEntry>>, rev: u64) {
        *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = Some((list, rev));
        self.retry(pool);
    }

    /// Queue the job for a version that is waiting and has none (the queue was full); cheap when there is nothing to do.
    pub fn retry(self: &Arc<Saver>, pool: &Pool) {
        if self.latest.lock().unwrap_or_else(|e| e.into_inner()).is_none() || self.queued.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = self.clone();
        if pool.submit(1, move || me.run()).is_err() {
            self.queued.store(false, Ordering::SeqCst);
        }
    }

    /// The job: write what is newest, again until nothing newer arrived. `queued` is cleared under the same lock that
    /// finds `latest` empty, so a version stored just after is never left without a job.
    fn run(&self) {
        loop {
            let next = {
                let mut latest = self.latest.lock().unwrap_or_else(|e| e.into_inner());
                let next = latest.take();
                if next.is_none() {
                    self.queued.store(false, Ordering::SeqCst);
                }
                next
            };
            let Some((list, rev)) = next else { return };
            // a panic in the writer must not leave `queued` set, or nothing would ever be saved again
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.write)(&list, rev)));
        }
    }
}

#[cfg(test)]
include!("songlog.tests.rs");
