//! Theme tokens for the views and their conversion to the UI kit's theme (plan 9.7): our palette is the source of
//! truth and is pushed into the kit; `panel2` has no kit equivalent and maps to the secondary/muted surfaces.

use gpui_kit::component::Theme as KitTheme;
use gpui_kit::*;
use st_theme::{Rgb, Theme};

/// The resolved colours the views paint with (one global).
#[derive(Debug, Clone)]
pub struct Tokens {
    pub id: String,
    pub dark: bool,
    pub bg: Hsla,
    pub panel: Hsla,
    pub panel2: Hsla,
    pub text: Hsla,
    pub on: Hsla,
    pub on_text: Hsla,
    pub accent: Hsla,
    pub lit: Hsla,
    pub lit_text: Hsla,
    pub groove: Hsla,
    pub scroll: Hsla,
    pub scroll_hi: Hsla,
    pub border: Hsla,
    pub popup_border: Hsla,
    pub grid: Hsla,
    pub dim: Hsla,
    pub wallpaper: bool,
}

impl Global for Tokens {}

/// The font family the kit had before this app first set one, kept so that clearing the font setting can put it back.
struct InitialFont(SharedString);

impl Global for InitialFont {}

/// The family the kit should draw with: the configured one, or the kit's own when none is configured.
fn family_to_use<'a>(configured: Option<&'a str>, initial: &'a str) -> &'a str {
    configured.filter(|f| !f.is_empty()).unwrap_or(initial)
}

pub fn color(c: Rgb) -> Hsla {
    rgb(((c[0] as u32) << 16) | ((c[1] as u32) << 8) | c[2] as u32).into()
}

fn with_alpha(mut c: Hsla, a: f32) -> Hsla {
    c.a = a;
    c
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [0, 1, 2].map(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t).round() as u8)
}

impl Tokens {
    pub fn from_theme(t: &Theme, wallpaper: bool) -> Tokens {
        let a = if wallpaper { 0.80 } else { 1.0 };
        let on_text = st_theme::colors::parse_color(&t.on_text).unwrap_or([255, 255, 255, 255]);
        let lit = t.lit();
        Tokens {
            id: t.id.clone(),
            dark: t.dark,
            bg: color(t.bg),
            panel: with_alpha(color(t.panel), a),
            panel2: with_alpha(color(t.panel2), a),
            text: color(t.text),
            on: color(t.on),
            on_text: rgba(((on_text[0] as u32) << 24) | ((on_text[1] as u32) << 16) | ((on_text[2] as u32) << 8) | on_text[3] as u32).into(),
            accent: color(t.accent),
            lit: color(lit),
            lit_text: if Theme::contrast(lit) == "black" { rgb(0x000000).into() } else { rgb(0xffffff).into() },
            groove: color(t.groove),
            scroll: color(t.scroll),
            scroll_hi: color(t.scroll_hi),
            border: color(t.panel2),
            popup_border: color([120, 120, 120]),
            grid: color(mix(t.panel, t.bg, 0.5)),
            dim: color(mix(t.text, t.bg, 0.45)),
            wallpaper,
        }
    }
}

/// Install the tokens and push the palette into the kit's theme.
pub fn apply(t: &Theme, wallpaper: bool, font_family: Option<&str>, font_px: f32, cx: &mut App) {
    // the first call comes before any configured family reaches the kit, so this is the kit's own default
    if cx.try_global::<InitialFont>().is_none() {
        let initial = KitTheme::global(cx).font_family.clone();
        cx.set_global(InitialFont(initial));
    }
    let initial = cx.global::<InitialFont>().0.clone();
    let tokens = Tokens::from_theme(t, wallpaper);
    let tk = tokens.clone();
    KitTheme::update(cx, |k| {
        let c = &mut k.colors;
        c.background = tk.bg.into();
        c.foreground = tk.text.into();
        c.border = tk.border.into();
        c.input = tk.border.into();
        c.popover = tk.panel.into();
        c.popover_foreground = tk.text.into();
        c.muted = tk.panel2.into();
        c.muted_foreground = tk.dim.into();
        c.secondary = tk.panel2.into();
        c.secondary_foreground = tk.text.into();
        c.secondary_hover = tk.panel.into();
        c.secondary_active = tk.on.into();
        c.primary = tk.lit.into();
        c.primary_foreground = tk.lit_text.into();
        c.primary_hover = tk.lit.into();
        c.primary_active = tk.lit.into();
        c.accent = tk.on.into();
        c.accent_foreground = tk.on_text.into();
        c.selection = tk.on.into();
        c.list = tk.panel.into();
        c.list_active = tk.on.into();
        c.list_hover = tk.on.into();
        c.table = tk.panel.into();
        c.table_head = tk.panel2.into();
        c.table_head_foreground = tk.text.into();
        c.table_active = tk.on.into();
        c.table_hover = tk.on.into();
        c.table_row_border = tk.grid.into();
        c.slider_bar = tk.lit.into();
        c.slider_thumb = tk.lit.into();
        c.scrollbar = tk.bg.into();
        c.scrollbar_thumb = tk.scroll.into();
        c.scrollbar_thumb_hover = tk.scroll_hi.into();
        c.title_bar = tk.panel2.into();
        c.status_bar = tk.panel.into();
        c.sidebar = tk.panel.into();
        c.sidebar_foreground = tk.text.into();
        c.button = tk.panel2.into();
        c.button_hover = tk.on.into();
        c.button_active = tk.on.into();
        c.button_foreground = tk.text.into();
        c.button_primary = tk.lit.into();
        c.button_primary_hover = tk.lit.into();
        c.button_primary_active = tk.lit.into();
        c.button_primary_foreground = tk.lit_text.into();
        c.ring = tk.lit.into();
        c.tab = tk.panel.into();
        c.tab_active = tk.panel.into();
        c.tab_bar = tk.panel.into();
        c.tab_bar_segmented = tk.panel2.into();
        c.tab_foreground = tk.dim.into();
        c.tab_active_foreground = tk.text.into();
        // None (nothing configured) restores the kit's family, so a font picked earlier does not outlive "System default"
        k.font_family = family_to_use(font_family, &initial).to_string().into();
        k.font_size = px(font_px);
    });
    cx.set_global(tokens);
}

pub fn tokens(cx: &App) -> &Tokens {
    cx.global::<Tokens>()
}

#[cfg(test)]
include!("theme.tests.rs");
