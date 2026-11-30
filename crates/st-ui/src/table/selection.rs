//! The selected station and the steps from one row to another.

use super::*;

/// Where a step of `delta` rows lands among `len` visible rows, clamped, never wrapping, and whether that is a different
/// row from `cur`. With nothing current a step forward lands on the first row and a step back on the last. None for an
/// empty list.
pub(super) fn step_index(cur: Option<usize>, len: usize, delta: isize) -> Option<(usize, bool)> {
    if len == 0 {
        return None;
    }
    let next = match cur {
        None => if delta >= 0 { 0 } else { len - 1 },
        Some(i) => (i as isize + delta).clamp(0, len as isize - 1) as usize,
    };
    Some((next, cur != Some(next)))
}

/// The selected station: its address (a row's identity) and, kept beside it, where that row sits in `rows`, so the
/// window can ask for the row on every paint without a search through a list of 100,000. The place is a hint that is
/// checked on every use (the row there must still have the address, else the list is searched), so it can cost time
/// but never gives another row. `rows` changes only through `rows_replaced` and `rows_appended`; a Now Playing patch,
/// a sort and a filter do not move a row inside `rows` (the sort and the filter only change `order`), so the place
/// survives them. No place means the address is not in `rows`.
#[derive(Debug, Default)]
pub(super) struct Selection {
    pub(super) url: Option<String>,
    pub(super) at: Option<usize>,
}

impl Selection {
    pub(super) fn url(&self) -> Option<&str> {
        self.url.as_deref()
    }

    /// The first row with this address.
    pub(super) fn find(rows: &[Row], url: &str) -> Option<usize> {
        rows.iter().position(|r| r.url == url)
    }

    /// Select another address (or none).
    pub(super) fn set(&mut self, url: Option<String>, rows: &[Row]) {
        self.at = url.as_deref().and_then(|u| Self::find(rows, u));
        self.url = url;
    }

    /// Select a row whose index in `rows` is already known (O(1) and disambiguates duplicate addresses).
    pub(super) fn set_at(&mut self, url: String, at: usize) {
        self.url = Some(url);
        self.at = Some(at);
    }

    /// `rows` was replaced by another list: look for the selected address in it.
    pub(super) fn rows_replaced(&mut self, rows: &[Row]) {
        self.at = self.url.as_deref().and_then(|u| Self::find(rows, u));
    }

    /// `rows` grew at its end, from `base` on: a place that was found stays right; an address that was missing may be
    /// among the new rows.
    pub(super) fn rows_appended(&mut self, rows: &[Row], base: usize) {
        if self.at.is_none() {
            self.at = self.url.as_deref().and_then(|u| rows.get(base..).and_then(|tail| Self::find(tail, u))).map(|i| i + base);
        }
    }

    /// Where the selected row is in `rows`: the remembered place if the row there still has the address, otherwise
    /// a search (a place that went stale).
    pub(super) fn index(&self, rows: &[Row]) -> Option<usize> {
        let url = self.url.as_deref()?;
        let at = self.at?;
        if rows.get(at).is_some_and(|r| r.url == url) { Some(at) } else { Self::find(rows, url) }
    }
}

/// The shown place to select after the row at `old` leaves a list that now has `shown` rows.
pub(super) fn place_after_removal(old: usize, shown: usize) -> Option<usize> {
    if shown == 0 { None } else { Some(old.min(shown - 1)) }
}

/// Where the selected row is in `rows`, only while the search and the Fields box show it. A row they hide stays
/// remembered (its highlight comes back with it), but no command may act on a station that is not on screen.
pub(super) fn shown_selection(sel: &Selection, rows: &[Row], haystack: &[String], playing: &PlayingRows, q: &Query) -> Option<usize> {
    let i = sel.index(rows)?;
    let playing_override = playing.titles.get(&i).map(String::as_str);
    row_shown_with(&rows[i], haystack.get(i)?, q, playing_override).then_some(i)
}

