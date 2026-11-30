//! The station pane (the notice row with Back, Retry and Cancel over the table) and the status bar.

use super::{RootView, PANE_HEADER_H};
use gpui_kit::component::button::Button;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::Sizable as _;
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_ui::color;

const STATUS_H: f32 = 22.0;

impl RootView {
    pub(super) fn station_pane(&self, t: &st_ui::Tokens, cx: &mut Context<Self>) -> Div {
        div()
            .flex_1()
            .min_w(px(0.0))
            .overflow_hidden()
            .h_full()
            .flex()
            .flex_col()
            .child(self.notice_row(t, cx))
            // drawn from a saved paint until the table itself is notified (see `tick` and `toggle_favorite_row`)
            .child(div().flex_1().child(self.table.clone().cached(StyleRefinement::default().size_full())))
    }

    fn notice_row(&self, t: &st_ui::Tokens, cx: &mut Context<Self>) -> Div {
        let v = &self.app.controller.view;
        let tip = v.notice_tip.clone();
        // one line, always the same height: a long message is cut and shown in full as the tooltip, so nothing
        // below it moves when a load fails or finishes
        let notice = div().id("notice").flex_1().min_w(px(0.0)).overflow_hidden().whitespace_nowrap().text_ellipsis().text_color(t.dim).child(v.notice.clone());
        let tip = if tip.is_empty() { v.notice.clone() } else { tip };
        let notice = if tip.is_empty() { notice } else { notice.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx)) };
        div()
            .h(px(PANE_HEADER_H))
            .flex_none()
            .overflow_hidden()
            .w_full()
            .px_2()
            .flex()
            .items_center()
            .gap_2()
            .bg(t.panel2)
            .text_color(t.text)
            .child(notice)
            .when(v.in_search, |d| d.child(Button::new("back").label("Back to category").small().on_click(cx.listener(|this, _e, _w, cx| {
                this.empty_search_box(_w, cx);
                this.app.controller.back_to_category();
                cx.notify();
            }))))
            .when(v.can_retry, |d| d.child(Button::new("retry").label("Retry").small().on_click(cx.listener(|this, _e, _w, cx| {
                this.app.controller.retry();
                cx.notify();
            }))))
            .when(v.can_cancel || v.reload_all, |d| d.child(Button::new("cancel").label(if v.can_cancel { "Cancel loading" } else { "Cancel reload all" }).small().on_click(cx.listener(|this, _e, _w, cx| {
                this.app.controller.cancel_loading();
                cx.notify();
            }))))
    }

    pub(super) fn status_bar(&self, t: &st_ui::Tokens) -> Div {
        let v = &self.app.controller.view;
        let playing = v.playing.is_some();
        div()
            .h(px(STATUS_H))
            .w_full()
            .px_2()
            .flex()
            .items_center()
            .gap_4()
            .bg(t.panel)
            .text_color(if v.status.error { color([205, 50, 45]) } else { t.text })
            .child(div().flex_1().overflow_hidden().whitespace_nowrap().child(v.status.text.clone()))
            .child({
                let label = div().id("stream-label").text_color(t.dim).whitespace_nowrap().child(if playing { v.stream_info.clone() } else if v.no_engine.is_some() { "\u{26a0} no audio engine".to_string() } else { String::new() });
                // the reason the engine is missing is the label's tooltip
                match v.no_engine.clone().filter(|_| !playing) {
                    Some(why) => label.tooltip(move |window, cx| Tooltip::new(if why.is_empty() { "libmpv not found".to_string() } else { why.clone() }).build(window, cx)).into_any_element(),
                    None => label.into_any_element(),
                }
            })
    }
}
