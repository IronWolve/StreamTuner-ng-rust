//! The Services and Categories panes, the splitter handles between the three panes and the artwork box.

use super::{sidebar, RootView, HANDLE, MARGIN, PANE_HEADER_H};
use crate::controller::ServiceEntry;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_ui::{color, tokens};
use std::ops::Range;

const SERVICE_ROW_H: f32 = 32.0;
const CATEGORY_ROW_H: f32 = 29.0;
/// A pane drag leaves at least this much of the station list.
const STATION_MIN: f32 = 200.0;
const ART_MIN: f32 = 56.0;
const ART_MAX: f32 = 140.0;

/// Fit artwork inside the Services corner box: width within `56..=140` (bounded by the pane), height at most `140`.
fn art_box_size(natural_w: f32, natural_h: f32, pane_w: f32) -> (f32, f32) {
    let max_w = (pane_w - 12.0).max(ART_MIN).min(ART_MAX);
    if !natural_w.is_finite() || !natural_h.is_finite() || natural_w <= 0.0 || natural_h <= 0.0 {
        return (ART_MIN, ART_MIN);
    }
    let scale = if natural_w < ART_MIN && natural_h < ART_MIN {
        (ART_MIN / natural_w).min(ART_MAX / natural_h)
    } else {
        (max_w / natural_w).min(ART_MAX / natural_h).min(1.0)
    };
    let w = (natural_w * scale).clamp(ART_MIN, max_w);
    let h = (natural_h * scale).clamp(16.0, ART_MAX);
    (w, h)
}

impl RootView {
    /// The now-playing artwork: bottom-left of the Services pane, 56 to 140 px wide and at most 140 px tall, hidden when art is off or nothing plays.
    fn art_box(&self, t: &st_ui::Tokens, services_w: f32) -> Option<AnyElement> {
        if !self.show_album_art || self.art_url.is_empty() {
            return None;
        }
        let image = self.icons.art_for(&self.art_url).or_else(|| {
            let src = self.app.controller.view.playing.as_ref().map(|p| p.source.clone())?;
            self.icons.service_image(&src)
        })?;
        let sz = image.size(0);
        let (w, h) = art_box_size(i32::from(sz.width) as f32, i32::from(sz.height) as f32, services_w);
        Some(
            div()
                .absolute()
                .left(px(6.0))
                .bottom(px(6.0))
                .w(px(w))
                .h(px(h))
                .max_h(px(ART_MAX))
                .p(px(1.0))
                .flex()
                .items_center()
                .justify_center()
                .bg(t.panel)
                .border_1()
                .border_color(t.popup_border)
                .rounded(px(6.0))
                .overflow_hidden()
                .child(img(ImageSource::Render(image)).w(px((w - 2.0).max(1.0))).h(px((h - 2.0).max(1.0))).max_h(px(ART_MAX)).object_fit(ObjectFit::Contain))
                .into_any_element(),
        )
    }

    /// A pane's heading; the pane that has the keyboard shows an accent line under it.
    fn pane_header(t: &st_ui::Tokens, text: &str, focused: bool) -> impl IntoElement {
        div().h(px(PANE_HEADER_H)).w_full().px_2().flex().items_center().bg(t.panel2).text_color(t.text).font_weight(FontWeight::BOLD).border_b_2().border_color(if focused { t.focus } else { t.panel2 }).child(text.to_string())
    }

