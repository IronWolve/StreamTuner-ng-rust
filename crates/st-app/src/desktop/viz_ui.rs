//! The two visualisers in the player bar (plan 4.16): the VU meter (150 x 24) and the level history (150 wide by
//! default, widened by dragging its left edge). The arithmetic lives in `st_ui::viz`.

use super::RootView;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_ui::viz::{vu_colour, VuState, HISTORY_COLS, HISTORY_ROWS, TICK_MS};
use std::time::Instant;

pub(crate) const VIZ_W: f32 = 150.0;
const VU_H: f32 = 24.0;
const HIST_H: f32 = 31.0;

fn rgb3(c: [u8; 3]) -> Hsla {
    st_ui::color(c)
}

impl RootView {
    /// One visualiser step, called every window tick; true when something on screen changed.
    pub(crate) fn update_viz(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let now = Instant::now();
        let mode = self.app.controller.view.visualization.clone();
        let playing = self.app.controller.view.playing.is_some();
        let w: f32 = window.bounds().size.width.into();
        if (w - self.win_w).abs() > 0.5 {
            // the widening snaps back on every window resize
            self.win_w = w;
            self.viz_width = VIZ_W;
        }
        if mode == "off" || !playing || self.window_hidden || !window.is_visible() {
            self.viz_last = now;
            let dirty = self.vu != VuState::default() || self.hist.column_count() > 0 || self.hist_img.is_some();
            if dirty {
                self.vu.reset();
                self.hist.reset();
                if let Some(old) = self.hist_img.take() {
                    cx.drop_image(old, Some(window));
                }
            }
            return dirty;
        }
        let scale = now.duration_since(self.viz_last).as_secs_f32() * 1000.0 / TICK_MS;
        self.viz_last = now;
        let (vu_moved, moved) = match self.app.controller.view.levels {
            Some(l) => (self.vu.update([l[0], l[1]], [l[2], l[3]], scale), self.hist.advance(scale, Some(([l[0], l[1]], [l[2], l[3]])))),
            None => (self.vu.idle(scale), self.hist.advance(scale, None)),
        };
        if mode != "spectrogram" {
            // the picture is not shown now; free it so a later switch back cannot show an old one
            let mut freed = false;
            if let Some(old) = self.hist_img.take() {
                cx.drop_image(old, Some(window));
                freed = true;
            }
            // the meter is drawn from `vu` alone, so it needs drawing again only when a bar or a peak moved (the step
            // that reaches rest included); at rest, with the engine silent or the stream stopped, the window stays still
            return vu_moved || freed;
        }
        // a new picture only when the history moved; the step that finishes the fade is the last one that moves,
        // so the black picture it builds is drawn, and the ticks after it build and repaint nothing
        if moved {
            // all 256 columns, stretched to the width of the widget: widening magnifies, the time span stays
            if let Some(img) = st_ui::bgra_image(HISTORY_COLS as u32, HISTORY_ROWS as u32, self.hist.bgra(HISTORY_COLS)) {
                if let Some(old) = self.hist_img.replace(img) {
                    cx.drop_image(old, Some(window));
                }
            }
        }
        moved
    }

    /// The meter: two bars with a gradient that is fixed across the full width and only revealed, plus peak ticks.
    pub(crate) fn vu_element(&self) -> AnyElement {
        let vu = self.vu;
        let paint = canvas(
            |_b, _w, _c| (),
            move |bounds, _, window, _cx| {
                let (x0, y0) = (bounds.origin.x, bounds.origin.y);
                for ch in 0..2usize {
                    let y = y0 + px(ch as f32 * 14.0);
                    let at = |x: f32, w: f32, h: f32| Bounds { origin: point(x0 + px(x), y), size: size(px(w), px(h)) };
                    window.paint_quad(fill(at(0.0, VIZ_W, 10.0), rgb3([22, 24, 27])));
                    let filled = vu.bar_px(ch, VIZ_W).clamp(0, VIZ_W as i32) as f32;
                    // green to amber over the first 65 %, amber to red up to 88 %, red after that
                    for (a, b) in [(0.0, 0.65), (0.65, 0.88), (0.88, 1.0)] {
                        let (sx, ex) = (a * VIZ_W, (b * VIZ_W).min(filled));
                        if ex > sx {
                            let (c0, c1) = (vu_colour(sx / VIZ_W), vu_colour(ex / VIZ_W));
                            let bg = linear_gradient(90.0, linear_color_stop(rgb3(c0), 0.0), linear_color_stop(rgb3(c1), 1.0));
                            window.paint_quad(fill(at(sx, ex - sx, 10.0), bg));
                        }
                    }
                    if let Some(p) = vu.peak_px(ch, VIZ_W) {
                        window.paint_quad(fill(at(p as f32, 2.0, 10.0), rgb3([240, 240, 240])));
                    }
                }
            },
        )
        .w(px(VIZ_W))
        .h(px(VU_H));
        div().id("vu").w(px(VIZ_W)).h(px(VU_H)).flex_none().tooltip(|window, cx| Tooltip::new("Audio level  (L / R)").build(window, cx)).child(paint).into_any_element()
    }

    /// The heat map, with a 6 px zone on its left edge that widens it when dragged.
    pub(crate) fn history_element(&self, cx: &mut Context<Self>) -> AnyElement {
        let width = self.viz_width;
        let picture = self.hist_img.clone().map(|i| img(ImageSource::Render(i)).w(px(width)).h(px(HIST_H)).object_fit(ObjectFit::Fill));
        div()
            .id("history")
            .relative()
            .w(px(width))
            .h(px(HIST_H))
            .flex_none()
            .bg(rgb3([0, 0, 0]))
            .tooltip(|window, cx| Tooltip::new("Level history \u{2014} drag the left edge to widen it").build(window, cx))
            .children(picture)
            .child(div().id("history-grip").absolute().left_0().top_0().h_full().w(px(6.0)).cursor_col_resize().on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, _w, cx| {
                    let x: f32 = ev.position.x.into();
                    this.viz_drag = Some(x + this.viz_width - 3.0);
                    cx.stop_propagation();
                }),
            ))
            .into_any_element()
    }

    /// Dragging the left edge: `width = clamp(right edge - pointer, 150, max(150, min(45 % of the window, 640)))`.
    pub(crate) fn drag_viz(&mut self, x: f32) {
        if let Some(right) = self.viz_drag {
            let max = VIZ_W.max((self.win_w * 0.45).min(640.0));
            self.viz_width = (right - x).clamp(VIZ_W, max);
        }
    }
}
