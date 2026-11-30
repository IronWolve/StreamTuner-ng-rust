//! The station table (plan 4.9): a virtualised list with its own header, sort, filter and selection. Row identity is the
//! station URL; a permutation `order` maps displayed rows to `rows`, rebuilt when the data, sort or filter change.

use crate::theme::tokens;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::rc::Rc;
use st_core::compat::thousands;
use st_core::{ExtraColumn, ExtraValue, Row};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

mod arrange;
mod columns;
mod filtering;
mod find;
mod ordering;
mod render;
mod selection;
mod time;

pub use columns::{builtin_columns, builtin_kind, col_from_key, col_key, extra_kind, Col, ColumnDef, ALWAYS_OFFERED, BUILTIN_KEYS};
pub use filtering::{parse_day, passes, FieldFilter, FieldKind};
pub use time::{format_time_in, local_seconds, local_time};
use columns::*;
use filtering::*;
use find::*;
use ordering::*;
use selection::*;

pub const ROW_HEIGHT: f32 = 30.0;

pub const HEADER_HEIGHT: f32 = 30.0;

pub enum TableEvent {
    /// Double-click or Enter on a row.
    Activate(Row),
    /// Right-click on a row at a window position.
    Context(Row, Point<Pixels>),
    Selected(Option<Row>),
    /// A single mouse click on a row (not keyboard navigation): the status line shows its details.
    Clicked(Row),
    /// A header edge drag ended: the widths changed and should be saved.
    ColumnsChanged,
    /// Plain Space: play the selected station, or stop the one playing.
    Space,
    /// Delete: remove the selected station from Local or from Favorites.
    Delete,
    /// A list or a query that was prepared away from the screen is now shown: `counts` speaks of it.
    Narrowed,
}

pub type FavFn = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Builds the right-click menu of a row.
pub type MenuFn = Rc<dyn Fn(PopupMenu, &Row, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

/// The icon of a row, asked for only while the row is painted; `None` shows no icon.
pub type IconFn = Arc<dyn Fn(&Row) -> Option<Arc<RenderImage>> + Send + Sync>;

/// A short stand-in (the service's mark) drawn when a row has no picture yet.
pub type MarkFn = Arc<dyn Fn(&Row) -> Option<String> + Send + Sync>;

/// Builds the right-click menu of the header (the hidden-columns menu).
pub type HeaderMenuFn = Rc<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

pub struct StationTable {
    list: ListModel,
    columns: Vec<ColumnDef>,
    extra: Vec<ExtraColumn>,
    scroll: UniformListScrollHandle,
    /// Horizontal scrolling of the header and the rows together, for when the columns are wider than the pane.
    hscroll: ScrollHandle,
    /// Saved widths of this feed's columns, kept for the extra columns that are created when its rows load.
    width_hint: Vec<(String, f32)>,
    /// The column the last click was in: letters typed afterwards jump to its entries.
    find_col: Col,
    find: Find,
    focus: FocusHandle,
    is_fav: FavFn,
    visible_cols: Vec<String>,
    hidden_extra: Vec<String>,
    /// This feed's own choice of columns (column keys); `None`: the automatic set from the settings and the feed's defaults.
    feed_cols: Option<Vec<String>>,
    /// The built-in fields the feed's data really carries (`None`: every one); the default columns never go beyond them.
    offered: Option<Vec<String>>,
    /// The rows come from several services (Favorites, Local, a search of every service): Source starts shown.
    mixed: bool,
    /// A header-edge drag: (column key, mouse x at the start, width at the start).
    resizing: Option<(String, f32, f32)>,
    /// A header drag that may reorder a column: (key, mouse x at the start, past the 6 px threshold).
    reorder: Option<(String, f32, bool)>,
    suppress_click: bool,
    /// Where the mouse is (window x) while a header drag is on.
    drag_x: f32,
    /// The displayed row whose right-click menu was opened: its cells offer no tooltip until the pointer leaves the row,
    /// so a tooltip never covers the menu.
    menu_row: Option<usize>,
    /// The saved order of the columns (all keys); columns that are created later take their place from it.
    order_hint: Vec<String>,
    menu: Option<MenuFn>,
    header_menu: Option<HeaderMenuFn>,
    icons: Option<IconFn>,
    marks: Option<MarkFn>,
}

impl EventEmitter<TableEvent> for StationTable {}

impl StationTable {
    pub fn new(is_fav: FavFn, cx: &mut Context<Self>) -> StationTable {
        StationTable {
            list: ListModel::default(),
            columns: builtin_columns(),
            extra: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            hscroll: ScrollHandle::new(),
            width_hint: Vec::new(),
            find_col: Col::Title,
            find: Find::default(),
            focus: cx.focus_handle(),
            is_fav,
            visible_cols: Vec::new(),
            hidden_extra: Vec::new(),
            feed_cols: None,
            offered: None,
            mixed: false,
            resizing: None,
            reorder: None,
            suppress_click: false,
            drag_x: 0.0,
            menu_row: None,
            order_hint: Vec::new(),
            menu: None,
            header_menu: None,
            icons: None,
            marks: None,
        }
    }

    pub fn set_context_menu(&mut self, f: MenuFn) {
        self.menu = Some(f);
    }

    pub fn set_icon_provider(&mut self, f: IconFn) {
        self.icons = Some(f);
    }

    /// Shown in the title cell only while `icons` has no picture for the row.
    pub fn set_icon_mark(&mut self, f: MarkFn) {
        self.marks = Some(f);
    }

    pub fn set_header_menu(&mut self, f: HeaderMenuFn) {
        self.header_menu = Some(f);
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }
}

#[cfg(test)]
include!("table.tests.rs");
