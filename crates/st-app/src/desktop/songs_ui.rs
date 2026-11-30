//! The Song History window (plan 4.13): the songs heard, newest first, in day groups (Today, Yesterday, a date) with
//! the time of each, the artist, the title, the station and the feed it came from. A filter box narrows the list as
//! you type, rows can be picked with the mouse or the keyboard, the right-click menu copies, searches the web,
//! replays the station or forgets the entries, and the footer copies or exports the list. The list follows the player:
//! a song that is announced while the window is open appears at the top.

use super::dialogwin::{self, buttons, Builder, Parts};
use super::songs_select::{part_text, table_text, Part, Picks};
use super::RootView;
use crate::songlog::{now_secs, SongEntry, Songs};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, IconName};
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_core::compat::thousands;
use st_core::security::redact_url;
use st_core::Row;
use st_ui::tokens;
use std::borrow::Borrow;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

const ROW_H: f32 = 30.0;
const HEADER_H: f32 = 30.0;
const TIME_W: f32 = 96.0;
const SOURCE_W: f32 = 118.0;
/// A page of rows for Page Up / Page Down.
const PAGE: isize = 12;

// ---------------------------------------------------------------- time labels

/// Days since 1970 of a civil date (proleptic Gregorian).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil date of a day count since 1970.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Seconds since 1970 as the machine writes a moment: `2026-11-08T23:09:43Z`.
pub(crate) fn utc_text(at: i64) -> String {
    let days = at.div_euclid(86_400);
    let secs = at.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", secs / 3600, (secs % 3600) / 60, secs % 60)
}

/// A moment as the viewer's clock shows it: `(day as YYYY-MM-DD, time as 3:09 PM)`. The time keeps the figure space
/// before a one-digit hour so the minutes of a column line up.
pub(crate) fn split_when(local: &str) -> (String, String) {
    match local.split_once(' ') {
        Some((day, time)) if day.len() == 10 => (day.to_string(), time.to_string()),
        _ => (String::new(), local.to_string()),
    }
}

/// The local day and time of an entry.
fn local_parts(at: i64) -> (String, String) {
    split_when(&st_ui::table::local_seconds(at).unwrap_or_else(|| utc_text(at)))
}

fn ymd(day: &str) -> Option<(i64, u32, u32)> {
    let mut it = day.split('-');
    let y = it.next()?.parse().ok()?;
    let m = it.next()?.parse().ok()?;
    let d = it.next()?.parse().ok()?;
    (it.next().is_none() && (1..=12).contains(&m) && (1..=31).contains(&d)).then_some((y, m, d))
}

const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const WEEKDAYS: [&str; 7] = ["Thursday", "Friday", "Saturday", "Sunday", "Monday", "Tuesday", "Wednesday"];

/// The heading of a day group: `Today`, `Yesterday`, the weekday and date within the last week, the date with the
/// month written out after that, and the year as well once it is another year. Both are local `YYYY-MM-DD` days.
pub(crate) fn day_label(day: &str, today: &str) -> String {
    let (Some((y, m, d)), Some((ty, tm, td))) = (ymd(day), ymd(today)) else { return day.to_string() };
    let days = days_from_civil(y, m, d);
    let ago = days_from_civil(ty, tm, td) - days;
    let month = MONTHS[(m - 1) as usize];
    match ago {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=6 => format!("{}, {month} {d}", WEEKDAYS[days.rem_euclid(7) as usize]),
        _ if y == ty => format!("{month} {d}"),
        _ => format!("{month} {d}, {y}"),
    }
}

/// The full local moment of an entry for the clipboard, tooltips and CSV: `2026-11-08 3:09 PM` (no figure space).
pub(crate) fn full_time(at: i64) -> String {
    st_ui::table::local_seconds(at).unwrap_or_else(|| utc_text(at)).replace('\u{2007}', "")
}

// ---------------------------------------------------------------- filter, text

/// The words typed in the filter box, lower case; an empty list means no filter.
pub(crate) fn filter_words(text: &str) -> Vec<String> {
    text.split_whitespace().map(st_core::compat::case_fold).collect()
}

