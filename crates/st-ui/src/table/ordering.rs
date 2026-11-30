//! The rows on screen, their displayed order and live titles; long lists are prepared away from the screen.

use super::*;

/// A list this long or longer is indexed and put in order on a background thread.
pub(super) const BACKGROUND_ROWS: usize = 8_192;

/// What is worked out once from a set of rows: the search text of each, the address index that takes live titles and
/// which columns have a value.
#[derive(Default)]
pub(super) struct Index {
    pub(super) haystack: Arc<Vec<String>>,
    pub(super) playing: PlayingRows,
    pub(super) populated: Populated,
}

impl Index {
    pub(super) fn of(rows: &[Row]) -> Index {
        let mut playing = PlayingRows::default();
        playing.append(rows, 0);
        Index { haystack: Arc::new(rows.iter().map(StationTable::search_text).collect()), playing, populated: Populated::of(rows) }
    }

    /// Extend an index already covering `0..base` with `rows[base..]`.
    pub(super) fn extend_from(&mut self, rows: &[Row], base: usize) {
        if base >= rows.len() {
            return;
        }
        Arc::make_mut(&mut self.haystack).extend(rows[base..].iter().map(StationTable::search_text));
        self.playing.append(&rows[base..], base);
        self.populated.add(&rows[base..]);
        self.populated.playing = self.playing.nonempty != 0;
    }
}

/// How the list is narrowed and ordered.
#[derive(Debug, Clone, Default)]
pub(super) struct Narrow {
    /// The search box, case-folded.
    pub(super) filter: String,
    /// The Fields box's filters, prepared for matching.
    pub(super) fields: Vec<(Col, FieldFilter)>,
    pub(super) sort: Option<(Col, bool)>,
    /// The feed's own columns that hold numbers (they sort as numbers).
    pub(super) numeric_extra: Vec<Col>,
}

impl Narrow {
    pub(super) fn query(&self) -> Query<'_> {
        let sort = self.sort.as_ref().map(|(col, desc)| (col, *desc, builtin_kind(col) == FieldKind::Number || self.numeric_extra.contains(col)));
        Query { filter: &self.filter, fields: &self.fields, sort }
    }
}

/// The work a background thread does for a long list.
pub(super) struct Job {
    pub(super) revision: u64,
    pub(super) chain: u64,
    pub(super) rows: Arc<Vec<Row>>,
    /// The search text of the rows, when they are already indexed.
    pub(super) text: Option<Arc<Vec<String>>>,
    /// A partial index of `0..base` to extend on the background thread instead of re-indexing from 0.
    pub(super) prefix: Option<Index>,
    pub(super) titles: std::collections::HashMap<usize, String>,
    pub(super) narrow: Narrow,
}

pub(super) struct Done {
    pub(super) revision: u64,
    pub(super) chain: u64,
    pub(super) rows: Arc<Vec<Row>>,
    pub(super) index: Option<Index>,
    pub(super) order: Vec<u32>,
}

impl Job {
    pub(super) fn run(self) -> Done {
        let (index, order) = match (self.text, self.prefix) {
            (Some(text), _) => (None, projected_order(&self.rows, &text, &self.narrow.query(), &self.titles)),
            (None, Some(mut index)) => {
                let base = index.haystack.len();
                index.extend_from(&self.rows, base);
                let order = projected_order(&self.rows, &index.haystack, &self.narrow.query(), &index.playing.titles);
                (Some(index), order)
            }
            (None, None) => {
                let index = Index::of(&self.rows);
                let order = projected_order(&self.rows, &index.haystack, &self.narrow.query(), &self.titles);
                (Some(index), order)
            }
        };
        Done { revision: self.revision, chain: self.chain, rows: self.rows, index, order }
    }
}

/// A long list that is not on screen yet.
pub(super) struct Incoming {
    pub(super) rows: Arc<Vec<Row>>,
    /// Complete or prefix index for `rows`, covering `0..index.haystack.len()`.
    pub(super) index: Option<Index>,
    /// Lineage id shared across progressive `append_rows` calls on the same list.
    pub(super) chain: u64,
}

