//! The record of songs heard: each entry keeps when it was heard, the song as the station announced it, the station and
//! the feed it came from, and what is needed to play that station again. It is saved in the data folder
//! (`song_history.json`) so it survives a restart; the newest entry comes first and the list is capped.

use serde_json::{json, Value};
use std::path::Path;

pub const FILE: &str = "song_history.json";
/// The most entries kept.
pub const MAX: usize = 2000;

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

/// The saved history; a missing or damaged file gives an empty one (an entry that cannot be read is skipped).
pub fn load(root: &Path) -> Vec<SongEntry> {
    let Ok(raw) = std::fs::read_to_string(root.join(FILE)) else { return Vec::new() };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&raw) else { return Vec::new() };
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
        .take(MAX)
        .collect()
}

/// Save the history: written beside the file and moved into place, so a crash never leaves half a file.
pub fn save(root: &Path, entries: &[SongEntry]) -> std::io::Result<()> {
    let items: Vec<Value> = entries.iter().take(MAX).map(|e| json!({ "song": e.song, "station": e.station, "source": e.source, "cid": e.cid, "url": e.url, "lf": e.listformat, "at": e.at })).collect();
    let body = serde_json::to_string(&Value::Array(items)).unwrap_or_else(|_| "[]".into());
    let target = root.join(FILE);
    let tmp = root.join(format!("{FILE}.tmp"));
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, &target)
}

#[cfg(test)]
include!("songlog.tests.rs");
