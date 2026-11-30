//! The lines of the list: day headings and entries, and the picks carried from one list to the next.

use super::*;

/// One line of the list: a day heading or an entry (an index into the snapshot).
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Line {
    Heading { label: String, count: usize },
    Entry(usize),
}

/// What tells one history entry from another: when it was heard, the song and the station.
pub(super) type EntryKey = (i64, String, String);

pub(super) fn entry_key(e: &SongEntry) -> EntryKey {
    (e.at, e.song.clone(), e.station.clone())
}

/// The line that shows the entry with this key, if the list shows it. `entries` is the snapshot the lines index into.
pub(super) fn line_of<E: Borrow<SongEntry>>(lines: &[Line], entries: &[E], key: &EntryKey) -> Option<usize> {
    lines.iter().position(|l| matches!(l, Line::Entry(i) if entries.get(*i).map(Borrow::borrow).is_some_and(|e: &SongEntry| e.at == key.0 && e.song == key.1 && e.station == key.2)))
}

/// The picks named by their entries, so they can be found again in a new list.
#[derive(Default)]
pub(super) struct Kept {
    pub(super) picked: HashSet<EntryKey>,
    pub(super) anchor: Option<EntryKey>,
    pub(super) lead: Option<EntryKey>,
}

pub(super) fn kept_of<E: Borrow<SongEntry>>(picks: &Picks, lines: &[Line], entries: &[E]) -> Kept {
    let key = |l: usize| match lines.get(l) {
        Some(Line::Entry(i)) => entries.get(*i).map(|e| entry_key(e.borrow())),
        _ => None,
    };
    Kept { picked: picks.lines.iter().filter_map(|l| key(*l)).collect(), anchor: picks.anchor.and_then(key), lead: picks.lead.and_then(key) }
}

/// The picks in a new list: an entry that is no longer shown is no longer picked.
pub(super) fn picks_in<E: Borrow<SongEntry>>(kept: &Kept, lines: &[Line], entries: &[E]) -> Picks {
    if kept.picked.is_empty() && kept.lead.is_none() {
        return Picks::default();
    }
    let mut picks = Picks::default();
    for (at, line) in lines.iter().enumerate() {
        let Line::Entry(i) = line else { continue };
        let Some(e) = entries.get(*i) else { continue };
        let key = entry_key(e.borrow());
        if kept.picked.contains(&key) {
            picks.lines.insert(at);
        }
    }
    picks.lead = kept.lead.as_ref().and_then(|k| line_of(lines, entries, k));
    picks.anchor = kept.anchor.as_ref().and_then(|k| line_of(lines, entries, k)).or(picks.lead);
    picks
}

/// The lines for a snapshot held oldest first, listed newest first: a heading starts each day, and an entry line holds
/// the entry's index in the snapshot. Only the entries that match the filter words are listed.
pub(super) struct EntryText {
    pub(super) day: String,
    pub(super) time: String,
    pub(super) searchable: String,
}

impl From<&SongEntry> for EntryText {
    fn from(entry: &SongEntry) -> Self {
        let (day, time) = local_parts(entry.at);
        Self { day, time, searchable: song_search_text(entry) }
    }
}

#[cfg(test)]
pub(super) fn build_lines(entries: &[SongEntry], words: &[String], today: &str) -> Vec<Line> {
    build_index(&entries.iter().map(EntryText::from).collect::<Vec<_>>(), words, today).0
}

pub(super) fn build_index(entries: &[EntryText], words: &[String], today: &str) -> (Vec<Line>, Vec<usize>) {
    let mut visible = Vec::new();
    let mut lines: Vec<Line> = Vec::new();
    let mut day_now = String::new();
    let mut heading_at: Option<usize> = None;
    for (i, e) in entries.iter().enumerate().rev() {
        if !words.iter().all(|word| e.searchable.contains(word)) {
            continue;
        }
        if e.day != day_now || heading_at.is_none() {
            day_now.clone_from(&e.day);
            heading_at = Some(lines.len());
            lines.push(Line::Heading { label: day_label(&e.day, today), count: 0 });
        }
        if let Some(Line::Heading { count, .. }) = heading_at.and_then(|h| lines.get_mut(h)) {
            *count += 1;
        }
        visible.push(lines.len());
        lines.push(Line::Entry(i));
    }
    (lines, visible)
}