fn song_search_text(e: &SongEntry) -> String {
    let mut hay = String::with_capacity(e.song.len() + e.station.len() + e.source.len() + 2);
    for (i, part) in [&e.song, &e.station, &e.source].into_iter().enumerate() {
        if i > 0 {
            hay.push(' ');
        }
        st_core::compat::push_case_folded(&mut hay, part);
    }
    hay
}

#[cfg(test)]
pub(crate) fn entry_matches(e: &SongEntry, words: &[String]) -> bool {
    let hay = song_search_text(e);
    words.iter().all(|w| hay.contains(w))
}

/// One CSV cell: the shared helper (the one station exports use) first makes a leading `=`, `+`, `-`, `@`, tab or line
/// break harmless to a spreadsheet, then the text is quoted when it needs it.
fn csv_cell(s: &str) -> String {
    let s = st_core::security::csv_cell(s, &[]);
    if s.contains([',', '"', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s }
}

/// The entries as CSV: a header, then one line each with the local time, artist, title, station, feed and the station's
/// address with any password hidden.
pub(crate) fn csv_text(entries: &[&SongEntry]) -> String {
    let mut s = String::from("Time,Artist,Title,Station,Source,URL\r\n");
    for e in entries {
        let (artist, title) = e.artist_title();
        s.push_str(&format!("{},{},{},{},{},{}\r\n", csv_cell(&full_time(e.at)), csv_cell(artist), csv_cell(title), csv_cell(&e.station), csv_cell(&e.source), csv_cell(&redact_url(&e.url))));
    }
    s
}

/// The "Search the web for this song" menu item: opens the default browser on a search for the song. Used by every
/// menu that has a song to offer (the player bar, a station row, this window's rows).
pub(crate) fn search_item(song: &str) -> PopupMenuItem {
    web_search_item("Search the web for this song", song)
}

/// "Search the web for this station": the same for a station whose song is not known (a saved favorite, for one).
pub(crate) fn station_search_item(title: &str) -> PopupMenuItem {
    web_search_item("Search the web for this station", title)
}

fn web_search_item(label: &'static str, text: &str) -> PopupMenuItem {
    let url = search_url(text);
    PopupMenuItem::new(label).on_click(move |_e, _w, cx| cx.open_url(&url))
}

/// A web search for the song or the station, as an `https` address. Blank text gives an empty address.
/// Runs of space become one space, and the text is cut at 200 characters, before it is encoded.
pub(crate) fn search_url(song: &str) -> String {
    let words: String = song.split_whitespace().collect::<Vec<_>>().join(" ");
    let words: String = words.chars().take(200).collect();
    if words.is_empty() {
        return String::new();
    }
    let q: String = url::form_urlencoded::byte_serialize(words.as_bytes()).collect();
    format!("https://duckduckgo.com/?q={q}")
}

/// What a song's row says in its tooltip.
fn row_tip(e: &SongEntry) -> String {
    format!("{}\n{}  \u{b7}  {}\n{}", e.song, e.station, e.source, full_time(e.at))
}

fn replay_row(e: &SongEntry) -> Row {
    Row { title: e.station.clone(), url: e.url.clone(), listformat: e.listformat.clone(), source: Some(e.cid.clone()), ..Row::default() }
}

// ---------------------------------------------------------------- the view

/// One line of the list: a day heading or an entry (an index into the snapshot).
#[derive(Clone, PartialEq, Eq)]
enum Line {
    Heading { label: String, count: usize },
    Entry(usize),
}

/// What tells one history entry from another: when it was heard, the song and the station.
type EntryKey = (i64, String, String);

fn entry_key(e: &SongEntry) -> EntryKey {
    (e.at, e.song.clone(), e.station.clone())
}

/// The line that shows the entry with this key, if the list shows it. `entries` is the snapshot the lines index into.
fn line_of<E: Borrow<SongEntry>>(lines: &[Line], entries: &[E], key: &EntryKey) -> Option<usize> {
    lines.iter().position(|l| matches!(l, Line::Entry(i) if entries.get(*i).map(Borrow::borrow).is_some_and(|e: &SongEntry| e.at == key.0 && e.song == key.1 && e.station == key.2)))
}

/// The picks named by their entries, so they can be found again in a new list.
#[derive(Default)]
struct Kept {
    picked: HashSet<EntryKey>,
    anchor: Option<EntryKey>,
    lead: Option<EntryKey>,
}

fn kept_of<E: Borrow<SongEntry>>(picks: &Picks, lines: &[Line], entries: &[E]) -> Kept {
    let key = |l: usize| match lines.get(l) {
        Some(Line::Entry(i)) => entries.get(*i).map(|e| entry_key(e.borrow())),
        _ => None,
    };
    Kept { picked: picks.lines.iter().filter_map(|l| key(*l)).collect(), anchor: picks.anchor.and_then(key), lead: picks.lead.and_then(key) }
}

/// The picks in a new list: an entry that is no longer shown is no longer picked.
fn picks_in<E: Borrow<SongEntry>>(kept: &Kept, lines: &[Line], entries: &[E]) -> Picks {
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
struct EntryText {
    day: String,
    time: String,
    searchable: String,
}

impl From<&SongEntry> for EntryText {
    fn from(entry: &SongEntry) -> Self {
        let (day, time) = local_parts(entry.at);
        Self { day, time, searchable: song_search_text(entry) }
    }
}

#[cfg(test)]
fn build_lines(entries: &[SongEntry], words: &[String], today: &str) -> Vec<Line> {
    build_index(&entries.iter().map(EntryText::from).collect::<Vec<_>>(), words, today).0
}

fn build_index(entries: &[EntryText], words: &[String], today: &str) -> (Vec<Line>, Vec<usize>) {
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

pub struct SongHistoryView {
    root: Entity<RootView>,
    /// The history as it was last read from the controller: the controller's own list, shared, oldest first. The
    /// lines list it newest first, and an entry line holds the entry's index in this list.
    entries: Arc<Songs>,
    rev: u64,
    filter: Entity<InputState>,
    words: Vec<String>,
    lines: Vec<Line>,
    visible: Vec<usize>,
    entry_text: Vec<EntryText>,
    /// The lines of the picked entries.
    picks: Picks,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    /// Clear was pressed once; the next press clears.
    confirm_clear: bool,
    confirm_seq: u64,
    /// The line whose right-click menu was opened: its tooltip stays away until the pointer leaves the row, so it
    /// never covers the menu's first items.
    menu_row: Option<usize>,
}

impl SongHistoryView {
    /// Built while the main view is still being updated: the history comes in as an argument, the root is read later.
    pub fn new(root: Entity<RootView>, entries: Arc<Songs>, rev: u64, window: &mut Window, cx: &mut Context<Self>) -> SongHistoryView {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter by artist, title or station"));
        cx.subscribe(&filter, |this, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let text = input.read(cx).value();
                this.filter_by(&text, cx);
            }
        })
        .detach();
        // the main view redraws when a song is announced; the list follows when the history has changed
        cx.observe(&root, |this, _root, cx| this.follow_history(None, cx)).detach();
        let entry_text = entries.iter().map(|e| EntryText::from(e.as_ref())).collect();
        let mut v = SongHistoryView { root, entries, rev, filter, words: Vec::new(), lines: Vec::new(), visible: Vec::new(), entry_text, picks: Picks::default(), scroll: UniformListScrollHandle::new(), focus: cx.focus_handle(), confirm_clear: false, confirm_seq: 0, menu_row: None };
        v.rebuild_keeping(Kept::default(), cx);
        v
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    /// Take the controller's history when it has changed. `keep` is the entry to pick afterwards, else the picked ones
    /// stay picked. Either way they are named before the snapshot is replaced: the lines index into the old snapshot,
    /// and the same index means another entry in the new one.
    fn follow_history(&mut self, keep: Option<EntryKey>, cx: &mut Context<Self>) {
        let rev = self.root.read(cx).app.controller.song_rev;
        if rev == self.rev {
            return;
        }
        let kept = match keep {
            Some(k) => Kept { picked: HashSet::from([k.clone()]), anchor: Some(k.clone()), lead: Some(k) },
            None => kept_of(&self.picks, &self.lines, &self.entries),
        };
        let entries = self.root.read(cx).app.controller.song_history.snapshot();
        let common = self.entries.iter().zip(entries.iter()).take_while(|(a, b)| Arc::ptr_eq(a, b)).count();
        self.entry_text.truncate(common);
        self.entry_text.extend(entries[common..].iter().map(|e| EntryText::from(e.as_ref())));
        self.entries = entries;
        self.rev = rev;
        self.rebuild_keeping(kept, cx);
    }

    /// The box holds `text`: the list follows it.
    fn filter_by(&mut self, text: &str, cx: &mut Context<Self>) {
        self.words = filter_words(text);
        let kept = kept_of(&self.picks, &self.lines, &self.entries);
        self.rebuild_keeping(kept, cx);
    }

    /// Put `text` in the box from the program. The box reports only what is typed into it, so the list is told here.
    fn set_filter(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.update(cx, |i, cx| i.set_value(text.clone(), window, cx));
        self.filter_by(&text, cx);
    }

    /// The lines from the snapshot and the filter: a heading starts each day. `kept` is what to pick, where the list
    /// still shows it.
    fn rebuild_keeping(&mut self, kept: Kept, cx: &mut Context<Self>) {
        let (today, _) = local_parts(now_secs());
        (self.lines, self.visible) = build_index(&self.entry_text, &self.words, &today);
        self.picks = picks_in(&kept, &self.lines, &self.entries);
        cx.notify();
    }

    /// `(entries shown, entries in all)`.
    fn counts(&self) -> (usize, usize) {
        (self.visible.len(), self.entries.len())
    }

    /// The entries shown now, in order.
    fn shown(&self) -> Vec<&SongEntry> {
        self.lines.iter().filter_map(|l| match l { Line::Entry(i) => Some(self.entries[*i].as_ref()), _ => None }).collect()
    }

    fn entry_on(&self, line: usize) -> Option<&SongEntry> {
        match self.lines.get(line) {
            Some(Line::Entry(i)) => self.entries.get(*i).map(Arc::as_ref),
            _ => None,
        }
    }

    /// The picked entries, in the order shown.
    fn picked(&self) -> Vec<&SongEntry> {
        self.picks.lines.iter().filter_map(|l| self.entry_on(*l)).collect()
    }

    /// A left click on a line.
    fn click_line(&mut self, line: usize, ctrl: bool, shift: bool, cx: &mut Context<Self>) {
        self.picks.click(line, ctrl, shift, &self.visible);
        cx.notify();
    }

    /// Move the selection by `delta` entries (headings are skipped); clamped, no wrap. With `extend` the run from the
    /// anchor grows or shrinks to the new line. The row scrolls into view.
    fn move_selection(&mut self, delta: isize, extend: bool, cx: &mut Context<Self>) {
        let entries = &self.visible;
        if entries.is_empty() {
            return;
        }
        let cur = self.picks.lead.and_then(|s| entries.binary_search(&s).ok());
        let last = entries.len() as isize - 1;
        // with nothing selected a move down starts above the first row and a move up below the last, so Down and
        // Page Down land on the first rows, Up on the last, End on the last and Home on the first
        let from = match cur {
            Some(i) => i as isize,
            None if delta >= 0 => -1,
            None => last + 1,
        };
        let next = (from + delta).clamp(0, last) as usize;
        let line = entries[next];
        if extend {
            self.picks.extend(line, false, &self.visible);
        } else {
            self.picks = Picks::one(line);
        }
        // show the heading too when the row is the first of its day
        let target = if next == 0 || line > 0 && matches!(self.lines.get(line - 1), Some(Line::Heading { .. })) && delta < 0 { line.saturating_sub(1) } else { line };
        self.scroll.scroll_to_item(target, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn copy_part(&self, part: Part, cx: &mut App) {
        let text = part_text(&self.picked(), part);
        copy(&self.root, &text, part.name(), cx);
    }

    fn copy_list(&self, cx: &mut App) {
        let shown = self.shown();
        let n = shown.len();
        if n == 0 {
            return;
        }
        let text = table_text(&shown, full_time);
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        status(&self.root, &format!("{} {} copied", thousands(n as u64), songs(n)), cx);
    }

    fn remove_picked(&mut self, cx: &mut Context<Self>) {
        let keys: Vec<EntryKey> = self.picked().into_iter().map(entry_key).collect();
        if keys.is_empty() {
            return;
        }
        // keep the place: the next entry down that stays takes the selection
        let next = self.picks.successor(&self.visible).and_then(|l| self.entry_on(l)).map(entry_key);
        self.root.update(cx, |r, cx| {
            r.app.controller.remove_songs(&keys);
            cx.notify();
        });
        // the observer only runs once this update is over, so take the new history now
        self.follow_history(next, cx);
    }

    fn play_selected(&self, cx: &mut App) {
        if let Some(e) = self.picks.lead.filter(|l| self.picks.contains(*l)).and_then(|l| self.entry_on(l)).or_else(|| self.picked().first().copied()) {
            play(&self.root, &e.clone(), cx);
        }
    }

    /// Export the shown entries as CSV: the platform's save dialog, then the file.
    fn export_csv(&self, cx: &mut App) {
        let indices: Vec<usize> = self.visible.iter().filter_map(|line| match self.lines[*line] {
            Line::Entry(index) => Some(index),
            Line::Heading { .. } => None,
        }).collect();
        if indices.is_empty() {
            return;
        }
        let entries = self.entries.clone();
        let n = indices.len();
        self.root.update(cx, |r, cx| {
            r.pick_save("song-history.csv", cx, move |r, path, cx| {
                let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                r.app.controller.export_generated(path, format!("{} {} saved to {name}", thousands(n as u64), songs(n)), move || {
                    let shown = indices.into_iter().map(|index| entries[index].as_ref()).collect::<Vec<_>>();
                    csv_text(&shown)
                });
                cx.notify();
            });
        });
    }

    /// Clear asks once: the first press arms the button for four seconds, the second press clears the history.
    fn clear_pressed(&mut self, cx: &mut Context<Self>) {
        if self.confirm_clear {
            self.confirm_clear = false;
            self.root.update(cx, |r, cx| {
                r.app.controller.clear_song_history();
                r.app.controller.set_status("Song history cleared", false, Some(3));
                cx.notify();
            });
            self.filter.update(cx, |_, cx| cx.notify());
            cx.notify();
            return;
        }
        self.confirm_clear = true;
        self.confirm_seq += 1;
        let seq = self.confirm_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(4)).await;
            let _ = this.update(cx, |t, cx| {
                if t.confirm_seq == seq && t.confirm_clear {
                    t.confirm_clear = false;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn is_armed(&self) -> bool {
        self.confirm_clear
    }

    /// Typing while the list has the focus goes to the filter box.
    fn type_into_filter(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let mut value = self.filter.read(cx).value().to_string();
        value.push_str(text);
        self.set_filter(value, window, cx);
        self.filter.update(cx, |i, cx| i.focus(window, cx));
    }

    fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_filter(String::new(), window, cx);
        window.focus(&self.focus, cx);
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        let ctrl = m.control || m.platform;
        let shift = m.shift;
        match ev.keystroke.key.as_str() {
            "down" => self.move_selection(1, shift, cx),
            "up" => self.move_selection(-1, shift, cx),
            "pagedown" => self.move_selection(PAGE, shift, cx),
            "pageup" => self.move_selection(-PAGE, shift, cx),
            "home" => self.move_selection(isize::MIN / 2, shift, cx),
            "end" => self.move_selection(isize::MAX / 2, shift, cx),
            "a" if ctrl => {
                self.picks.all(&self.visible);
                cx.notify();
            }
            "enter" => self.play_selected(cx),
            // Delete only: Backspace is for correcting text, and a removal cannot be undone
            "delete" => self.remove_picked(cx),
            "c" if ctrl => self.copy_part(Part::Song, cx),
            "f" if ctrl => self.filter.update(cx, |i, cx| i.focus(window, cx)),
            _ => {
                if !(ctrl || m.alt) {
                    if let Some(c) = ev.keystroke.key_char.as_deref().filter(|c| c.chars().count() == 1 && !c.chars().any(char::is_control)) {
                        let c = c.to_string();
                        self.type_into_filter(&c, window, cx);
                    }
                }
            }
        }
    }

}

fn songs(n: usize) -> &'static str {
    if n == 1 { "song" } else { "songs" }
}

/// A short note in the main window's status line.
fn status(root: &Entity<RootView>, text: &str, cx: &mut App) {
    root.update(cx, |r, cx| {
        r.app.controller.set_status(text, false, Some(3));
        cx.notify();
    });
}

fn copy(root: &Entity<RootView>, text: &str, what: &str, cx: &mut App) {
    if text.trim().is_empty() {
        return;
    }
    cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
    status(root, &format!("{what} copied"), cx);
}

/// Play the station the song was heard on.
fn play(root: &Entity<RootView>, e: &SongEntry, cx: &mut App) {
    let row = replay_row(e);
    root.update(cx, |r, cx| {
        r.app.controller.play(&row);
        cx.notify();
    });
}

/// The right-click menu of a row: play and search act on that row, copy and remove on every picked one.
fn row_menu(menu: PopupMenu, e: &SongEntry, root: &Entity<RootView>, me: &Entity<SongHistoryView>, cx: &App) -> PopupMenu {
    let has_artist = me.read(cx).picked().iter().any(|p| !p.artist_title().0.is_empty());
    let (r1, e1) = (root.clone(), e.clone());
    let mut menu = menu.item(PopupMenuItem::new("Play this station").on_click(move |_ev, _w, cx| play(&r1, &e1, cx))).separator();
    for (label, part) in [("Copy song", Part::Song), ("Copy artist", Part::Artist), ("Copy title", Part::Title), ("Copy station", Part::Station)] {
        if has_artist || !matches!(part, Part::Artist | Part::Title) {
            let me = me.clone();
            menu = menu.item(PopupMenuItem::new(label).on_click(move |_ev, _w, cx| me.update(cx, |v, cx| v.copy_part(part, cx))));
        }
    }
    let me = me.clone();
    menu = menu.separator().item(search_item(&e.song));
    menu.separator().item(PopupMenuItem::new("Remove from history").on_click(move |_ev, _w, cx| me.update(cx, |v, cx| v.remove_picked(cx))))
}

/// A cell of the table: one line, cut with an ellipsis, never wrapped. The text sits in a block of its own inside the
/// centred flex cell, because only a block with a width of its own truncates with the ellipsis.
fn cell(width: Option<f32>, text: impl Into<SharedString>) -> Div {
    let d = div().h_full().flex().items_center().px(px(10.0)).overflow_hidden().child(div().w_full().overflow_hidden().whitespace_nowrap().text_ellipsis().child(text.into()));
    match width {
        Some(w) => d.flex_none().w(px(w)),
        None => d.flex_1().min_w(px(80.0)),
    }
}

impl Render for SongHistoryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx).clone();
        let focused = self.focus.is_focused(window);
        let (shown, total) = self.counts();
        let filtering = !self.words.is_empty();
        let count_text = match (shown, total) {
            (_, 0) => "No songs yet".to_string(),
            (s, n) if filtering => format!("{} of {} {}", thousands(s as u64), thousands(n as u64), if n == 1 { "song" } else { "songs" }),
            (_, n) => format!("{} {}", thousands(n as u64), if n == 1 { "song" } else { "songs" }),
        };
        let me = cx.entity();
        let toolbar = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.0))
            .child(div().flex_1().max_w(px(460.0)).child(Input::new(&self.filter).cleanable(true).prefix(div().pl(px(8.0)).text_color(t.dim).child(Icon::new(IconName::Search).size(px(14.0))))))
            .child(div().flex_1())
            .child(div().flex_none().text_color(t.dim).child(count_text));
        let header_cell = |label: &str, width: Option<f32>, last: bool| cell(width, label.to_string()).font_weight(FontWeight::SEMIBOLD).text_color(t.text).when(!last, |d| d.border_r_1().border_color(t.bg));
        let header = div()
            .flex_none()
            .flex()
            .flex_row()
            .h(px(HEADER_H))
            .w_full()
            .bg(t.panel2)
            .child(header_cell("Time", Some(TIME_W), false))
            .child(header_cell("Artist", None, false))
            .child(header_cell("Title", None, false))
            .child(header_cell("Station", None, false))
            .child(header_cell("Source", Some(SOURCE_W), true))
            .child(div().flex_none().w(Scrollbar::width()).h_full());
        let count = self.lines.len();
        let list = uniform_list(
            "song-rows",
            count,
            cx.processor(move |this, range: Range<usize>, _window, cx| {
                let t = tokens(cx).clone();
                let me = cx.entity();
                range
                    .filter_map(|li| {
                        let line = this.lines.get(li)?.clone();
                        Some(match line {
                            Line::Heading { label, count } => div()
                                .id(("song-day", li))
                                .flex()
                                .flex_row()
                                .items_center()
                                .h(px(ROW_H))
                                .w_full()
                                .px(px(10.0))
                                .bg(t.bg)
                                .border_b_1()
                                .border_color(t.grid)
                                .child(div().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(label))
                                .child(div().flex_1())
                                .child(div().text_color(t.dim).child(format!("{} {}", thousands(count as u64), if count == 1 { "song" } else { "songs" })))
                                .into_any_element(),
                            Line::Entry(i) => {
                                let e = this.entries[i].clone();
                                let selected = this.picks.contains(li);
                                let time = this.entry_text[i].time.clone();
                                let (artist, title) = e.artist_title();
                                let (artist, title) = (artist.to_string(), title.to_string());
                                let dim = if selected { t.on_text } else { t.dim };
                                let tip = row_tip(&e);
                                let (e_click, e_ctx) = (e.clone(), e.clone());
                                let (me_menu, root_menu) = (me.clone(), this.root.clone());
                                div()
                                    .id(("song-row", li))
                                    .flex()
                                    .flex_row()
                                    .h(px(ROW_H))
                                    .w_full()
                                    .border_b_1()
                                    .border_color(t.grid)
                                    .when(selected, |d| d.bg(t.on).text_color(t.on_text))
                                    .when(!selected, |d| d.text_color(t.text).hover(|h| h.bg(t.panel2)))
                                    .child(cell(Some(TIME_W), time).text_color(dim))
                                    .child(cell(None, artist))
                                    .child(cell(None, title))
                                    .child(cell(None, e.station.clone()))
                                    .child(cell(Some(SOURCE_W), e.source.clone()).text_color(dim))
                                    .when(this.menu_row != Some(li), |d| d.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)))
                                    .on_hover(cx.listener(move |this, hovered: &bool, _w, cx| {
                                        if !*hovered && this.menu_row == Some(li) {
                                            this.menu_row = None;
                                            cx.notify();
                                        }
                                    }))
                                    .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                        window.focus(&this.focus, cx);
                                        let m = ev.modifiers();
                                        this.click_line(li, m.control || m.platform, m.shift, cx);
                                        if ev.click_count() >= 2 {
                                            play(&this.root, &e_click, cx);
                                        }
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(move |this, _ev: &MouseDownEvent, window, cx| {
                                            window.focus(&this.focus, cx);
                                            this.menu_row = Some(li);
                                            this.picks.context(li);
                                            cx.notify();
                                        }),
                                    )
                                    .context_menu(move |menu, _window, cx| row_menu(menu, &e_ctx, &root_menu, &me_menu, cx))
                                    .into_any_element()
                            }
                        })
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .w_full()
        .flex_1();
        // nothing to show: a friendly note instead of a bare box
        let empty: Option<AnyElement> = if count == 0 {
            let (head, rest) = if total == 0 {
                ("No songs yet.".to_string(), "Play a station and the songs it announces appear here.".to_string())
            } else {
                (format!("No songs match \u{201c}{}\u{201d}.", self.filter.read(cx).value().trim()), format!("Clear the filter to see all {}.", thousands(total as u64)))
            };
            let clear = (total > 0).then(|| {
                let me = me.clone();
                Button::new("sh-empty-clear").label("Clear filter").on_click(move |_, window, cx| me.update(cx, |v, cx| v.clear_filter(window, cx)))
            });
            Some(div().absolute().top(px(HEADER_H)).bottom_0().left_0().right_0().flex().flex_col().items_center().justify_center().gap(px(6.0)).child(div().font_weight(FontWeight::SEMIBOLD).child(head)).child(div().text_color(t.dim).child(rest)).children(clear.map(|b| div().mt(px(8.0)).child(b))).into_any_element())
        } else {
            None
        };
        let table = div()
            .id("song-table")
            .track_focus(&self.focus)
            .key_context("SongHistory")
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.on_key(ev, window, cx)))
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .flex()
            .flex_col()
            .relative()
            .bg(t.panel)
            .border_1()
            .border_color(if focused { t.focus } else { t.panel2 })
            .child(header)
            .child(div().flex_1().min_h(px(0.0)).w_full().flex().flex_row().child(div().flex_1().min_w(px(0.0)).h_full().flex().flex_col().child(list)).child(div().flex_none().w(Scrollbar::width()).h_full()))
            .child(div().absolute().top(px(HEADER_H)).right_0().bottom_0().w(Scrollbar::width()).child(Scrollbar::vertical(&self.scroll).mode(ScrollbarMode::Always).viewport_from_layout()))
            .children(empty);
        div().size_full().flex().flex_col().gap(px(10.0)).child(toolbar).child(table)
    }
}

