//! The toolbar: Reload, Add station, Favorite, the search box and its scope.

use super::{RootView, Scope};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::Disableable as _;
use gpui_kit::prelude::*;
use gpui_kit::*;

const TOOLBAR_H: f32 = 44.0;

/// What the star on the Favorite button was last drawn with.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct FavoriteStar {
    filled: bool,
    ink: [u8; 3],
    alpha: u8,
    pixels: u32,
}

impl RootView {
    pub(super) fn toolbar(&mut self, t: &st_ui::Tokens, window: &mut Window, cx: &mut Context<Self>) -> Div {
        div()
            .h(px(TOOLBAR_H))
            .w_full()
            .px(px(5.0))
            .gap(px(6.0))
            .flex()
            .items_center()
            .bg(t.panel2)
            .child(Button::new("reload").label("Reload").on_click(cx.listener(|this, _e, _w, cx| {
                this.app.controller.reload();
                cx.notify();
            })))
            .child(Button::new("addstation").label("Add station\u{2026}").disabled(self.app.controller.batch_pending).on_click(cx.listener(|this, _e, w, cx| this.add_station_dialog(w, cx))))
            .child(self.favorite_button(t, window, cx))
            .child(div().text_color(t.text).child(" Search: "))
            .child(div().flex_1().key_context("TextField").child(Input::new(&self.search).cleanable(true)))
            .child(self.scope_button(cx))
            .when(self.search_scope != Scope::Loaded, |d| d.child(Button::new("dosearch").label("Search").primary().on_click(cx.listener(|this, _e, _w, cx| this.run_search(cx)))))
    }

    fn favorite_button(&mut self, t: &st_ui::Tokens, window: &mut Window, cx: &mut Context<Self>) -> Button {
        // asked once: the button needs both whether a row is selected and whether it is a favorite
        let selected = self.table.read(cx).selected_row();
        let fav_state = selected.as_ref().is_some_and(|r| self.app.controller.is_favorite(&r.url));
        // The button stays a normal button. Only the star changes: an outline until the station is a favourite, then a filled gold star.
        let disabled = selected.is_none();
        let text_rgb = self.themes.iter().find(|th| th.id == self.theme_id).map(|th| th.text).unwrap_or([0, 0, 0]);
        let (ink, alpha) = if fav_state { (st_ui::menuicons::favourite_gold(t.dark), 255) } else { (text_rgb, if disabled { 80 } else { 190 }) };
        let ratio = window.scale_factor();
        let key = FavoriteStar { filled: fav_state, ink, alpha, pixels: ((16.0 * ratio).round() as u32).max(1) };
        if self.favorite_star.as_ref().is_none_or(|(old, _)| *old != key) {
            let star = st_ui::wallpaper::to_render_image(st_ui::menuicons::favourite_star(fav_state, ink, alpha, ratio));
            if let Some((_, old)) = self.favorite_star.replace((key, star)) {
                cx.drop_image(old, Some(window));
            }
        }
        let star = self.favorite_star.as_ref().unwrap().1.clone();
        Button::new("fav")
            .accessibility_label("Favorite")
            .disabled(disabled)
            .toggled(fav_state)
            .on_click(cx.listener(|this, _e, _w, cx| {
                if let Some(r) = this.table.read(cx).selected_row() {
                    this.toggle_favorite_row(&r, cx);
                    cx.notify();
                }
            }))
            .child(div().flex().items_center().gap(px(6.0)).child(img(ImageSource::Render(star)).w(px(16.0)).h(px(16.0)).flex_none().object_fit(ObjectFit::Contain)).child("Favorite"))
    }

    fn scope_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let scope_label = match self.search_scope {
            Scope::Loaded => "Loaded list",
            Scope::ThisSource => "This source",
            Scope::AllSources => "All sources",
        };
        let (me, cur) = (cx.entity(), self.search_scope);
        Button::new("scope").label(format!("{scope_label} \u{25be}")).tooltip("Where to search \u{2014} Loaded list: filter what is shown. This source: this feed's own search. All sources: every feed that can search (Ctrl+Shift+F)").dropdown_menu(move |menu: PopupMenu, _w, _cx| {
            let mut menu = menu;
            for (label, sc) in [("Loaded list", Scope::Loaded), ("This source", Scope::ThisSource), ("All sources", Scope::AllSources)] {
                let me = me.clone();
                menu = menu.item(PopupMenuItem::new(label).checked(cur == sc).on_click(move |_e, window, cx| me.update(cx, |t, cx| t.set_scope(sc, window, cx))));
            }
            menu
        })
    }
}
