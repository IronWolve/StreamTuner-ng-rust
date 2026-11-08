//! The station table (plan 4.9): a virtualised list with its own header, sort, filter and selection. Row identity is the
//! station URL; a permutation `order` maps displayed rows to `rows`, rebuilt when the data, sort or filter change.

use crate::theme::tokens;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::rc::Rc;
use st_core::pyutil::thousands;
use st_core::security::redact_url;
use st_core::{ExtraColumn, ExtraValue, Row};
use std::cmp::Ordering;
use std::ops::Range;
use std::sync::Arc;

pub const ROW_HEIGHT: f32 = 30.0;
pub const HEADER_HEIGHT: f32 = 30.0;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Col {
    Title,
    Genre,
    Bitrate,
    Format,
    Listeners,
    Votes,
    Country,
    Description,
    Playing,
    Url,
    Extra(String),
}

#[derive(Debug, Clone)]
pub struct ColumnDef {
    pub col: Col,
    pub label: String,
    pub width: f32,
    pub numeric: bool,
}

pub fn builtin_columns() -> Vec<ColumnDef> {
    let d = |col, label: &str, width, numeric| ColumnDef { col, label: label.into(), width, numeric };
    vec![
        d(Col::Title, "Station", 230.0, false),
        d(Col::Genre, "Genre", 100.0, false),
        d(Col::Bitrate, "Bitrate", 60.0, true),
        d(Col::Format, "Codec", 60.0, false),
        d(Col::Listeners, "Listeners", 80.0, true),
        d(Col::Votes, "Votes", 65.0, true),
        d(Col::Country, "Country", 95.0, false),
        d(Col::Description, "Description", 200.0, false),
        d(Col::Playing, "Now Playing", 200.0, false),
        d(Col::Url, "URL", 200.0, false),
    ]
}

pub enum TableEvent {
    /// Double-click or Enter on a row.
    Activate(Row),
    /// Right-click on a row at a window position.
    Context(Row, Point<Pixels>),
    Selected(Option<Row>),
}