/// The data of the table, apart from the window. `rows`, `index` and `order` always belong together and are what is on
/// screen; a long list is prepared beside them and swapped in whole, so the screen never shows a half-made one.
#[derive(Default)]
pub(super) struct ListModel {
    pub(super) rows: Arc<Vec<Row>>,
    pub(super) index: Index,
    pub(super) order: Vec<u32>,
    /// The column flags of the last list that had rows: an empty list keeps its columns.
    pub(super) kept: Populated,
    pub(super) incoming: Option<Incoming>,
    pub(super) narrow: Narrow,
    pub(super) selected: Selection,
    pub(super) revision: u64,
    pub(super) chain: u64,
    pub(super) job_active: bool,
    /// `order` or the rows on screen are behind what was last asked for.
    pub(super) waiting: bool,
    pub(super) pending_titles: Vec<(String, String)>,
    /// A row's place to select once the list that was asked for is shown.
    pub(super) select_after: Option<usize>,
}

impl ListModel {
    pub(super) fn set_rows(&mut self, rows: Arc<Vec<Row>>) {
        self.chain += 1;
        self.pending_titles.clear();
        self.select_after = None;
        if rows.len() < BACKGROUND_ROWS {
            self.incoming = None;
            let index = Index::of(&rows);
            self.install(rows, index);
        } else {
            self.incoming = Some(Incoming { rows, index: None, chain: self.chain });
        }
        self.rebuild();
    }

    pub(super) fn install(&mut self, rows: Arc<Vec<Row>>, index: Index) {
        if rows.is_empty() && !self.rows.is_empty() {
            self.kept = self.index.populated.clone();
        }
        // an order of the old rows must never address the new ones
        self.order.clear();
        self.rows = rows;
        self.index = index;
        self.selected.rows_replaced(&self.rows);
    }

    /// Keep the existing index when an addition arrives after it was prepared.
    pub(super) fn append_rows(&mut self, rows: Arc<Vec<Row>>, base: usize) {
        if self.incoming.is_none()
            && !self.job_active
            && base == self.rows.len()
            && self.index.haystack.len() == base
            && rows.len() >= base
            && rows.len().saturating_sub(base) < BACKGROUND_ROWS
        {
            self.index.extend_from(&rows, base);
            self.selected.rows_appended(&rows, base);
            self.rows = rows;
            self.rebuild();
            return;
        }
        if let Some(next) = self.incoming.as_mut() {
            if base == next.rows.len() && rows.len() >= base {
                next.rows = rows;
                self.select_after = None;
                self.rebuild();
                return;
            }
        }
        if self.incoming.is_none()
            && base == self.rows.len()
            && self.index.haystack.len() == base
            && rows.len() >= base
        {
            self.select_after = None;
            let (prefix, chain) = if base > 0 {
                // While `incoming` is present, `waiting` stays true so `patch_playing` never reads
                // `self.index.playing.indices` before `install` replaces `self.index`.
                let playing = PlayingRows {
                    indices: std::mem::take(&mut self.index.playing.indices),
                    titles: self.index.playing.titles.clone(),
                    nonempty: self.index.playing.nonempty,
                };
                let idx = Index {
                    haystack: self.index.haystack.clone(),
                    playing,
                    populated: self.index.populated.clone(),
                };
                (Some(idx), self.chain)
            } else {
                self.chain += 1;
                (None, self.chain)
            };
            self.incoming = Some(Incoming { rows, index: prefix, chain });
            self.rebuild();
            return;
        }
        self.set_rows(rows);
    }

    /// Does this column have a value, as far as the choice of columns goes?
    pub(super) fn has(&self, c: &Col) -> bool {
        if self.rows.is_empty() { self.kept.has(c) } else { self.index.populated.has(c) }
    }

    pub(super) fn rebuild(&mut self) {
        self.revision += 1;
        self.waiting = self.incoming.is_some() || self.rows.len() >= BACKGROUND_ROWS;
        if !self.waiting {
            self.order = projected_order(&self.rows, &self.index.haystack, &self.narrow.query(), &self.index.playing.titles);
        }
    }

