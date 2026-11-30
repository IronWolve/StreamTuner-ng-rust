//! The player bar: Play, the now-playing line and its menu, the visualiser, mute, volume and Norm.

use super::{station_menu, RootView};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::slider::Slider;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_ui::color;

const PLAYER_H: f32 = 39.0;

impl RootView {
    pub(super) fn playerbar(&self, t: &st_ui::Tokens, cx: &mut Context<Self>) -> Div {
        let v = &self.app.controller.view;
        let playing = v.playing.is_some();
        let bar = div()
            .h(px(PLAYER_H))
            .w_full()
            .px(px(14.0))
            .gap_3()
            .flex()
            .items_center()
            .bg(t.panel2)
            .text_color(t.text)
            .child(Button::new("play").label(if playing { "\u{25a0}" } else { "\u{25b6}" }).tooltip("Play / Stop").w(px(40.0)).when(playing, |b| b.primary()).on_click(cx.listener(|this, _e, _w, cx| this.toggle_play(cx))))
            .child(self.now_playing(cx))
            .when((v.visualization == "vu" || v.visualization == "spectrogram") && playing, |d| d.child(self.viz.clone()))
            .child(div().w(px(1.0)).h_full().my(px(3.0)).mx(px(6.0)).flex_none().bg(color([120, 120, 120])));
        self.volume_controls(bar, cx)
    }

    fn now_playing(&self, cx: &mut Context<Self>) -> AnyElement {
        let v = &self.app.controller.view;
        let np = div()
            .id("now-playing")
            .flex_1()
            .overflow_hidden()
            .whitespace_nowrap()
            .child(v.player_text.clone());
        if v.playing.is_none() {
            return np.into_any_element();
        }
        let me = cx.entity();
        np.when(!self.np_menu, |d| d.tooltip(|window, cx| Tooltip::new("Right-click for track options (favorite, copy, search the web, info, website)").build(window, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|this, _ev: &MouseDownEvent, _w, cx| {
                this.np_menu = true;
                cx.notify();
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _w, cx| {
                if !*hovered && this.np_menu {
                    this.np_menu = false;
                    cx.notify();
                }
            }))
            .context_menu(move |menu, window, cx| {
                let Some(p) = me.read(cx).app.controller.view.playing.clone() else { return menu };
                station_menu::station_menu(menu, station_menu::From::NowPlaying, &me, &p.row, window, cx)
            })
            .into_any_element()
    }

    fn volume_controls(&self, bar: Div, cx: &mut Context<Self>) -> Div {
        let v = &self.app.controller.view;
        bar
            .child({
                let muted = v.muted;
                div()
                    .id("vol-mute")
                    .flex_none()
                    .cursor_pointer()
                    .when(muted, |d| d.font_weight(FontWeight::BOLD).text_color(color([239, 119, 113])))
                    .tooltip(move |window, cx| Tooltip::new(if muted { "Click to un-mute  (Ctrl+M)" } else { "Click to mute  (Ctrl+M)" }).build(window, cx))
                    .child(if muted { "Muted" } else { "Vol" })
                    .on_click(cx.listener(|this, _e, _w, cx| this.set_mute_from_ui(cx)))
            })
            .child(div().w(px(120.0)).flex_none().child(Slider::new(&self.volume)))
            .child(Button::new("norm").label("Norm").tooltip("Normalize loudness \u{2014} even out the volume between stations").when(v.normalize, |b| b.primary()).on_click(cx.listener(|this, _e, _w, cx| {
                let on = !this.app.controller.view.normalize;
                this.app.controller.set_normalize(on);
                cx.notify();
            })))
    }
}