impl ListModel {
    /// The selected row a command may act on. While a long list is still being put in order the screen shows the order
    /// from before, so the row must be in that one too: a search that was just widened does not hand a command a
    /// station that is not on screen yet.
    pub(super) fn acting_selection(&self) -> Option<usize> {
        let at = shown_selection(&self.selected, &self.rows, &self.index.haystack, &self.index.playing, &self.narrow.query())?;
        (!self.waiting || self.order.contains(&(at as u32))).then_some(at)
    }

    /// Where the selected row is in the list as shown.
    pub(super) fn selected_place(&self) -> Option<usize> {
        let idx = self.selected.index(&self.rows)?;
        self.order.iter().position(|&i| i == idx as u32)
    }

    pub(super) fn select_row_at(&mut self, row_idx: usize) {
        self.select_after = None;
        if let Some(r) = self.rows.get(row_idx) {
            self.selected.set_at(r.url.clone(), row_idx);
        } else {
            self.selected.set(None, &self.rows);
        }
    }
}

impl StationTable {
    /// `(displayed rows, all rows)`.
    pub fn counts(&self) -> (usize, usize) {
        (self.list.order.len(), self.list.rows.len())
    }

    pub fn displayed(&self) -> usize {
        self.list.order.len()
    }

    pub fn total(&self) -> usize {
        self.list.rows.len()
    }

    /// The selected station, or None when there is none or the list as shown does not hold it.
    pub fn selected_row(&self) -> Option<Row> {
        let list = &self.list;
        let at = list.acting_selection()?;
        Some(list.index.playing.get(&list.rows, at).into_owned())
    }

    /// The acting selected station's URL without cloning the row, or None when no shown row is selected.
    pub fn selected_acting_url(&self) -> Option<&str> {
        let at = self.list.acting_selection()?;
        self.list.rows.get(at).map(|r| r.url.as_str())
    }

    pub fn select_url(&mut self, url: Option<String>, cx: &mut Context<Self>) {
        self.list.select_after = None;
        self.list.selected.set(url, &self.list.rows);
        cx.emit(TableEvent::Selected(self.selected_row()));
        cx.notify();
    }

    pub(super) fn select_row_at(&mut self, row_idx: usize, cx: &mut Context<Self>) {
        self.list.select_row_at(row_idx);
        cx.emit(TableEvent::Selected(self.selected_row()));
        cx.notify();
    }

    /// The selected address, even when that row has just left the list.
    pub fn selected_url(&self) -> Option<&str> {
        self.list.selected.url()
    }

    /// Where this address sits in the list as shown, after the sort and the filter.
    pub fn displayed_index(&self, url: &str) -> Option<usize> {
        self.list.order.iter().position(|&i| self.list.rows.get(i as usize).is_some_and(|r| r.url == url))
    }

    /// Select the station that took the place of a removed row, or the last one when that place is gone.
    pub fn select_displayed_index(&mut self, old_place: usize, cx: &mut Context<Self>) {
        if self.list.waiting {
            self.list.select_after = Some(old_place);
            return;
        }
        let Some(i) = place_after_removal(old_place, self.list.order.len()) else {
            self.select_url(None, cx);
            return;
        };
        let row_idx = self.list.order[i] as usize;
        self.select_row_at(row_idx, cx);
    }

    /// Next or previous row of the visible, sorted and filtered list; clamped, no wrap. Returns the row now selected, or
    /// None when the selection did not move (an end of the list, or no rows), so a caller that plays it does not restart it.
    pub fn select_relative(&mut self, delta: isize, cx: &mut Context<Self>) -> Option<Row> {
        if self.step_selection(delta, cx) { self.selected_row() } else { None }
    }

    /// Where the selected row is in the list as shown.
    pub(super) fn selected_place(&self) -> Option<usize> {
        self.list.selected_place()
    }

    pub(super) fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        self.step_selection(delta, cx);
    }

    /// Moves the selection by `delta` rows; false when it stayed on the row it was on.
    pub(super) fn step_selection(&mut self, delta: isize, cx: &mut Context<Self>) -> bool {
        let Some((next, moved)) = step_index(self.selected_place(), self.list.order.len(), delta) else {
            return false;
        };
        let row_idx = self.list.order[next] as usize;
        self.select_row_at(row_idx, cx);
        self.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
        moved
    }
}
