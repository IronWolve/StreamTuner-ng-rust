//! The table's side of the columns: which ones show, fitting, order, widths and the header drags.

use super::*;

/// Maximum measured text width before `fitted_width` hits its 460 px ceiling (`437 + 23 = 460`).
const FIT_NEED_CAP: f32 = 437.0;

/// Compute the text width needed for a column from its cell texts, skipping duplicates and stopping once the width
/// ceiling is reached.
pub(super) fn fit_column_need<F: FnMut(&str) -> f32>(heading_need: f32, picture: f32, texts: impl IntoIterator<Item = String>, mut measure: F) -> f32 {
    let mut need = heading_need;
    let mut seen: HashSet<String> = HashSet::new();
    for text in texts {
        if need >= FIT_NEED_CAP {
            break;
        }
        if text.is_empty() || seen.contains(&text) {
            continue;
        }
        need = need.max(measure(&text) + picture);
        seen.insert(text);
    }
    need
}

/// Station (`"title"`) is pinned first and cannot be dragged to reorder.
pub(super) fn can_reorder_column(key: &str) -> bool {
    key != "title"
}

impl StationTable {
    /// Extra columns the user hid for this service (`hidden_extra_columns[cid]`, bare keys).
    pub fn set_hidden_extra(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
        self.hidden_extra = keys;
        cx.notify();
    }

    /// Which built-in fields the feed on screen really has; the automatic columns are limited to them.
    pub fn set_offered(&mut self, offered: Option<Vec<String>>, cx: &mut Context<Self>) {
        self.offered = offered;
        cx.notify();
    }

    pub fn set_mixed(&mut self, mixed: bool, cx: &mut Context<Self>) {
        self.mixed = mixed;
        cx.notify();
    }

    /// The columns the user chose for the feed on screen (`feed_columns[cid]`), or `None` for the automatic set.
    pub fn set_feed_columns(&mut self, cols: Option<Vec<String>>, cx: &mut Context<Self>) {
        self.feed_cols = cols;
        cx.notify();
    }

    /// The keys of the columns shown now.
    pub fn shown_keys(&self) -> Vec<String> {
        self.visible().iter().map(|c| col_key(&c.col)).collect()
    }

    /// Default widths and order for every column, keeping which columns are shown.
    pub fn reset_layout(&mut self, cx: &mut Context<Self>) {
        let defaults = builtin_columns();
        let mut ordered: Vec<ColumnDef> = Vec::new();
        for d in &defaults {
            if let Some(i) = self.columns.iter().position(|c| c.col == d.col) {
                ordered.push(self.columns.remove(i));
            }
        }
        ordered.append(&mut self.columns);
        self.columns = ordered;
        for c in &mut self.columns {
            c.width = defaults.iter().find(|d| d.col == c.col).map_or(100.0, |d| d.width);
        }
        self.width_hint.clear();
        self.order_hint.clear();
        cx.notify();
    }

    /// Every column the Columns menu lists: (key, label, shown now). Built-ins always; extras of the current service.
    pub fn column_choices(&self) -> Vec<(String, String, bool)> {
        let shown: Vec<String> = self.visible().iter().map(|c| col_key(&c.col)).collect();
        self.columns.iter().map(|c| (col_key(&c.col), c.label.clone(), shown.contains(&col_key(&c.col)))).collect()
    }

    /// Whether any loaded row has something in this column.
    pub fn field_has_data(&self, key: &str) -> bool {
        col_from_key(key).is_some_and(|c| self.list.has(&c))
    }

    /// Give every shown column the width its heading and cells need. The first 1000 rows of the list as shown are
    /// measured, which is enough to size a column and quick on a long list.
    pub fn fit_columns(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let theme = gpui_kit::component::Theme::global(cx);
        let (family, size) = (theme.font_family.clone(), theme.font_size);
        let measure = |text: &str, bold: bool| -> f32 {
            if text.is_empty() {
                return 0.0;
            }
            let line: SharedString = text.replace(['\n', '\r'], " ").into();
            let mut face = font(family.clone());
            if bold {
                face.weight = FontWeight::BOLD;
            }
            let run = TextRun { len: line.len(), font: face, color: Hsla::default(), background_color: None, underline: None, strikethrough: None };
            window.text_system().shape_line(line, size, &[run], None).width.into()
        };
        let mut widths = self.widths();
        for column in self.visible() {
            // the sort mark takes room beside the heading
            let heading = measure(&format!("{} \u{25be}", column.label), true);
            let picture = if column.col == Col::Title { 22.0 } else { 0.0 };
            let col = &column.col;
            let texts = self.list.order.iter().take(1000).map(|&i| {
                let idx = i as usize;
                if *col == Col::Playing {
                    self.list.index.playing.text(&self.list.rows, idx).to_string()
                } else {
                    self.cell(&self.list.rows[idx], col)
                }
            });
            let need = fit_column_need(heading, picture, texts, |t| measure(t, false));
            let key = col_key(col);
            if let Some((_, width)) = widths.iter_mut().find(|(k, _)| *k == key) {
                *width = fitted_width(need);
            }
        }
        self.set_widths(&widths, cx);
        cx.emit(TableEvent::ColumnsChanged);
    }

