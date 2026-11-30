//! The Fields box (right-click a feed, Fields...): the fields that feed offers, each with a tick to show it as a column
//! and a filter that suits its kind. Filters belong to the feed and last for the session; they narrow the stations
//! loaded so far, and combine with each other and with the quick filter box.

use super::dialogwin::{self, buttons, Builder, Parts, Reuse};
use super::options::list_max;
use super::prefs::feed_is_on_screen;
use super::RootView;
use gpui_kit::component::button::Button;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::Disableable as _;
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_core::compat::thousands;
use st_ui::table::{builtin_columns, builtin_kind, col_from_key, col_key, extra_kind, parse_day, Col, FieldFilter, FieldKind};
use st_ui::tokens;

/// Tracks the currently open Fields dialog and the newest generation per feed so a replaced dialog
/// cannot race via deferred `on_release` and overwrite a newer dialog's filters.
#[derive(Default)]
struct FieldsTracker {
    active: Option<(String, WeakEntity<FieldsView>, u64)>,
    next_gen: u64,
    latest_by_cid: std::collections::HashMap<String, u64>,
}

impl Global for FieldsTracker {}

fn generation_allows(my_gen: u64, latest_for_cid: Option<u64>) -> bool {
    my_gen == 0 || latest_for_cid.is_none_or(|latest| latest == my_gen)
}

fn reuse_for_cid(open_cid: Option<&str>, target_cid: &str) -> Reuse {
    if open_cid == Some(target_cid) {
        Reuse::Focus
    } else {
        Reuse::Replace
    }
}