pub type FavFn = Arc<dyn Fn(&str) -> bool + Send + Sync>;
/// Builds the right-click menu of a row.
pub type MenuFn = Rc<dyn Fn(PopupMenu, &Row, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

pub struct StationTable {
    rows: Arc<Vec<Row>>,
    haystack: Vec<String>,
    order: Vec<u32>,
    columns: Vec<ColumnDef>,
    extra: Vec<ExtraColumn>,
    sort: Option<(Col, bool)>,
    filter: String,
    selected: Option<String>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    is_fav: FavFn,
    visible_cols: Vec<String>,
    last_click: Option<(usize, std::time::Instant)>,
    menu: Option<MenuFn>,
}

impl EventEmitter<TableEvent> for StationTable {}

fn extra_text(r: &Row, key: &str, numeric_int: bool) -> String {
    match r.extra.iter().find(|(k, _)| k == key).map(|(_, v)| v) {
        Some(ExtraValue::Text(s)) => s.clone(),
        Some(ExtraValue::Int(i)) => if numeric_int { thousands(*i as u64) } else { i.to_string() },
        Some(ExtraValue::Float(f)) => format!("{f}"),
        None => String::new(),
    }
}

impl StationTable {
    pub fn new(is_fav: FavFn, cx: &mut Context<Self>) -> StationTable {
        StationTable {
            rows: Arc::new(Vec::new()),
            haystack: Vec::new(),
            order: Vec::new(),
            columns: builtin_columns(),
            extra: Vec::new(),
            sort: None,
            filter: String::new(),
            selected: None,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            is_fav,
            visible_cols: Vec::new(),
            last_click: None,
            menu: None,
        }
    }

    pub fn set_context_menu(&mut self, f: MenuFn) {
        self.menu = Some(f);
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    fn search_text(r: &Row) -> String {
        let mut s = format!("{} {} {} {} {}", r.title, r.genre, r.country, r.description, r.playing);
        for (_, v) in &r.extra {
            if let ExtraValue::Text(t) = v {
                s.push(' ');
                s.push_str(t);
            }
        }
        s.to_lowercase()
    }

    pub fn set_extra_columns(&mut self, extra: Vec<ExtraColumn>, cx: &mut Context<Self>) {
        self.extra = extra;
        self.columns.retain(|c| !matches!(c.col, Col::Extra(_)));
        for e in &self.extra {
            self.columns.push(ColumnDef { col: Col::Extra(e.key.clone()), label: e.label.clone(), width: 100.0, numeric: matches!(e.kind, st_core::ExtraKind::Int | st_core::ExtraKind::Float) });
        }
        cx.notify();
    }

    /// `visible_columns` from the settings (empty: every populated column except the URL).
    pub fn set_visible_columns(&mut self, names: Vec<String>, cx: &mut Context<Self>) {
        self.visible_cols = names;
        cx.notify();
    }

    pub fn set_rows(&mut self, rows: Arc<Vec<Row>>, cx: &mut Context<Self>) {
        self.haystack = rows.iter().map(Self::search_text).collect();
        self.rows = rows;
        self.rebuild(cx);
    }

    pub fn set_filter(&mut self, text: &str, cx: &mut Context<Self>) {
        self.filter = text.trim().to_lowercase();
        self.rebuild(cx);
    }

    pub fn set_sort(&mut self, sort: Option<(Col, bool)>, cx: &mut Context<Self>) {
        self.sort = sort;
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
                _ => return None,
            };
            Some((c, desc))
        });
        self.set_sort(col, cx);
    }

    fn key_num(r: &Row, c: &Col) -> f64 {
        match c {
            Col::Bitrate => r.bitrate as f64,
            Col::Listeners => r.listeners as f64,
            Col::Votes => r.votes as f64,
            Col::Extra(k) => match r.extra.iter().find(|(x, _)| x == k).map(|(_, v)| v) {
                Some(ExtraValue::Int(i)) => *i as f64,
                Some(ExtraValue::Float(f)) => *f,
                Some(ExtraValue::Text(t)) => t.parse().unwrap_or(0.0),
                None => 0.0,
            },
            _ => 0.0,
        }
    }

    fn key_text(r: &Row, c: &Col) -> String {
        match c {
            Col::Title => r.title.to_lowercase(),
            Col::Genre => r.genre.to_lowercase(),
            Col::Format => r.format.to_lowercase(),
            Col::Country => r.country.to_lowercase(),
            Col::Description => r.description.to_lowercase(),
            Col::Playing => r.playing.to_lowercase(),
            Col::Url => r.url.to_lowercase(),
            Col::Extra(k) => extra_text(r, k, false).to_lowercase(),
            _ => String::new(),
        }
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let mut order: Vec<u32> = (0..self.rows.len() as u32).filter(|i| self.filter.is_empty() || self.haystack[*i as usize].contains(&self.filter)).collect();
        if let Some((col, desc)) = &self.sort {
            let numeric = self.columns.iter().find(|c| &c.col == col).is_some_and(|c| c.numeric);
            if numeric {
                let keys: Vec<f64> = self.rows.iter().map(|r| Self::key_num(r, col)).collect();
                order.sort_by(|a, b| keys[*a as usize].partial_cmp(&keys[*b as usize]).unwrap_or(Ordering::Equal));
            } else {
                let keys: Vec<String> = self.rows.iter().map(|r| Self::key_text(r, col)).collect();
                order.sort_by(|a, b| keys[*a as usize].cmp(&keys[*b as usize]));
            }
            if *desc {
                // stable descending: reverse the comparison, not the result
                let numeric_keys = numeric;
                if numeric_keys {
                    let keys: Vec<f64> = self.rows.iter().map(|r| Self::key_num(r, col)).collect();
                    order.sort_by(|a, b| keys[*b as usize].partial_cmp(&keys[*a as usize]).unwrap_or(Ordering::Equal));
                } else {
                    let keys: Vec<String> = self.rows.iter().map(|r| Self::key_text(r, col)).collect();
                    order.sort_by(|a, b| keys[*b as usize].cmp(&keys[*a as usize]));
                }
            }
        }
        self.order = order;
        cx.notify();
    }

    /// `(displayed rows, all rows)`.
    pub fn counts(&self) -> (usize, usize) {
        (self.order.len(), self.rows.len())
    }

    pub fn displayed(&self) -> usize {
        self.order.len()
    }

    pub fn total(&self) -> usize {
        self.rows.len()
    }

    pub fn selected_row(&self) -> Option<Row> {
        let url = self.selected.as_ref()?;
        self.rows.iter().find(|r| &r.url == url).cloned()
    }

    pub fn select_url(&mut self, url: Option<String>, cx: &mut Context<Self>) {
        self.selected = url;
        cx.emit(TableEvent::Selected(self.selected_row()));
        cx.notify();
    }

    fn visible(&self) -> Vec<ColumnDef> {
        let populated = |c: &Col| -> bool {
            self.rows.iter().any(|r| match c {
                Col::Genre => !r.genre.is_empty(),
                Col::Bitrate => r.bitrate > 0,
                Col::Format => !r.format.is_empty(),
                Col::Listeners => r.listeners > 0,
                Col::Votes => r.votes > 0,
                Col::Country => !r.country.is_empty(),
                Col::Description => !r.description.is_empty(),
                Col::Playing => !r.playing.is_empty(),
                Col::Url => true,
                Col::Extra(k) => r.extra.iter().any(|(x, v)| x == k && !matches!(v, ExtraValue::Text(t) if t.is_empty())),
                Col::Title => true,
            })
        };
        let names = ["title", "genre", "bitrate", "format", "listeners", "votes", "country", "description", "playing", "url"];
        self.columns
            .iter()
            .filter(|c| match &c.col {
                Col::Title => true,
                Col::Extra(_) => populated(&c.col),
                col => {
                    let idx = [Col::Title, Col::Genre, Col::Bitrate, Col::Format, Col::Listeners, Col::Votes, Col::Country, Col::Description, Col::Playing, Col::Url].iter().position(|x| x == col).unwrap_or(0);
                    if self.visible_cols.is_empty() { *col != Col::Url && populated(col) } else { self.visible_cols.iter().any(|n| n == names[idx]) }
                }
            })
            .cloned()
            .collect()
    }

    fn cell(&self, r: &Row, c: &Col) -> String {
        match c {
            Col::Title => if (self.is_fav)(&r.url) { format!("\u{2605} {}", r.title) } else { r.title.clone() },
            Col::Genre => r.genre.clone(),
            Col::Bitrate => if r.bitrate > 0 { format!("{}k", r.bitrate) } else { String::new() },
            Col::Format => r.format.replace("audio/", ""),
            Col::Listeners => if r.listeners > 0 { thousands(r.listeners as u64) } else { String::new() },
            Col::Votes => if r.votes > 0 { thousands(r.votes as u64) } else { String::new() },
            Col::Country => r.country.clone(),
            Col::Description => r.description.clone(),
            Col::Playing => r.playing.clone(),
            Col::Url => redact_url(&r.url),
            Col::Extra(k) => {
                let int = self.extra.iter().any(|e| &e.key == k && e.kind == st_core::ExtraKind::Int);
                extra_text(r, k, int)
            }
        }
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.order.is_empty() {
            return;
        }
        let cur = self.selected.as_ref().and_then(|u| self.order.iter().position(|i| &self.rows[*i as usize].url == u));
        let next = match cur {
            None => if delta >= 0 { 0 } else { self.order.len() - 1 },
            Some(i) => (i as isize + delta).clamp(0, self.order.len() as isize - 1) as usize,
        };
        let url = self.rows[self.order[next] as usize].url.clone();
        self.select_url(Some(url), cx);
        self.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
    }
}