    /// The next background work, if some is wanted and none is running.
    pub(super) fn take_job(&mut self) -> Option<Job> {
        if self.job_active || !self.waiting {
            return None;
        }
        self.job_active = true;
        let (rows, text, prefix, titles, chain) = match self.incoming.as_mut() {
            Some(next) => match next.index.as_ref() {
                Some(idx) if idx.haystack.len() == next.rows.len() => {
                    (next.rows.clone(), Some(idx.haystack.clone()), None, idx.playing.titles.clone(), next.chain)
                }
                Some(_) => {
                    let idx = next.index.take();
                    (next.rows.clone(), None, idx, std::collections::HashMap::new(), next.chain)
                }
                None => (next.rows.clone(), None, None, std::collections::HashMap::new(), next.chain),
            },
            None => (self.rows.clone(), Some(self.index.haystack.clone()), None, self.index.playing.titles.clone(), self.chain),
        };
        Some(Job { revision: self.revision, chain, rows, text, prefix, titles, narrow: self.narrow.clone() })
    }

    /// Take a finished job in. True when what was last asked for is now shown.
    pub(super) fn finish(&mut self, done: Done) -> bool {
        self.job_active = false;
        let for_next = self.incoming.as_ref().is_some_and(|n| Arc::ptr_eq(&n.rows, &done.rows));
        if done.revision != self.revision {
            // only the search, sort, or an append moved on: keep the index when it is a valid prefix of the incoming rows
            if let (Some(index), Some(next)) = (done.index, self.incoming.as_mut()) {
                let same_or_prefix = for_next || (done.chain == next.chain && index.haystack.len() <= next.rows.len());
                let better = next.index.as_ref().is_none_or(|cur| index.haystack.len() > cur.haystack.len());
                if same_or_prefix && better {
                    next.index = Some(index);
                }
            }
            return false;
        }
        self.waiting = false;
        if for_next {
            if let Some(index) = done.index.or_else(|| self.incoming.take().and_then(|n| n.index)) {
                self.incoming = None;
                self.install(done.rows, index);
            }
        }
        self.order = done.order;
        let titles = std::mem::take(&mut self.pending_titles);
        self.patch_playing(&titles);
        !self.waiting
    }

    /// New Now Playing texts for rows, by address; kept back while a job is still to come.
    pub(super) fn patch_playing(&mut self, patches: &[(String, String)]) -> Patched {
        if patches.is_empty() {
            return Patched::Nothing;
        }
        if self.waiting {
            for (url, title) in patches {
                if let Some((_, old)) = self.pending_titles.iter_mut().find(|(saved, _)| saved == url) {
                    old.clone_from(title);
                } else {
                    self.pending_titles.push((url.clone(), title.clone()));
                }
            }
            return Patched::Nothing;
        }
        let query = self.narrow.query();
        let index = &mut self.index;
        let out = index.playing.patch(&self.rows, Arc::make_mut(&mut index.haystack).as_mut_slice(), &mut self.order, &mut index.populated, &query, patches);
        if out == Patched::Order {
            self.rebuild();
        }
        out
    }
}

/// The displayed rows: indices into `rows`, filtered and sorted (ties keep the order of the list).
#[cfg(test)]
pub(super) fn build_order(rows: &[Row], haystack: &[String], q: &Query) -> Vec<u32> {
    projected_order(rows, haystack, q, &std::collections::HashMap::new())
}