fn normalize_pick(value: &str) -> String {
    value.trim().to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FieldValidity {
    Empty,
    Active,
    /// Number range where one bound is valid and the other is unparseable.
    PartialInvalid,
    Invalid,
}

fn check_field_inputs(kind: FieldKind, raw: &[&str]) -> FieldValidity {
    match kind {
        FieldKind::Text => {
            if raw.first().is_some_and(|s| !s.trim().is_empty()) {
                FieldValidity::Active
            } else {
                FieldValidity::Empty
            }
        }
        FieldKind::Number => {
            let mut valid = false;
            let mut invalid = false;
            for s in raw {
                if !s.trim().is_empty() {
                    if parse_number(s).is_some() {
                        valid = true;
                    } else {
                        invalid = true;
                    }
                }
            }
            match (valid, invalid) {
                (true, false) => FieldValidity::Active,
                (true, true) => FieldValidity::PartialInvalid,
                (false, true) => FieldValidity::Invalid,
                (false, false) => FieldValidity::Empty,
            }
        }
        FieldKind::Date => match raw.first().copied().unwrap_or("").trim() {
            "" => FieldValidity::Empty,
            s if parse_day(s).is_some() => FieldValidity::Active,
            _ => FieldValidity::Invalid,
        },
    }
}

fn field_filter_summary(total: usize, shown: usize, active: usize, invalid: usize) -> String {
    let base = if active == 0 {
        format!("{} loaded stations \u{2014} no field filters set", thousands(total as u64))
    } else {
        format!("Showing {} of {} loaded stations", thousands(shown as u64), thousands(total as u64))
    };
    match invalid {
        0 => base,
        1 => format!("{base} (1 invalid filter ignored)"),
        n => format!("{base} ({n} invalid filters ignored)"),
    }
}

/// One field of the feed: its column key, label, kind and the inputs of its filter.
struct Field {
    key: String,
    label: String,
    kind: FieldKind,
    /// Text and date: one input. Number: the lower and the upper bound.
    inputs: Vec<Entity<InputState>>,
    /// A value chosen from the list of values: it matches exactly for as long as the text still equals it.
    picked: Option<String>,
}

pub struct FieldsView {
    root: Entity<RootView>,
    cid: String,
    fields: Vec<Field>,
    scroll: ScrollHandle,
    /// False while the box is being built: the values put into the inputs then are not edits.
    pub(crate) live: bool,
    filter_revision: u64,
    /// Typed filters not yet handed to the window.
    unsent: bool,
    /// Monotonic token distinguishing this instance from an older replaced dialog for the same feed.
    generation: u64,
}

fn number_text(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 { format!("{}", n as i64) } else { format!("{n}") }
}

fn parse_number(s: &str) -> Option<f64> {
    let s = s.trim().replace(',', "");
    if s.is_empty() { None } else { s.parse().ok().filter(|n: &f64| n.is_finite()) }
}

impl FieldsView {
    /// Built while the root view is being updated, so everything it needs comes in as arguments (it must not read the root).
    fn new_with_gen(root: Entity<RootView>, cid: String, offered: Vec<String>, extras: Vec<st_core::ExtraColumn>, saved: Vec<(String, FieldFilter)>, generation: u64, window: &mut Window, cx: &mut Context<Self>) -> FieldsView {
        // the built-in fields this feed offers, then the ones it adds
        let mut defs: Vec<(String, String, FieldKind)> = builtin_columns().into_iter().filter(|c| c.col != Col::Url && (c.col == Col::Title || offered.contains(&col_key(&c.col)))).map(|c| (col_key(&c.col), c.label.clone(), builtin_kind(&c.col))).collect();
        for e in extras {
            defs.push((format!("x:{}", e.key), e.label, extra_kind(e.kind)));
        }
        let mut fields = Vec::new();
        for (key, label, kind) in defs {
            let saved_filter = saved.iter().find(|(k, _)| *k == key).map(|(_, f)| f.clone());
            let slots = if kind == FieldKind::Number { 2 } else { 1 };
            let mut inputs = Vec::new();
            for slot in 0..slots {
                let hint = match (kind, slot) {
                    (FieldKind::Text, _) => "contains\u{2026}",
                    (FieldKind::Number, 0) => "from",
                    (FieldKind::Number, _) => "to",
                    (FieldKind::Date, _) => "since YYYY-MM-DD",
                };
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
                let initial = match (&saved_filter, slot) {
                    (Some(FieldFilter::Text { text, .. }), _) => text.clone(),
                    (Some(FieldFilter::Range { min, .. }), 0) => min.map(number_text).unwrap_or_default(),
                    (Some(FieldFilter::Range { max, .. }), _) => max.map(number_text).unwrap_or_default(),
                    (Some(FieldFilter::Since(day)), _) => day.clone(),
                    (None, _) => String::new(),
                };
                if !initial.is_empty() {
                    input.update(cx, |i, cx| i.set_value(initial, window, cx));
                }
                cx.subscribe(&input, |this, _i, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.schedule_push(cx);
                    }
                })
                .detach();
                inputs.push(input);
            }
            let picked = match &saved_filter {
                Some(FieldFilter::Text { text, exact: true }) => Some(normalize_pick(text)),
                _ => None,
            };
            fields.push(Field { key, label, kind, inputs, picked });
        }
        // the ticks, values and counts here come from the table, which holds the feed on screen: when the main window
        // moves to another feed this box no longer describes it, so it closes (the filters typed so far are kept)
        cx.observe_in(&root, window, |this, root, window, cx| {
            if !feed_is_on_screen(&this.cid, root.read(cx).app.controller.view.current_service.as_deref()) {
                window.remove_window();
            }
        })
        .detach();
        // the counts of a long list arrive after the filters are typed: draw them when the table has them
        let table = root.read(cx).table.clone();
        cx.observe(&table, |_, _, cx| cx.notify()).detach();
        let weak = cx.weak_entity();
        dialogwin::register_replace_flusher(
            window.window_handle().window_id(),
            Box::new(move |cx| {
                let _ = weak.update(cx, |this, cx| this.flush(cx));
            }),
            cx,
        );
        // closing the box within the typing pause keeps what was typed
        cx.on_release(|this, cx| {
            if this.generation != 0 && cx.has_global::<FieldsTracker>() {
                let tracker = cx.global_mut::<FieldsTracker>();
                if tracker.active.as_ref().is_some_and(|(_, _, g)| *g == this.generation) {
                    tracker.active = None;
                }
            }
            this.flush(cx);
        })
        .detach();
        FieldsView { root, cid, fields, scroll: ScrollHandle::new(), live: false, filter_revision: 0, unsent: false, generation }
    }

    /// The filters the inputs hold now (empty ones left out).
    fn collect(&self, cx: &App) -> Vec<(String, FieldFilter)> {
        let mut out = Vec::new();
        for f in &self.fields {
            let text = |i: usize| f.inputs[i].read(cx).value().trim().to_string();
            let filter = match f.kind {
                FieldKind::Text => {
                    let t = text(0);
                    FieldFilter::Text { exact: f.picked.as_deref() == Some(t.as_str()), text: t }
                }
                FieldKind::Number => FieldFilter::Range { min: parse_number(&text(0)), max: parse_number(&text(1)) },
                FieldKind::Date => FieldFilter::Since(text(0)),
            };
            if !filter.is_empty() {
                out.push((f.key.clone(), filter));
            }
        }
        out
    }

    fn schedule_push(&mut self, cx: &mut Context<Self>) {
        self.unsent = self.live;
        self.filter_revision += 1;
        let revision = self.filter_revision;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(160)).await;
            let _ = this.update(cx, |this, cx| {
                if this.filter_revision == revision {
                    this.push(cx);
                }
            });
        }).detach();
    }

    fn is_current(&self, cx: &App) -> bool {
        let latest = cx.try_global::<FieldsTracker>().and_then(|t| t.latest_by_cid.get(&self.cid).copied());
        generation_allows(self.generation, latest)
    }

    /// Hand the current filters to the window; the table narrows at once.
    fn push(&mut self, cx: &mut Context<Self>) {
        self.filter_revision += 1;
        if !self.live {
            return;
        }
        self.send(cx);
        cx.notify();
    }

    fn send(&mut self, cx: &mut App) {
        self.unsent = false;
        if !self.is_current(cx) {
            return;
        }
        let filters = self.collect(cx);
        let cid = self.cid.clone();
        self.root.update(cx, |r, cx| r.set_field_filters(&cid, filters, cx));
    }

    fn flush(&mut self, cx: &mut App) {
        if self.unsent {
            self.send(cx);
        }
    }

    fn pick(&mut self, i: usize, value: String, window: &mut Window, cx: &mut Context<Self>) {
        let value = normalize_pick(&value);
        self.fields[i].picked = Some(value.clone());
        self.fields[i].inputs[0].update(cx, |inp, cx| inp.set_value(value, window, cx));
        self.push(cx);
    }

    pub(crate) fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for f in &mut self.fields {
            f.picked = None;
            for input in &f.inputs {
                input.update(cx, |inp, cx| inp.set_value("", window, cx));
            }
        }
        self.push(cx);
    }
}