impl Render for StationTable {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx).clone();
        let cols = self.visible();
        let total_w: f32 = cols.iter().map(|c| c.width).sum();
        let sort = self.sort.clone();
        let header = div().flex().flex_row().h(px(HEADER_HEIGHT)).w(px(total_w)).bg(t.panel2).children(cols.iter().enumerate().map(|(i, c)| {
            let col = c.col.clone();
            let active = sort.as_ref().filter(|(s, _)| *s == col).map(|(_, d)| *d);
            let label = match active {
                Some(true) => format!("{} \u{25be}", c.label),
                Some(false) => format!("{} \u{25b4}", c.label),
                None => c.label.clone(),
            };
            div()
                .id(("hdr", i))
                .w(px(c.width))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .px_2()
                .border_r_1()
                .border_color(t.bg)
                .text_color(t.text)
                .when(active.is_some(), |d| d.font_weight(FontWeight::BOLD))
                .overflow_hidden()
                .child(label)
                .on_click(cx.listener(move |this, _ev, _w, cx| {
                    let next = match &this.sort {
                        Some((s, desc)) if *s == col => Some((col.clone(), !*desc)),
                        _ => Some((col.clone(), false)),
                    };
                    this.set_sort(next, cx);
                }))
        }));
        let count = self.order.len();
        let cols2 = cols.clone();
        let list = uniform_list(
            "station-rows",
            count,
            cx.processor(move |this, range: Range<usize>, _window, cx| {
                let t = tokens(cx).clone();
                range
                    .map(|vi| {
                        let r = &this.rows[this.order[vi] as usize];
                        let selected = this.selected.as_deref() == Some(r.url.as_str());
                        let url = r.url.clone();
                        let row_for_click = r.clone();
                        let row_for_ctx = r.clone();
                        let el = div()
                            .id(("row", vi))
                            .flex()
                            .flex_row()
                            .h(px(ROW_HEIGHT))
                            .w(px(total_w))
                            .border_b_1()
                            .border_color(t.grid)
                            .when(selected, |d| d.bg(t.on).text_color(t.on_text))
                            .when(!selected, |d| d.text_color(t.text).hover(|h| h.bg(t.panel2)))
                            .children(cols2.iter().map(|c| {
                                div().w(px(c.width)).h_full().flex().items_center().px_2().border_r_1().border_color(t.grid).overflow_hidden().whitespace_nowrap().child(this.cell(r, &c.col))
                            }))
                            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                window.focus(&this.focus, cx);
                                this.select_url(Some(url.clone()), cx);
                                if ev.click_count() >= 2 {
                                    cx.emit(TableEvent::Activate(row_for_click.clone()));
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                    window.focus(&this.focus, cx);
                                    this.select_url(Some(row_for_ctx.url.clone()), cx);
                                    cx.emit(TableEvent::Context(row_for_ctx.clone(), ev.position));
                                }),
                            )
                            ;
                        match this.menu.clone() {
                            Some(f) => {
                                let row = r.clone();
                                el.context_menu(move |menu, window, cx| f(menu, &row, window, cx)).into_any_element()
                            }
                            None => el.into_any_element(),
                        }
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .w(px(total_w))
        .flex_1();
        div()
            .id("station-table")
            .track_focus(&self.focus)
            .key_context("StationTable")
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _w, cx| match ev.keystroke.key.as_str() {
                "down" => this.move_selection(1, cx),
                "up" => this.move_selection(-1, cx),
                "pagedown" => this.move_selection(15, cx),
                "pageup" => this.move_selection(-15, cx),
                "home" => this.move_selection(isize::MIN / 2, cx),
                "end" => this.move_selection(isize::MAX / 2, cx),
                "enter" => {
                    if let Some(r) = this.selected_row() {
                        cx.emit(TableEvent::Activate(r));
                    }
                }
                _ => {}
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(t.panel)
            .border_1()
            .border_color(t.panel2)
            .overflow_x_hidden()
            .child(header)
            .child(list)
    }
}

#[allow(dead_code)]
fn _unused(_: &FocusHandle) {}
