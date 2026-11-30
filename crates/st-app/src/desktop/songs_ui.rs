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

mod lines;
mod render;
mod text;
use lines::*;
pub(crate) use text::*;

const ROW_H: f32 = 30.0;
const HEADER_H: f32 = 30.0;
const TIME_W: f32 = 96.0;
const SOURCE_W: f32 = 118.0;
/// A page of rows for Page Up / Page Down.
const PAGE: isize = 12;
/// Debounce filter input changes once history exceeds this size so typing stays responsive on large histories.
const FILTER_DEBOUNCE_THRESHOLD: usize = 500;
const FILTER_DEBOUNCE_MS: u64 = 140;

// ---------------------------------------------------------------- the view

pub struct SongHistoryView {
    root: Entity<RootView>,
    /// The history as it was last read from the controller: the controller's own list, shared, oldest first. The
    /// lines list it newest first, and an entry line holds the entry's index in this list.
    entries: Arc<Songs>,
    rev: u64,
    filter: Entity<InputState>,
    filter_rev: u64,
    _filter_task: Option<Task<()>>,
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
        cx.subscribe(&filter, |this, input, ev: &InputEvent, cx| match ev {
            InputEvent::Change => {
                let text = input.read(cx).value().to_string();
                if this.entries.len() <= FILTER_DEBOUNCE_THRESHOLD || text.is_empty() {
                    this.filter_by(&text, cx);
                } else {
                    this.schedule_filter(cx);
                }
            }
            InputEvent::PressEnter { .. } => {
                let text = input.read(cx).value().to_string();
                this.filter_by(&text, cx);
            }
            _ => {}
        })
        .detach();
        // the main view redraws when a song is announced; the list follows when the history has changed
        cx.observe(&root, |this, _root, cx| this.follow_history(None, cx)).detach();
        let entry_text = entries.iter().map(|e| EntryText::from(e.as_ref())).collect();
        let mut v = SongHistoryView { root, entries, rev, filter, filter_rev: 0, _filter_task: None, words: Vec::new(), lines: Vec::new(), visible: Vec::new(), entry_text, picks: Picks::default(), scroll: UniformListScrollHandle::new(), focus: cx.focus_handle(), confirm_clear: false, confirm_seq: 0, menu_row: None };
        v.rebuild_keeping(Kept::default(), cx);
        v
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    fn focus_filter(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.update(cx, |i, cx| i.focus(window, cx));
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
        sync_entry_text(&self.entries, &mut self.entry_text, &entries);
        self.entries = entries;
        self.rev = rev;
        self.rebuild_keeping(kept, cx);
    }

    fn schedule_filter(&mut self, cx: &mut Context<Self>) {
        self.filter_rev += 1;
        let rev = self.filter_rev;
        self._filter_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(FILTER_DEBOUNCE_MS)).await;
            let _ = this.update(cx, |this, cx| {
                if this.filter_rev == rev {
                    let text = this.filter.read(cx).value().to_string();
                    this.filter_by(&text, cx);
                }
            });
        }));
    }

    /// The box holds `text`: the list follows it.
    fn filter_by(&mut self, text: &str, cx: &mut Context<Self>) {
        self.filter_rev += 1;
        let words = filter_words(text);
        if words == self.words {
            return;
        }
        self.words = words;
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
        self.menu_row = None;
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
                let path = csv_export_path(path);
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
            "f" if ctrl => self.focus_filter(window, cx),
            _ => {
                if !(ctrl || m.alt) {
                    if let Some(c) = ev.keystroke.key_char.as_deref().filter(|c| c.chars().count() == 1 && !c.chars().any(char::is_control)) {
                        let c = c.to_string();
                        self.type_into_filter(&c, window, cx);
                        cx.stop_propagation();
                    }
                }
                return;
            }
        }
        cx.stop_propagation();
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