    /// Current widths by key, for `ui_columns`.
    pub fn widths(&self) -> Vec<(String, f32)> {
        self.columns.iter().map(|c| (col_key(&c.col), c.width)).collect()
    }

    pub fn set_widths(&mut self, w: &[(String, f32)], cx: &mut Context<Self>) {
        self.width_hint = w.to_vec();
        for c in &mut self.columns {
            if let Some((_, px)) = w.iter().find(|(k, _)| *k == col_key(&c.col)) {
                c.width = px.clamp(30.0, 3000.0);
            }
        }
        cx.notify();
    }

    /// Every column's key in its current order (built-ins and the feed's own fields), for the saved layout.
    pub fn order(&self) -> Vec<String> {
        self.columns.iter().map(|c| col_key(&c.col)).collect()
    }

    /// Apply a saved order. Columns it names come first in its order, the others follow in the order they have; Station
    /// stays first. A column that is created later (the feed's own fields) is placed by the same order.
    pub fn set_order(&mut self, keys: &[String], cx: &mut Context<Self>) {
        self.order_hint = keys.to_vec();
        self.apply_order();
        cx.notify();
    }

    pub(super) fn apply_order(&mut self) {
        if self.order_hint.is_empty() {
            return;
        }
        let mut rest: Vec<ColumnDef> = std::mem::take(&mut self.columns);
        let mut out: Vec<ColumnDef> = Vec::new();
        for k in &self.order_hint {
            if let Some(i) = rest.iter().position(|c| col_key(&c.col) == *k) {
                out.push(rest.remove(i));
            }
        }
        out.extend(rest);
        if let Some(i) = out.iter().position(|c| c.col == Col::Title) {
            let t = out.remove(i);
            out.insert(0, t);
        }
        self.columns = out;
    }

    /// A column's width as drawn: the last shown column also stretches to fill the pane, so that is the width a drag on
    /// its edge has to start from.
    pub(super) fn drawn_width(&self, key: &str) -> f32 {
        let vis = self.visible();
        let Some(i) = vis.iter().position(|c| col_key(&c.col) == key) else { return 100.0 };
        let w = vis[i].width;
        if i + 1 == vis.len() {
            let view: f32 = self.hscroll.bounds().size.width.into();
            let before: f32 = vis[..i].iter().map(|c| c.width).sum();
            w.max(view - before)
        } else {
            w
        }
    }

    /// Where a dragged column would be dropped for a mouse at window x: the index of the shown column it goes before
    /// (the count of columns means the end). Station stays first.
    pub(super) fn boundary_for(&self, widths: &[f32], x: f32) -> usize {
        let left: f32 = self.hscroll.bounds().origin.x.into();
        let scrolled: f32 = self.hscroll.offset().x.into();
        boundary_at(widths, x - left - scrolled)
    }

    /// Move a column to go before the shown column at `boundary` (or last). False when nothing changes.
    pub(super) fn drop_column(&mut self, key: &str, boundary: usize) -> bool {
        let vis = self.visible();
        let Some(from_v) = vis.iter().position(|c| col_key(&c.col) == key) else { return false };
        if !can_reorder_column(key) || boundary == from_v || boundary == from_v + 1 {
            return false;
        }
        let before = vis.get(boundary).map(|c| col_key(&c.col));
        let last = vis.last().map(|c| col_key(&c.col));
        let Some(from) = self.columns.iter().position(|c| col_key(&c.col) == key) else { return false };
        let moved = self.columns.remove(from);
        let to = match before {
            Some(k) => self.columns.iter().position(|c| col_key(&c.col) == k).unwrap_or(self.columns.len()),
            None => last.and_then(|k| self.columns.iter().position(|c| col_key(&c.col) == k)).map_or(self.columns.len(), |i| i + 1),
        };
        self.columns.insert(to.min(self.columns.len()), moved);
        self.order_hint = self.order();
        true
    }

