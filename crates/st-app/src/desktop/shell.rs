//! The main window put together: the menu bar, the toolbar, the player bar, the three panes and the status bar.

use super::{keys, RootView, MARGIN};
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_ui::tokens;

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.win_bounds = window.bounds();
        self.drawn = Some(self.last_rev);
        let t = tokens(cx).clone();
        let menubar = self.menubar(&t, cx);
        let toolbar = self.toolbar(&t, window, cx);
        let playerbar = self.playerbar(&t, cx);
        let services = self.services_pane(&t, window, cx);
        let categories = self.categories_pane(&t, window, cx);
        let stations = self.station_pane(&t, cx);
        let panes = div().flex_1().w_full().flex().flex_row().child(services).child(Self::handle(0, &t, cx)).child(categories).child(Self::handle(1, &t, cx)).child(stations);
        let status = self.status_bar(&t);
        let root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.text)
            .text_size(px(self.font_px))
            .key_context("Root")
            .track_focus(&self.focus)
            .on_mouse_move(cx.listener(Self::drag_moved))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _e, window, cx| this.end_drags(window, cx)))
            // mouse Back and Forward: only while this window is in front and no menu is open, and a list never sees them
            .capture_any_mouse_down(cx.listener(|this, ev: &MouseDownEvent, window, cx| this.side_button(&ev.button, true, window, cx)))
            .capture_any_mouse_up(cx.listener(|this, ev: &MouseUpEvent, window, cx| this.side_button(&ev.button, false, window, cx)));
        keys::moving(keys::commands(root, cx), cx)
            .child(menubar)
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .relative()
                    .overflow_hidden()
                    .children(self.wallpaper_layer())
                    .child(div().size_full().px(px(MARGIN)).pt(px(MARGIN)).flex().flex_col().gap(px(MARGIN)).child(toolbar).child(playerbar).child(panes)),
            )
            .child(status)
    }
}