pub(super) fn projected_order(rows: &[Row], haystack: &[String], q: &Query, titles: &std::collections::HashMap<usize, String>) -> Vec<u32> {
    let prepared: Vec<(&Col, PreparedFilter)> = q.fields.iter().map(|(c, f)| (c, PreparedFilter::compile(f))).collect();
    let needs_source = prepared.iter().any(|(c, _)| **c == Col::Source)
        || q.sort.is_some_and(|(c, _, numeric)| !numeric && *c == Col::Source);
    let source = if needs_source { crate::address::source_provider() } else { None };
    let filter_playing = prepared.iter().any(|(c, _)| **c == Col::Playing);
    let order: Vec<u32> = (0..rows.len() as u32)
        .filter(|&i| {
            let i = i as usize;
            if !q.filter.is_empty() && !haystack[i].contains(q.filter) {
                return false;
            }
            if prepared.is_empty() {
                return true;
            }
            let playing_override = if filter_playing { titles.get(&i).map(String::as_str) } else { None };
            prepared.iter().all(|(c, f)| passes_compiled(&rows[i], c, f, playing_override, source.as_ref()))
        })
        .collect();
    let Some((col, desc, numeric)) = q.sort else { return order };
    // One stable sort over the rows that are shown, each carrying its key (a sort key costs a lowered copy of the text,
    // so none is made for a row the search hides). Descending reverses the comparison, not the result, so rows with
    // equal keys keep the order of the list in both directions.
    if numeric {
        let mut keyed: Vec<(f64, u32)> = order.iter().map(|&i| (StationTable::key_num(&rows[i as usize], col), i)).collect();
        if desc {
            keyed.sort_by(|a, b| b.0.total_cmp(&a.0));
        } else {
            keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        keyed.into_iter().map(|(_, i)| i).collect()
    } else {
        let mut keyed: Vec<(String, u32)> = order
            .iter()
            .map(|&i| {
                let at = i as usize;
                let key = if *col == Col::Playing {
                    titles.get(&at).unwrap_or(&rows[at].playing).to_lowercase()
                } else {
                    StationTable::key_text_with(&rows[at], col, source.as_ref())
                };
                (key, i)
            })
            .collect();
        if desc {
            keyed.sort_by(|a, b| b.0.cmp(&a.0));
        } else {
            keyed.sort_by(|a, b| a.0.cmp(&b.0));
        }
        keyed.into_iter().map(|(_, i)| i).collect()
    }
}

/// What a Now Playing patch left to do.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Patched {
    /// No row carried another text: nothing changed.
    Nothing,
    /// Cells changed and the displayed order is already right.
    Cells,
    /// A changed row now passes or fails the search or the Fields box: the displayed order has to be built again.
    Order,
}

/// Live metadata is indexed separately from the shared catalog rows.
#[derive(Default)]
pub(super) struct PlayingRows {
    pub(super) indices: std::collections::HashMap<String, Vec<usize>>,
    pub(super) titles: std::collections::HashMap<usize, String>,
    pub(super) nonempty: usize,
}

impl PlayingRows {
    pub(super) fn append(&mut self, rows: &[Row], start: usize) {
        for (offset, row) in rows.iter().enumerate() {
            self.indices.entry(row.url.clone()).or_default().push(start + offset);
            self.nonempty += usize::from(!row.playing.is_empty());
        }
    }

    pub(super) fn text<'a>(&'a self, rows: &'a [Row], index: usize) -> &'a str {
        self.titles.get(&index).map_or(rows[index].playing.as_str(), String::as_str)
    }

    pub(super) fn get<'a>(&'a self, rows: &'a [Row], index: usize) -> std::borrow::Cow<'a, Row> {
        match self.titles.get(&index) {
            Some(title) => std::borrow::Cow::Owned(Row { playing: title.clone(), ..rows[index].clone() }),
            None => std::borrow::Cow::Borrowed(&rows[index]),
        }
    }

    pub(super) fn patch(&mut self, rows: &[Row], haystack: &mut [String], order: &mut Vec<u32>, populated: &mut Populated, q: &Query, patches: &[(String, String)]) -> Patched {
        let mut hits = std::collections::HashMap::new();
        for (url, title) in patches {
            if let Some(indices) = self.indices.get(url) {
                hits.extend(indices.iter().map(|&i| (i, title)));
            }
        }
        let sorted_by_playing = q.sort.is_some_and(|(c, _, _)| *c == Col::Playing);
        let (mut changed, mut rebuild) = (false, false);
        for (i, title) in hits {
            let old = self.text(rows, i);
            if old == title {
                continue;
            }
            let was_shown = row_shown(&self.get(rows, i), &haystack[i], q);
            self.nonempty = self.nonempty - usize::from(!old.is_empty()) + usize::from(!title.is_empty());
            if rows[i].playing == *title {
                self.titles.remove(&i);
            } else {
                self.titles.insert(i, title.clone());
            }
            let row = self.get(rows, i);
            haystack[i] = StationTable::search_text(&row);
            let now_shown = row_shown(&row, &haystack[i], q);
            changed = true;
            if was_shown != now_shown {
                rebuild = true;
            } else if now_shown && sorted_by_playing && !rebuild {
                self.move_by_playing(order, rows, i as u32, q.sort.is_some_and(|(_, desc, _)| desc));
            }
        }
        if !changed {
            return Patched::Nothing;
        }
        populated.playing = self.nonempty != 0;
        if rebuild { Patched::Order } else { Patched::Cells }
    }