    /// The mouse moved with the button held: widen or narrow the column, or carry a dragged header.
    pub(super) fn drag_to(&mut self, x: f32, cx: &mut Context<Self>) {
        self.drag_x = x;
        if let Some((_, x0, active)) = self.reorder.as_mut() {
            if !*active && (x - *x0).abs() > 6.0 {
                *active = true;
                self.suppress_click = true;
            }
        }
        if let Some((key, x0, w0)) = self.resizing.clone() {
            let w = (w0 + x - x0).clamp(30.0, 3000.0);
            if let Some(c) = self.columns.iter_mut().find(|c| col_key(&c.col) == key) {
                c.width = w;
            }
        }
        cx.notify();
    }

    /// The button was let go (anywhere): finish a resize or drop the dragged header.
    pub(super) fn drag_end(&mut self, x: f32, cx: &mut Context<Self>) {
        self.drag_x = x;
        if let Some((key, _, _)) = self.resizing.take() {
            if let Some(c) = self.columns.iter().find(|c| col_key(&c.col) == key) {
                remember_width(&mut self.width_hint, &key, c.width);
            }
            cx.emit(TableEvent::ColumnsChanged);
        }
        if let Some((key, _, active)) = self.reorder.take() {
            if active {
                let vis = self.visible();
                let last = vis.len().saturating_sub(1);
                let widths: Vec<f32> = vis.iter().enumerate().map(|(i, c)| if i == last { self.drawn_width(&col_key(&c.col)) } else { c.width }).collect();
                let boundary = self.boundary_for(&widths, x);
                if self.drop_column(&key, boundary) {
                    cx.emit(TableEvent::ColumnsChanged);
                }
            }
        }
        cx.notify();
    }

    /// Reset columns: default widths, order and automatic visibility.
    pub fn reset_columns(&mut self, cx: &mut Context<Self>) {
        let defaults = builtin_columns();
        let mut ordered: Vec<ColumnDef> = Vec::new();
        for d in &defaults {
            if let Some(i) = self.columns.iter().position(|c| c.col == d.col) {
                ordered.push(self.columns.remove(i));
            }
        }
        ordered.append(&mut self.columns);
        self.columns = ordered;
        for c in &mut self.columns {
            c.width = defaults.iter().find(|d| d.col == c.col).map_or(100.0, |d| d.width);
        }
        self.visible_cols.clear();
        self.hidden_extra.clear();
        self.feed_cols = None;
        self.width_hint.clear();
        self.order_hint.clear();
        cx.notify();
    }

    pub fn set_extra_columns(&mut self, extra: Vec<ExtraColumn>, cx: &mut Context<Self>) {
        // a column that was already there keeps its width; a new one takes the feed's saved width, or 100
        let kept: Vec<(String, f32)> = self.columns.iter().filter(|c| matches!(c.col, Col::Extra(_))).map(|c| (col_key(&c.col), c.width)).collect();
        self.extra = extra;
        self.columns.retain(|c| !matches!(c.col, Col::Extra(_)));
        for e in &self.extra {
            let key = format!("x:{}", e.key);
            let width = extra_width(&key, &kept, &self.width_hint);
            self.columns.push(ColumnDef { col: Col::Extra(e.key.clone()), label: e.label.clone(), width, numeric: matches!(e.kind, st_core::ExtraKind::Int | st_core::ExtraKind::Float) });
        }
        self.apply_order();
        self.list.narrow.numeric_extra = self.columns.iter().filter(|c| c.numeric && matches!(c.col, Col::Extra(_))).map(|c| c.col.clone()).collect();
        cx.notify();
    }

    /// `visible_columns` from the settings (empty: every populated column except the URL).
    pub fn set_visible_columns(&mut self, names: Vec<String>, cx: &mut Context<Self>) {
        self.visible_cols = names;
        cx.notify();
    }

    pub(super) fn visible(&self) -> Vec<ColumnDef> {
        visible_columns(&self.columns, self.feed_cols.as_deref(), &self.visible_cols, &self.hidden_extra, &self.extra, self.offered.as_deref(), self.mixed, &|c| self.list.has(c))
    }
}