impl Render for FieldsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx).clone();
        let (choices, (shown, total)) = {
            let r = self.root.read(cx);
            let table = r.table.read(cx);
            (table.column_choices(), table.counts())
        };
        let me = cx.entity();
        let mut active = 0usize;
        let mut invalid = 0usize;
        let mut rows: Vec<AnyElement> = Vec::with_capacity(self.fields.len());
        for (i, f) in self.fields.iter().enumerate() {
            let raw_vals: Vec<SharedString> = f.inputs.iter().map(|inp| inp.read(cx).value()).collect();
            let raw_refs: Vec<&str> = raw_vals.iter().map(SharedString::as_str).collect();
            let validity = check_field_inputs(f.kind, &raw_refs);
            if matches!(validity, FieldValidity::Active | FieldValidity::PartialInvalid) {
                active += 1;
            }
            if matches!(validity, FieldValidity::Invalid | FieldValidity::PartialInvalid) {
                invalid += 1;
            }
            let is_shown = f.key == "title" || choices.iter().find(|(k, _, _)| *k == f.key).is_some_and(|(_, _, s)| *s);
            let key = f.key.clone();
            let empty = f.key != "title" && total > 0 && !self.root.read(cx).table.read(cx).field_has_data(&f.key);
            let label = if empty { format!("{}  \u{b7} none here", f.label) } else { f.label.clone() };
            let tick = Checkbox::new(SharedString::from(format!("fld-show-{i}")))
                .label(label)
                .checked(is_shown)
                .disabled(f.key == "title")
                .on_click(cx.listener(move |this, _on: &bool, _w, cx| {
                    let (k, cid) = (key.clone(), this.cid.clone());
                    this.root.update(cx, |r, cx| r.toggle_column_for(&cid, &k, cx));
                    cx.notify();
                }));
            let controls = match f.kind {
                FieldKind::Text => {
                    let (root, me, col) = (self.root.clone(), me.clone(), col_from_key(&f.key));
                    let values = Button::new(SharedString::from(format!("fld-vals-{i}"))).label("Values").dropdown_menu(move |menu: PopupMenu, w, cx| {
                        let counts = col.as_ref().map(|c| root.read(cx).table.read(cx).value_counts(c, 80)).unwrap_or_default();
                        let mut menu = menu.scrollable(true).max_h(px(list_max(w)));
                        if counts.is_empty() {
                            menu = menu.item(PopupMenuItem::new("No values loaded yet").disabled(true));
                        }
                        for (value, n) in counts {
                            let (me, v) = (me.clone(), value.clone());
                            menu = menu.item(PopupMenuItem::new(format!("{value}  ({})", thousands(n as u64))).on_click(move |_e, w, cx| {
                                let v = v.clone();
                                me.update(cx, |this, cx| this.pick(i, v, w, cx));
                            }));
                        }
                        menu
                    });
                    div().flex_1().flex().flex_row().items_center().gap_2().child(div().flex_1().child(Input::new(&f.inputs[0]))).child(values).into_any_element()
                }
                FieldKind::Number => div()
                    .flex_1()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(120.0)).child(Input::new(&f.inputs[0])))
                    .child(div().text_color(t.dim).child("to"))
                    .child(div().w(px(120.0)).child(Input::new(&f.inputs[1])))
                    .when(matches!(validity, FieldValidity::Invalid | FieldValidity::PartialInvalid), |d| {
                        d.child(div().text_color(t.dim).text_size(px(12.0)).child("enter a number"))
                    })
                    .into_any_element(),
                FieldKind::Date => div()
                    .flex_1()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(200.0)).child(Input::new(&f.inputs[0])))
                    .when(validity == FieldValidity::Invalid, |d| {
                        d.child(div().text_color(t.dim).text_size(px(12.0)).child("use YYYY-MM-DD"))
                    })
                    .into_any_element(),
            };
            let tick = div().id(SharedString::from(format!("fld-tick-{i}"))).w(px(230.0)).flex_none().child(tick).when(empty, |d| d.tooltip(|window, cx| Tooltip::new("This list has no values for this field yet").build(window, cx)));
            rows.push(div().flex().flex_row().items_center().gap_3().child(tick).child(controls).into_any_element());
        }
        let summary = field_filter_summary(total, shown, active, invalid);
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().flex_none().text_color(t.dim).child("Tick a field to show it as a column. Type in a field to narrow the list; filters combine, and apply to the stations loaded so far."))
            .child(div().flex_none().font_weight(FontWeight::BOLD).child(summary))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .relative()
                    .child(div().id("fields-scroll").size_full().overflow_y_scroll().track_scroll(&self.scroll).pr_4().flex().flex_col().gap_2().children(rows))
                    .child(div().absolute().top_0().bottom_0().right_0().w(Scrollbar::width()).child(Scrollbar::vertical(&self.scroll).mode(ScrollbarMode::Always))),
            )
    }
}