impl RootView {
    /// View, Song history...: the window above.
    pub(crate) fn song_history_dialog(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.app.controller.song_history.snapshot();
        let rev = self.app.controller.song_rev;
        let me = cx.entity();
        let mut spec = self.dialog_spec("song-history", "Song History", (860.0, 560.0), (560.0, 320.0));
        spec.scroll = false;
        dialogwin::open(cx, spec, move |window, cx| -> Builder {
            let view = cx.new(|cx| SongHistoryView::new(me, entries, rev, window, cx));
            let focus = view.read(cx).focus_handle().clone();
            window.defer(cx, move |window, cx| window.focus(&focus, cx));
            Box::new(move |_w, cx| {
                let armed = view.read(cx).is_armed();
                let (shown, total) = view.read(cx).counts();
                let (v1, v2, v3) = (view.clone(), view.clone(), view.clone());
                let clear = Button::new("sh-clear").label(if armed { "Click again to clear" } else { "Clear" }).tooltip(if armed { "Forgets every song; click again to confirm" } else { "Forget every song in the history" }).disabled(total == 0).on_click(move |_, _w, cx| v3.update(cx, |v, cx| v.clear_pressed(cx)));
                let clear = if armed { clear.danger() } else { clear };
                Parts {
                    body: view.clone().into_any_element(),
                    footer: Some(buttons(vec![
                        Button::new("sh-copy").label("Copy list").tooltip("Copy the shown songs with their times as text").disabled(shown == 0).on_click(move |_, _w, cx| v1.update(cx, |v, cx| v.copy_list(cx))).into_any_element(),
                        Button::new("sh-export").label("Export CSV\u{2026}").tooltip("Save the shown songs as a CSV file").disabled(shown == 0).on_click(move |_, _w, cx| v2.update(cx, |v, cx| v.export_csv(cx))).into_any_element(),
                        div().w(px(8.0)).into_any_element(),
                        clear.into_any_element(),
                        Button::new("sh-close").label("Close").on_click(|_, window, _| window.remove_window()).into_any_element(),
                    ])),
                }
            })
        });
    }
}

#[cfg(test)]
include!("songs_ui.tests.rs");
