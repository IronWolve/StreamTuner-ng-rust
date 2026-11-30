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
#[cfg(test)]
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
    let wanted: HashSet<(i64, &str, &str)> = kept
        .picked
        .iter()
        .map(|(at, song, station)| (*at, song.as_str(), station.as_str()))
        .collect();
    let lead_ref = kept.lead.as_ref().map(|(at, song, station)| (*at, song.as_str(), station.as_str()));
    let anchor_ref = kept.anchor.as_ref().map(|(at, song, station)| (*at, song.as_str(), station.as_str()));
    let mut picks = Picks::default();
    for (at, line) in lines.iter().enumerate() {
        let Line::Entry(i) = line else { continue };
        let Some(e): Option<&SongEntry> = entries.get(*i).map(Borrow::borrow) else { continue };
        let key = (e.at, e.song.as_str(), e.station.as_str());
        if wanted.contains(&key) {
            picks.lines.insert(at);
        }
        if picks.lead.is_none() && lead_ref == Some(key) {
            picks.lead = Some(at);
        }
        if picks.anchor.is_none() && anchor_ref == Some(key) {
            picks.anchor = Some(at);
        }
    }
    if picks.anchor.is_none() {
        picks.anchor = picks.lead;
    }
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

/// Synchronize `texts` from `old_entries` to `new_entries`, reusing cached `EntryText` for every
/// surviving `Arc<SongEntry>` (matching by pointer identity) so deletions anywhere in the list do
/// not recompute timestamps or search text for surviving entries.
pub(super) fn sync_entry_text(old_entries: &[Arc<SongEntry>], texts: &mut Vec<EntryText>, new_entries: &[Arc<SongEntry>]) {
    sync_entry_text_with(old_entries, texts, new_entries, |e| EntryText::from(e));
}

pub(super) fn sync_entry_text_with<F>(
    old_entries: &[Arc<SongEntry>],
    texts: &mut Vec<EntryText>,
    new_entries: &[Arc<SongEntry>],
    mut make: F,
) where
    F: FnMut(&SongEntry) -> EntryText,
{
    let prefix = old_entries.iter().zip(new_entries.iter()).take_while(|(a, b)| Arc::ptr_eq(a, b)).count();
    if prefix == old_entries.len() {
        texts.extend(new_entries[prefix..].iter().map(|e| make(e.as_ref())));
        return;
    }
    if prefix == new_entries.len() {
        texts.truncate(prefix);
        return;
    }
    let mut tail: Vec<Option<EntryText>> = texts.drain(prefix..).map(Some).collect();
    let old_tail = &old_entries[prefix..];
    let new_tail = &new_entries[prefix..];
    let mut by_ptr: Option<std::collections::HashMap<usize, usize>> = None;
    let mut oi = 0usize;
    for ne in new_tail {
        if let Some(map) = &by_ptr {
            if let Some(&slot) = map.get(&(Arc::as_ptr(ne) as usize)) {
                if let Some(reused) = tail[slot].take() {
                    texts.push(reused);
                    continue;
                }
            }
            texts.push(make(ne.as_ref()));
            continue;
        }
        // Two-pointer scan with bounded lookahead handles single and batch deletions in O(N) with zero extra allocation.
        let mut matched = None;
        let scan_end = old_tail.len().min(oi + 64);
        for k in oi..scan_end {
            if Arc::ptr_eq(&old_tail[k], ne) {
                matched = Some(k);
                break;
            }
        }
        if let Some(k) = matched {
            if let Some(reused) = tail[k].take() {
                texts.push(reused);
                oi = k + 1;
                continue;
            }
        }
        if oi >= old_tail.len() {
            texts.push(make(ne.as_ref()));
            continue;
        }
        // Fall back to a pointer index for large contiguous deletions or prepended disk history.
        let mut map = std::collections::HashMap::with_capacity(old_tail.len() - oi);
        for (k, oe) in old_tail.iter().enumerate().skip(oi) {
            if tail[k].is_some() {
                map.entry(Arc::as_ptr(oe) as usize).or_insert(k);
            }
        }
        let reused = map.get(&(Arc::as_ptr(ne) as usize)).and_then(|&slot| tail[slot].take());
        texts.push(reused.unwrap_or_else(|| make(ne.as_ref())));
        by_ptr = Some(map);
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