impl RootView {
    /// The Fields window of the feed on screen (right-clicking a feed switches to it first).
    pub(crate) fn fields_dialog(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(cid) = self.app.controller.view.current_service.clone() else { return };
        let meta = self.app.controller.deps().host.meta(&cid);
        let title = meta.as_ref().map(|m| m.title.clone()).unwrap_or_default();
        let extras = self.feed_extras();
        let offered: Vec<String> = self.field_choices(cx).into_iter().map(|(k, _, _)| k).collect();
        let open_cid = cx
            .try_global::<FieldsTracker>()
            .and_then(|t| t.active.as_ref())
            .filter(|(_, weak, _)| weak.upgrade().is_some())
            .map(|(c, _, _)| c.as_str());
        let reuse = reuse_for_cid(open_cid, &cid);
        let me = cx.entity();
        let root = me.clone();
        let mut spec = self.dialog_spec("fields", format!("Fields \u{2014} {title}"), (780.0, 640.0), (560.0, 360.0));
        spec.scroll = false;
        spec.reuse = reuse;
        dialogwin::open(cx, spec, move |window, cx| -> Builder {
            let previous = cx.try_global::<FieldsTracker>().and_then(|t| t.active.as_ref().map(|(_, w, _)| w.clone()));
            if let Some(prev) = previous {
                let _ = prev.update(cx, |v, cx| v.flush(cx));
            }
            let saved = me.read(cx).field_filters.get(&cid).cloned().unwrap_or_default();
            let generation = {
                let tracker = cx.default_global::<FieldsTracker>();
                tracker.next_gen += 1;
                let generation = tracker.next_gen;
                tracker.latest_by_cid.insert(cid.clone(), generation);
                generation
            };
            let cid_track = cid.clone();
            let view = cx.new(|cx| FieldsView::new_with_gen(me, cid, offered, extras, saved, generation, window, cx));
            cx.default_global::<FieldsTracker>().active = Some((cid_track, view.downgrade(), generation));
            let ready = view.clone();
            window.defer(cx, move |_w, cx| ready.update(cx, |v, _| v.live = true));
            Box::new(move |_w, _cx| {
                let clear = view.clone();
                let (fit, reset) = (root.clone(), root.clone());
                Parts {
                    body: view.clone().into_any_element(),
                    footer: Some(buttons(vec![
                        // these act on the main window's table, which holds the feed this box describes
                        Button::new("fld-fit").label("Fit to contents").on_click(move |_, window, cx| fit.update(cx, |r, cx| r.fit_columns(window, cx))).into_any_element(),
                        Button::new("fld-reset").label("Reset").tooltip("Back to this feed\u{2019}s default fields, widths and order").on_click(move |_, _w, cx| reset.update(cx, |r, cx| r.reset_columns(cx))).into_any_element(),
                        Button::new("fld-clear").label("Clear filters").on_click(move |_, window, cx| clear.update(cx, |v, cx| v.clear(window, cx))).into_any_element(),
                        Button::new("fld-close").label("Close").on_click(|_, window, _| window.remove_window()).into_any_element(),
                    ])),
                }
            })
        });
    }

