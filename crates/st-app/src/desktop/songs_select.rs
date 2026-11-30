//! Which songs of the history list are picked, the way a list with extended selection does it: a click picks one line,
//! Ctrl-click adds or drops one, Shift-click and Shift with the movement keys pick a run from the line picked first.
//! Also the two texts made from picked or shown songs. Lines are positions in the list; `rows` is the lines that hold a
//! song, in order, so a run steps over the day headings.

use crate::songlog::SongEntry;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Picks {
    pub lines: BTreeSet<usize>,
    /// Where a run starts.
    pub anchor: Option<usize>,
    /// The line the keyboard moves from, and the one Enter plays.
    pub lead: Option<usize>,
}

impl Picks {
    pub fn one(line: usize) -> Picks {
        Picks { lines: BTreeSet::from([line]), anchor: Some(line), lead: Some(line) }
    }

    pub fn contains(&self, line: usize) -> bool {
        self.lines.contains(&line)
    }

    /// A left click on `line` with the Ctrl and Shift keys as held.
    pub fn click(&mut self, line: usize, ctrl: bool, shift: bool, rows: &[usize]) {
        if shift {
            self.extend(line, ctrl, rows);
        } else if ctrl {
            if !self.lines.remove(&line) {
                self.lines.insert(line);
            }
            (self.anchor, self.lead) = (Some(line), Some(line));
        } else {
            *self = Picks::one(line);
        }
    }

    /// Pick the run from the anchor to `line`; `keep` leaves what was picked before.
    pub fn extend(&mut self, line: usize, keep: bool, rows: &[usize]) {
        let anchor = self.anchor.unwrap_or(line);
        if !keep {
            self.lines.clear();
        }
        let (from, to) = (anchor.min(line), anchor.max(line));
        let start = rows.partition_point(|&l| l < from);
        let end = rows.partition_point(|&l| l <= to);
        self.lines.extend(rows[start..end].iter().copied());
        (self.anchor, self.lead) = (Some(anchor), Some(line));
    }

    /// A right click: a line that is picked keeps the picks, any other line becomes the only one.
    pub fn context(&mut self, line: usize) {
        if self.contains(line) {
            self.lead = Some(line);
        } else {
            *self = Picks::one(line);
        }
    }

    pub fn all(&mut self, rows: &[usize]) {
        self.lines = rows.iter().copied().collect();
        self.anchor = rows.first().copied();
        self.lead = rows.last().copied();
    }

    /// The line that takes the selection when the picked ones go: the next one down from the lead that stays, else the
    /// next one up.
    pub fn successor(&self, rows: &[usize]) -> Option<usize> {
        let from = self.lead.or_else(|| self.lines.first().copied())?;
        let stays = |l: &&usize| !self.lines.contains(l);
        rows.iter().filter(|l| **l > from).find(stays).or_else(|| rows.iter().rev().filter(|l| **l < from).find(stays)).copied()
    }
}

/// What the right-click menu and Ctrl+C copy of the picked songs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Part {
    Song,
    Artist,
    Title,
    Station,
}

impl Part {
    fn of(self, e: &SongEntry) -> &str {
        match self {
            Part::Song => &e.song,
            Part::Artist => e.artist_title().0,
            Part::Title => e.artist_title().1,
            Part::Station => &e.station,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Part::Song => "Song",
            Part::Artist => "Artist",
            Part::Title => "Title",
            Part::Station => "Station",
        }
    }
}

/// One line for each song that has the part.
pub(crate) fn part_text(entries: &[&SongEntry], part: Part) -> String {
    entries.iter().map(|e| part.of(e)).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n")
}

/// "Copy list": a table with tabs between the cells, a heading line first, then `Time, Artist, Title, Station, Source`
/// for each song. `when` writes a time.
pub(crate) fn table_text(entries: &[&SongEntry], when: impl Fn(i64) -> String) -> String {
    let mut lines = vec!["Time\tArtist\tTitle\tStation\tSource".to_string()];
    lines.extend(entries.iter().map(|e| {
        let (artist, title) = e.artist_title();
        let title = if title.is_empty() { e.song.as_str() } else { title };
        format!("{}\t{artist}\t{title}\t{}\t{}", when(e.at), e.station, e.source)
    }));
    lines.join("\n")
}

#[cfg(test)]
include!("songs_select.tests.rs");
