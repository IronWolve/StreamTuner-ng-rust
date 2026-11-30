//! Typing on the table to jump to a row, and the other keys.

use super::*;

/// How long after the last character a word is still being spelled.
pub(super) const FIND_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1000);

/// The word being spelled on the table to jump to a row.
#[derive(Debug, Default)]
pub(super) struct Find {
    pub(super) typed: String,
    pub(super) at: Option<std::time::Instant>,
    /// The last look found no row.
    pub(super) missed: bool,
}

impl Find {
    pub(super) fn active(&self, now: std::time::Instant) -> bool {
        !self.typed.is_empty() && self.at.is_some_and(|t| now.saturating_duration_since(t) <= FIND_TIMEOUT)
    }

    /// What to look for, and whether the search starts after the current row: a first letter, and the same letter
    /// again and again, step on to the next entry; a longer word may stay on the current one.
    pub(super) fn target(&self) -> (String, bool) {
        let first = self.typed.chars().next();
        let n = self.typed.chars().count();
        let repeated = n > 1 && self.typed.chars().all(|c| Some(c) == first);
        let prefix = if repeated { first.into_iter().collect() } else { self.typed.clone() };
        (prefix, n == 1 || repeated)
    }

    pub(super) fn push(&mut self, c: &str, now: std::time::Instant) -> (String, bool) {
        if !self.active(now) {
            self.typed.clear();
        }
        self.at = Some(now);
        self.typed.push_str(&st_core::compat::case_fold(c));
        self.target()
    }

    /// Take the last character back; None once nothing is left. The current row stays if it still matches.
    pub(super) fn pop(&mut self, now: std::time::Instant) -> Option<(String, bool)> {
        self.typed.pop();
        self.at = Some(now);
        (!self.typed.is_empty()).then(|| (self.target().0, false))
    }
}

/// The first of `n` shown rows that matches, looking from the current one (or after it) and wrapping.
pub(super) fn find_from(n: usize, cur: Option<usize>, after: bool, matches: impl Fn(usize) -> bool) -> Option<usize> {
    if n == 0 {
        return None;
    }
    let start = match cur {
        None => 0,
        Some(i) if after => i + 1,
        Some(i) => i,
    };
    (0..n).map(|k| (start + k) % n).find(|&i| matches(i))
}

/// The column typing searches: the one last clicked while it is shown, else Station.
pub(super) fn find_column(wanted: &Col, shown: &[ColumnDef]) -> Col {
    if shown.iter().any(|c| c.col == *wanted) { wanted.clone() } else { Col::Title }
}

/// What typing is compared with: the text in the cell, without the favourite star and the thousands commas.
pub(super) fn match_text(cell: &str, col: &Col, numeric: bool) -> String {
    let text = match col {
        Col::Title => cell.strip_prefix("\u{2605} ").unwrap_or(cell).to_string(),
        _ if numeric => cell.replace(',', ""),
        _ => cell.to_string(),
    };
    st_core::compat::case_fold(&text)
}

impl StationTable {
    /// What a row holds in a column, as typing compares it.
    pub(super) fn typed_text(&self, r: &Row, c: &Col) -> String {
        let numeric = self.columns.iter().any(|d| d.col == *c && d.numeric);
        match_text(&self.cell(r, c), c, numeric)
    }

    /// Type-ahead: characters typed within a second pick the first entry of the clicked column that starts with them;
    /// the same letter again steps on to the next entry that starts with it.
    pub(super) fn type_ahead(&mut self, typed: &str, cx: &mut Context<Self>) {
        let (prefix, after) = self.find.push(typed, std::time::Instant::now());
        self.jump(&prefix, after, cx);
    }

    pub(super) fn jump(&mut self, prefix: &str, after: bool, cx: &mut Context<Self>) {
        let col = find_column(&self.find_col, &self.visible());
        let hit = find_from(self.list.order.len(), self.selected_place(), after, |vi| {
            let row = self.list.index.playing.get(&self.list.rows, self.list.order[vi] as usize);
            self.typed_text(&row, &col).starts_with(prefix)
        });
        self.find.missed = hit.is_none();
        if let Some(vi) = hit {
            let url = self.list.rows[self.list.order[vi] as usize].url.clone();
            self.select_url(Some(url), cx);
            // a row already on screen does not move; a long jump lands in the middle
            self.scroll.scroll_to_item(vi, ScrollStrategy::Center);
        }
        // repaint once more when the word has run out, so the note of it goes
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FIND_TIMEOUT + std::time::Duration::from_millis(50)).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        cx.notify();
    }

    /// Forget the word being spelled; true when there was one.
    pub fn end_find(&mut self, cx: &mut Context<Self>) -> bool {
        let was = self.find.active(std::time::Instant::now());
        self.find = Find::default();
        if was {
            cx.notify();
        }
        was
    }

    /// `Find in Genre:  ro` while a word is being spelled.
    pub(super) fn find_note(&self) -> Option<(String, bool)> {
        if !self.find.active(std::time::Instant::now()) {
            return None;
        }
        let col = find_column(&self.find_col, &self.visible());
        let label = self.columns.iter().find(|c| c.col == col).map_or("", |c| c.label.as_str());
        let missed = if self.find.missed { "   \u{b7}   no match" } else { "" };
        Some((format!("Find in {label}:  {}{missed}", self.find.typed), self.find.missed))
    }

    pub(super) fn on_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        let command = m.control || m.alt || m.platform;
        let now = std::time::Instant::now();
        let spelling = self.find.active(now);
        let key = ev.keystroke.key.as_str();
        let page = 15;
        match key {
            // a word being spelled keeps the space; otherwise a plain space is play and stop
            "space" if spelling && !command => self.type_ahead(" ", cx),
            "space" => {
                if !(command || m.shift) {
                    cx.emit(TableEvent::Space);
                }
            }
            "backspace" if spelling && !command => match self.find.pop(now) {
                Some((prefix, after)) => self.jump(&prefix, after, cx),
                None => cx.notify(),
            },
            "escape" => {
                self.end_find(cx);
            }
            "down" | "up" | "pagedown" | "pageup" | "home" | "end" | "enter" | "delete" => {
                self.end_find(cx);
                match key {
                    "down" => self.move_selection(1, cx),
                    "up" => self.move_selection(-1, cx),
                    "pagedown" => self.move_selection(page, cx),
                    "pageup" => self.move_selection(-page, cx),
                    "home" => self.move_selection(isize::MIN / 2, cx),
                    "end" => self.move_selection(isize::MAX / 2, cx),
                    "enter" => {
                        if let Some(r) = self.selected_row() {
                            cx.emit(TableEvent::Activate(r));
                        }
                    }
                    _ => {
                        if !(command || m.shift) {
                            cx.emit(TableEvent::Delete);
                        }
                    }
                }
            }
            _ if !command => {
                // a letter or a digit starts a word; once started, any character belongs to it
                let typed = ev.keystroke.key_char.as_deref().filter(|c| c.chars().count() == 1 && c.chars().all(|ch| ch.is_alphanumeric() || (spelling && !ch.is_control())));
                if let Some(c) = typed {
                    self.type_ahead(&c.to_string(), cx);
                }
            }
            _ => {}
        }
    }
}