    /// Set the Fields-box filters of a feed; they show at once when that feed is on screen.
    pub(crate) fn set_field_filters(&mut self, cid: &str, filters: Vec<(String, FieldFilter)>, cx: &mut Context<Self>) {
        if filters.is_empty() {
            self.field_filters.remove(cid);
        } else {
            self.field_filters.insert(cid.to_string(), filters);
        }
        if self.app.controller.view.current_service.as_deref() == Some(cid) {
            self.apply_field_filters(cx);
        }
        cx.notify();
    }

    /// The filters of the feed on screen changed: the table takes them and the status line says what they leave.
    pub(crate) fn apply_field_filters(&mut self, cx: &mut Context<Self>) {
        self.give_field_filters(cx);
        self.report_matches(cx);
    }

    /// Give the table the filters of the feed on screen. On a switch of feeds it still holds the old feed's rows, so the
    /// counts are said only once the new ones are there.
    pub(crate) fn give_field_filters(&mut self, cx: &mut Context<Self>) {
        let active: Vec<(Col, FieldFilter)> = self
            .app
            .controller
            .view
            .current_service
            .as_deref()
            .and_then(|c| self.field_filters.get(c))
            .map(|v| v.iter().filter_map(|(k, f)| col_from_key(k).map(|c| (c, f.clone()))).collect())
            .unwrap_or_default();
        let any = !active.is_empty();
        self.table.update(cx, |t, cx| t.set_field_filters(active, cx));
        if any {
            self.match_report = Some(super::MatchReport::Fields);
        } else if self.match_report == Some(super::MatchReport::Fields) {
            self.match_report = None;
        }
    }

    pub(crate) fn has_field_filters(&self, cid: &str) -> bool {
        self.field_filters.get(cid).is_some_and(|f| !f.is_empty())
    }
}

#[cfg(test)]
include!("fields.tests.rs");
