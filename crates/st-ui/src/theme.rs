//! Theme tokens for the views and their conversion to the UI kit's theme (plan 9.7): our palette is the source of
//! truth and is pushed into the kit; `panel2` has no kit equivalent and maps to the secondary/muted surfaces.

use gpui_kit::component::{Theme as KitTheme, ThemeMode};
use gpui_kit::*;
use st_theme::{Rgb, Theme};

/// The resolved colours the views paint with (one global).
#[derive(Debug, Clone)]
pub struct Tokens {
    pub id: String,
    pub dark: bool,
    pub bg: Hsla,
    pub panel: Hsla,
    /// Always-opaque panel colour so floating popovers, menus, tooltips and the tray card stay solid over wallpapers.
    pub panel_solid: Hsla,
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
    /// Secondary text (hints, notices): quieter than `text`, never below 4.5:1 on the window or a panel.
    pub dim: Hsla,
    /// The text of a control that is switched off.
    pub disabled: Hsla,
    /// A web link on the window.
    pub link: Hsla,
    /// The outline of a field or a checkbox.
    pub control_border: Hsla,
    /// The outline of what has the keyboard.
    pub focus: Hsla,
    /// Behind a hovered or pressed button, whose label stays in `text`.
    pub hover: Hsla,
    /// Translucent highlight behind selected text or an active list/table item whose text stays in `text`.
    pub selection: Hsla,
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

const BLACK: Rgb = [0, 0, 0];
const WHITE: Rgb = [255, 255, 255];

fn luminance(c: Rgb) -> f64 {
    let channel = |v: u8| {
        let v = f64::from(v) / 255.0;
        if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * channel(c[0]) + 0.7152 * channel(c[1]) + 0.0722 * channel(c[2])
}

/// The contrast ratio of two colours, 1 to 21.
fn ratio(a: Rgb, b: Rgb) -> f64 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// The weakest contrast of `c` against any of the surfaces.
fn worst(c: Rgb, on: &[Rgb]) -> f64 {
    on.iter().map(|s| ratio(c, *s)).fold(f64::INFINITY, f64::min)
}

/// Text on the selection colour of a colour palette: the theme's own where it reads, else black or white.
fn selection_text(on: Rgb, text: Rgb) -> Rgb {
    if ratio(text, on) >= 4.5 {
        text
    } else if ratio(BLACK, on) >= ratio(WHITE, on) {
        BLACK
    } else {
        WHITE
    }
}

/// Secondary text: the text pulled toward the background, but never below 4.5:1 on the window or panel colour.
fn muted_text(text: Rgb, bg: Rgb, panel: Rgb) -> Rgb {
    (12..=20).map(|step| mix(bg, text, step as f32 / 20.0)).find(|c| worst(*c, &[bg, panel]) >= 4.5).unwrap_or(text)
}

/// `from`, moved toward `to` only as far as it takes to reach `floor` on every surface; black or white where even `to`
/// falls short.
fn readable(from: Rgb, to: Rgb, on: &[Rgb], floor: f64) -> Rgb {
    (0..=20)
        .map(|step| mix(from, to, step as f32 / 20.0))
        .find(|c| worst(*c, on) >= floor)
        .unwrap_or_else(|| if worst(BLACK, on) >= worst(WHITE, on) { BLACK } else { WHITE })
}

/// Behind a hovered button, whose label keeps the text colour: the selection colour where the label reads on it as well
/// as on the button itself, else a surface between the two, else one a shade further from the text.
fn hover_fill(text: Rgb, surface: Rgb, on: Rgb) -> Rgb {
    let floor = ratio(text, surface).min(4.5);
    if let Some(c) = [1.0, 0.75, 0.5, 0.35, 0.2].into_iter().map(|k| mix(surface, on, k)).find(|c| *c != surface && ratio(text, *c) >= floor) {
        return c;
    }
    let away = if luminance(text) > luminance(surface) { BLACK } else { WHITE };
    let c = mix(surface, away, 0.2);
    if c != surface { c } else { mix(surface, text, 0.1) }
}

/// A translucent selection highlight painted behind `text` (on `bg` in text fields and `panel` in lists/tables).
/// Picks the strongest alpha from `[0.35, 0.28, 0.22, 0.16]` that keeps `text` readable and stays visibly distinct
/// from both surfaces; falls back to shifting away from `text` when `on` pushes the surface too close to `text`.
fn selection_fill(bg: Rgb, panel: Rgb, on: Rgb, text: Rgb) -> (Rgb, f32) {
    let floor_bg = ratio(text, bg).min(4.5);
    let floor_panel = ratio(text, panel).min(4.5);
    for a in [0.35f32, 0.28, 0.22, 0.16] {
        let cb = mix(bg, on, a);
        let cp = mix(panel, on, a);
        if cb != bg && cp != panel && ratio(text, cb) >= floor_bg && ratio(text, cp) >= floor_panel {
            return (on, a);
        }
    }
    let away = if luminance(text) > luminance(bg) { BLACK } else { WHITE };
    for a in [0.28f32, 0.22, 0.16] {
        let cb = mix(bg, away, a);
        let cp = mix(panel, away, a);
        if cb != bg && cp != panel && ratio(text, cb) >= floor_bg && ratio(text, cp) >= floor_panel {
            return (away, a);
        }
    }
    (on, 0.16)
}

/// The text drawn on a theme's selection colour. The colour palettes give way to black or white where their own does
/// not read; the other themes and the user's are shown as written.
fn on_text_of(t: &Theme) -> [u8; 4] {
    let own = st_theme::colors::parse_color(&t.on_text).unwrap_or([255, 255, 255, 255]);
    if !(t.builtin && t.group.is_some()) {
        return own;
    }
    let [r, g, b] = selection_text(t.on, [own[0], own[1], own[2]]);
    [r, g, b, 255]
}

impl Tokens {
    pub fn from_theme(t: &Theme, wallpaper: bool) -> Tokens {
        let a = if wallpaper { 0.80 } else { 1.0 };
        let on_text = on_text_of(t);
        let surfaces = [t.bg, t.panel];
        let lit = t.lit();
        let (sel_rgb, sel_a) = selection_fill(t.bg, t.panel, t.on, t.text);
        Tokens {
            id: t.id.clone(),
            dark: t.dark,
            bg: color(t.bg),
            panel: with_alpha(color(t.panel), a),
            panel_solid: color(t.panel),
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
            dim: color(muted_text(t.text, t.bg, t.panel)),
            disabled: color(mix(t.panel, t.text, 0.6)),
            link: color(readable(lit, t.text, &[t.bg], 4.5)),
            control_border: color(readable(t.panel2, t.text, &surfaces, 3.0)),
            focus: color(readable(lit, t.text, &[t.panel], 3.0)),
            hover: color(hover_fill(t.text, t.panel2, t.on)),
            selection: with_alpha(color(sel_rgb), sel_a),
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
    // the kit draws caret, fields and some surfaces by light or dark mode; changing the mode loads that mode's own
    // colours, so it has to be done before ours are written
    KitTheme::update(cx, |k| k.mode = if tokens.dark { ThemeMode::Dark } else { ThemeMode::Light });
    KitTheme::update(cx, |k| {
        let c = &mut k.colors;
        c.caret = tk.text.into();
        c.link = tk.link.into();
        c.link_hover = tk.link.into();
        c.link_active = tk.link.into();
        c.background = tk.bg.into();
        c.foreground = tk.text.into();
        c.border = tk.border.into();
        c.input = tk.control_border.into();
        c.popover = tk.panel_solid.into();
        c.popover_foreground = tk.text.into();
        c.muted = tk.panel2.into();
        // the kit draws switched-off menu items and placeholders in this one
        c.muted_foreground = tk.disabled.into();
        c.secondary = tk.panel2.into();
        c.secondary_foreground = tk.text.into();
        c.secondary_hover = tk.panel.into();
        c.secondary_active = tk.hover.into();
        c.primary = tk.lit.into();
        c.primary_foreground = tk.lit_text.into();
        c.primary_hover = tk.lit.into();
        c.primary_active = tk.lit.into();
        c.accent = tk.on.into();
        c.accent_foreground = tk.on_text.into();
        c.selection = tk.selection.into();
        c.list = tk.panel.into();
        c.list_active = tk.selection.into();
        c.list_hover = tk.hover.into();
        c.table = tk.panel.into();
        c.table_head = tk.panel2.into();
        c.table_head_foreground = tk.text.into();
        c.table_active = tk.selection.into();
        c.table_hover = tk.hover.into();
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
        c.button_hover = tk.hover.into();
        c.button_active = tk.hover.into();
        c.button_foreground = tk.text.into();
        c.button_primary = tk.lit.into();
        c.button_primary_hover = tk.lit.into();
        c.button_primary_active = tk.lit.into();
        c.button_primary_foreground = tk.lit_text.into();
        c.ring = tk.focus.into();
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