    fn service_row(&self, i: usize, s: &ServiceEntry, selected: bool, t: &st_ui::Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let id = s.id.clone();
        let (id_ctx, id_menu, me) = (s.id.clone(), s.id.clone(), cx.entity());
        div()
            .id(("svc", i))
            .h(px(SERVICE_ROW_H))
            // a long name widens the list, which then scrolls sideways
            .min_w_full()
            .flex_none()
            .px_2()
            .gap_2()
            .flex()
            .items_center()
            .when(selected, |d| d.bg(t.on).text_color(t.on_text))
            .when(!selected, |d| d.text_color(t.text).hover(|h| h.bg(t.panel2)))
            .child(match (self.icons.service_image(&s.id), s.icon.clone()) {
                (Some(i), _) => img(ImageSource::Render(i)).w(px(18.0)).h(px(18.0)).flex_none().object_fit(ObjectFit::Contain).into_any_element(),
                (None, Some(e)) => div().w(px(18.0)).h(px(18.0)).flex_none().flex().items_center().justify_center().child(e).into_any_element(),
                (None, None) => div().w(px(18.0)).h(px(18.0)).flex_none().flex().items_center().justify_center().child(div().size(px(8.0)).rounded_full().bg(t.dim)).into_any_element(),
            })
            .child(div().flex_none().whitespace_nowrap().child(s.title.clone()))
            .when(self.has_field_filters(&s.id), |d| d.child(div().ml_auto().flex_none().text_size(px(11.0)).text_color(if selected { t.on_text } else { t.lit }).child("filtered")))
            .on_click(cx.listener(move |this, _e, _w, cx| {
                this.app.controller.select_service(&id);
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, _e, _w, cx| {
                // a right-click is a service switch, then the menu opens
                this.app.controller.select_service(&id_ctx);
                cx.notify();
            }))
            .context_menu(move |menu, window, cx| sidebar::service_menu(menu, &me, &id_menu, window, cx))
    }

    /// The Services pane, with the now-playing artwork in its corner.
    pub(super) fn services_pane(&self, t: &st_ui::Tokens, window: &Window, cx: &mut Context<Self>) -> Div {
        let window_w: f32 = window.bounds().size.width.into();
        let (services_w, _) = fit_panes(self.services_w, self.categories_w, window_w);
        let v = &self.app.controller.view;
        let services: Vec<AnyElement> = v
            .services
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let sel = v.current_service.as_deref() == Some(s.id.as_str());
                let row = self.service_row(i, s, sel, &t, cx);
                if i == 2 {
                    div().min_w_full().flex_none().flex().flex_col().items_start().child(div().h(px(9.0))).child(row).into_any_element()
                } else {
                    row.into_any_element()
                }
            })
            .collect();
        div()
            .w(px(services_w))
            .flex_none()
            .h_full()
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(t.panel)
            .border_1()
            .border_color(t.panel2)
            .child(Self::pane_header(&t, "Services", self.svc_focus.is_focused(window)))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .child(div()
                            .id("svcs")
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .track_focus(&self.svc_focus)
                            .key_context("PaneList")
                            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, w, cx| this.list_key(0, ev, w, cx)))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _e: &MouseDownEvent, w, cx| w.focus(&this.svc_focus, cx)))
                            .flex()
                            .flex_col()
                            .items_start()
                            .overflow_scroll()
                            .restrict_scroll_to_axis()
                            .track_scroll(&self.svc_scroll)
                            .children(services))
                    .child(div().absolute().top_0().bottom_0().right_0().w(Scrollbar::width()).child(Scrollbar::vertical(&self.svc_scroll).mode(ScrollbarMode::Scrolling)))
                    .child(div().absolute().left_0().right_0().bottom_0().h(Scrollbar::width()).child(Scrollbar::horizontal(&self.svc_scroll).mode(ScrollbarMode::Always))),
            )
            .children(self.art_box(&t, services_w))
    }

    /// The Categories pane. A feed can have hundreds of categories: only the rows in view are built.
    pub(super) fn categories_pane(&self, t: &st_ui::Tokens, window: &Window, cx: &mut Context<Self>) -> Div {
        let window_w: f32 = window.bounds().size.width.into();
        let (_, categories_w) = fit_panes(self.services_w, self.categories_w, window_w);
        let categories = self.category_list(cx);
        div()
            .w(px(categories_w))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(t.panel)
            .border_1()
            .border_color(t.panel2)
            .child(Self::pane_header(&t, "Categories", self.cat_focus.is_focused(window)))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .child(div()
                            .id("cats")
                            .absolute()
                            .top_0()
                            .left_0()
                            .right_0()
                            .bottom_0()
                            .track_focus(&self.cat_focus)
                            .key_context("PaneList")
                            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, w, cx| this.list_key(1, ev, w, cx)))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _e: &MouseDownEvent, w, cx| w.focus(&this.cat_focus, cx)))
                            .flex()
                            .flex_col()
                            .pr(Scrollbar::width())
                            .child(categories))
                    .child(div().absolute().top_0().bottom_0().right_0().w(Scrollbar::width()).child(Scrollbar::vertical(&self.cats_scroll).mode(ScrollbarMode::Always)))
                    .child(div().absolute().left_0().right(Scrollbar::width()).bottom_0().h(Scrollbar::width()).child(Scrollbar::horizontal(&self.cats_scroll).mode(ScrollbarMode::Always))),
            )
    }

    fn category_list(&self, cx: &mut Context<Self>) -> UniformList {
        let v = &self.app.controller.view;
        let widest = self.widest_category.filter(|&i| i < v.categories.len()).or_else(|| v.categories.iter().enumerate().max_by_key(|(_, c)| c.chars().count()).map(|(i, _)| i));
        uniform_list(
            "category-rows",
            if v.categories_loading { 1 } else { v.categories.len() },
            cx.processor(move |this, range: Range<usize>, _window, cx| {
                let t = tokens(cx).clone();
                let v = &this.app.controller.view;
                if v.categories_loading {
                    return vec![div().h(px(CATEGORY_ROW_H)).px_2().flex().items_center().text_color(t.dim).child("Loading\u{2026}").into_any_element()];
                }
                range.filter_map(|i| Self::category_row(v.categories.get(i)?, i, v.current_category.as_deref(), &t, cx)).collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.cats_scroll)
        // as wide as the longest name, so that one scrolls into view
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .with_width_from_item(widest)
        .w_full()
        .flex_1()
        .min_h(px(0.0))
    }

    fn category_row(c: &str, i: usize, current: Option<&str>, t: &st_ui::Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let sel = current == Some(c);
        let name = c.to_string();
        let shown = name.clone();
        Some(
            div()
                .id(("cat", i))
                .h(px(CATEGORY_ROW_H))
                .w_full()
                .px_2()
                .flex()
                .items_center()
                .whitespace_nowrap()
                .when(sel, |d| d.bg(t.on).text_color(t.on_text))
                .when(!sel, |d| d.text_color(t.text).hover(|h| h.bg(t.panel2)))
                .child(shown)
                .on_click(cx.listener(move |this, ev: &ClickEvent, _w, cx| {
                    if ev.click_count() >= 2 {
                        this.app.controller.reload();
                    } else {
                        this.app.controller.select_category(&name);
                    }
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    /// A splitter handle: `which` 0 sizes Services, 1 sizes Categories.
    pub(super) fn handle(which: u8, t: &st_ui::Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let hover = t.scroll_hi;
        div().id(("handle", which as usize)).w(px(HANDLE)).h_full().cursor_col_resize().hover(move |d| d.bg(hover)).on_mouse_down(MouseButton::Left, cx.listener(move |this, _e, _w, _cx| this.dragging = Some(which))).child(grip_marks())
    }

    /// The mouse moved: widen the visualiser or size a pane, or end a drag whose button is no longer held.
    pub(super) fn drag_moved(&mut self, ev: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.dragging.is_none() && !self.viz.read(cx).dragging() {
            return;
        }
        // the button can have been released outside the window, where no release is reported here
        if ev.pressed_button != Some(MouseButton::Left) {
            self.end_drags(window, cx);
            return;
        }
        if self.viz.read(cx).dragging() {
            let x: f32 = ev.position.x.into();
            self.viz.update(cx, |v, cx| {
                v.drag_to(x);
                cx.notify();
            });
        }
        if let Some(which) = self.dragging {
            let x: f32 = ev.position.x.into();
            let total: f32 = window.bounds().size.width.into();
            let (sw, cw) = fit_panes(self.services_w, self.categories_w, total);
            if which == 0 {
                self.services_w = pane_width(x - MARGIN, cw, total);
                self.categories_w = cw;
            } else {
                self.services_w = sw;
                self.categories_w = pane_width(x - MARGIN - sw - HANDLE, sw, total);
            }
            cx.notify();
        }
    }

    /// A pane or visualiser drag is over: save the pane sizes.
    pub(super) fn end_drags(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.dragging.is_none() && !self.viz.read(cx).dragging() {
            return;
        }
        if self.viz.read(cx).dragging() {
            self.viz.update(cx, |v, _| v.end_drag());
        }
        if self.dragging.take().is_some() {
            let total: f32 = window.bounds().size.width.into();
            let rest = (total - 2.0 * MARGIN - 2.0 * HANDLE - self.services_w - self.categories_w).max(0.0);
            let v = serde_json::json!([self.services_w.round() as i64, self.categories_w.round() as i64, rest.round() as i64]);
            let _ = self.app.controller.deps().settings.set("pane_sizes", v);
        }
    }
}

/// Fit the two side panes into `window_w` while keeping `STATION_MIN` pixels for the station list and both handles in view.
fn fit_panes(services_w: f32, categories_w: f32, window_w: f32) -> (f32, f32) {
    let clean = |v: f32| if v.is_finite() { v.clamp(0.0, 2000.0) } else { 0.0 };
    let (s, c) = (clean(services_w), clean(categories_w));
    if !window_w.is_finite() || window_w <= 0.0 {
        return (s, c);
    }
    let budget = (window_w - 2.0 * MARGIN - 2.0 * HANDLE - STATION_MIN).max(0.0);
    let total = s + c;
    if total <= budget {
        return (s, c);
    }
    if budget == 0.0 || total <= 0.0 {
        return (0.0, 0.0);
    }
    let scale = budget / total;
    let s_fit = (s * scale).floor().min(s).min(budget);
    let c_fit = (budget - s_fit).min(c).max(0.0);
    (s_fit, c_fit)
}

/// The width a dragged side pane takes: not so wide that the other pane's handle or the station list leaves the window.
fn pane_width(wanted: f32, other: f32, window: f32) -> f32 {
    wanted.min(window - 2.0 * MARGIN - 2.0 * HANDLE - other - STATION_MIN).clamp(0.0, 2000.0)
}

/// The dotted grip in the middle of a splitter handle: six 2 px dots, one every 3 px.
fn grip_marks() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |bounds, _, window, _| {
            let x = bounds.origin.x + px(1.0);
            let top = bounds.origin.y + (bounds.size.height - px(17.0)) / 2.0;
            for dot in 0..6 {
                window.paint_quad(fill(Bounds { origin: point(x, top + px(dot as f32 * 3.0)), size: size(px(2.0), px(2.0)) }, color([108, 109, 111])));
            }
        },
    )
    .size_full()
}

#[cfg(test)]
include!("sidepanes.tests.rs");