    pub(super) fn move_by_playing(&self, order: &mut Vec<u32>, rows: &[Row], i: u32, desc: bool) {
        let Some(from) = order.iter().position(|x| *x == i) else { return };
        order.remove(from);
        let key = self.text(rows, i as usize).to_lowercase();
        let at = order.partition_point(|&j| {
            let other = self.text(rows, j as usize).to_lowercase();
            (if desc { key.cmp(&other) } else { other.cmp(&key) }).then(j.cmp(&i)) == Ordering::Less
        });
        order.insert(at, i);
    }
}

impl StationTable {
    pub fn set_rows(&mut self, rows: Arc<Vec<Row>>, cx: &mut Context<Self>) {
        self.list.set_rows(rows);
        self.start_job(cx);
    }

    /// Keep the existing index when an addition arrives after it was prepared.
    pub fn append_rows(&mut self, rows: Arc<Vec<Row>>, base: usize, cx: &mut Context<Self>) {
        self.list.append_rows(rows, base);
        self.start_job(cx);
    }

    /// True while a list, a search or a sort is still being prepared: `counts` is behind until `Narrowed`.
    pub fn settling(&self) -> bool {
        self.list.waiting
    }

    pub fn set_sort(&mut self, sort: Option<(Col, bool)>, cx: &mut Context<Self>) {
        self.list.narrow.sort = sort;
        self.rebuild(cx);
    }

    pub fn default_sort(&mut self, column: Option<(&str, bool)>, cx: &mut Context<Self>) {
        let col = column.and_then(|(name, desc)| {
            let c = match name {
                "title" => Col::Title,
                "genre" => Col::Genre,
                "bitrate" => Col::Bitrate,
                "format" => Col::Format,
                "listeners" => Col::Listeners,
                "votes" => Col::Votes,
                "country" => Col::Country,
                "description" => Col::Description,
                "playing" => Col::Playing,
                "homepage" => Col::Homepage,
                "listformat" => Col::Listformat,
                "source" => Col::Source,
                _ => return None,
            };
            Some((c, desc))
        });
        self.set_sort(col, cx);
    }

    pub(super) fn key_num(r: &Row, c: &Col) -> f64 {
        let clean = |f: f64| if f.is_finite() && f != 0.0 { f } else { 0.0 };
        match c {
            Col::Bitrate => r.bitrate as f64,
            Col::Listeners => r.listeners as f64,
            Col::Votes => r.votes as f64,
            Col::Extra(k) => match r.extra.iter().find(|(x, _)| x == k).map(|(_, v)| v) {
                Some(ExtraValue::Int(i)) => *i as f64,
                Some(ExtraValue::Float(f)) => clean(*f),
                // non-finite values and -0.0 normalise to +0.0 so total_cmp keeps ties and never sees NaN
                Some(ExtraValue::Text(t)) => t.trim().parse::<f64>().ok().map(clean).unwrap_or(0.0),
                None => 0.0,
            },
            _ => 0.0,
        }
    }

    pub(super) fn rebuild(&mut self, cx: &mut Context<Self>) {
        self.list.rebuild();
        self.start_job(cx);
    }

    /// Start the background work the list asks for, if any, and repaint.
    pub(super) fn start_job(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let Some(job) = self.list.take_job() else { return };
        cx.spawn(async move |this, cx| {
            let done = cx.background_executor().spawn(async move { job.run() }).await;
            let _ = this.update(cx, |this, cx| {
                if this.list.finish(done) {
                    if let Some(place) = this.list.select_after.take() {
                        this.select_displayed_index(place, cx);
                    }
                    cx.emit(TableEvent::Narrowed);
                }
                this.start_job(cx);
            });
        })
        .detach();
    }

    /// New Now Playing texts for rows, by address: `(url, text)`, the last text for an address wins. Only the rows that
    /// carry another text are touched: their search text is made again and, when the list is sorted by Now Playing,
    /// each is moved to its new place. Nothing else is rebuilt, so a song change on a long list costs next to nothing.
    pub fn set_rows_playing(&mut self, patches: &[(String, String)], cx: &mut Context<Self>) {
        match self.list.patch_playing(patches) {
            Patched::Nothing => {}
            Patched::Cells => cx.notify(),
            Patched::Order => self.start_job(cx),
        }
    }
}
