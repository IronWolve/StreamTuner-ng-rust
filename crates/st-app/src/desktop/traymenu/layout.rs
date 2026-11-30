//! The look of the tray menus, their open windows, text fitting and where a popup goes.

use super::*;

pub(super) struct Header {
    pub(super) lines: Vec<String>,
    pub(super) subtitle: String,
    pub(super) info: String,
    pub(super) height: f32,
}

pub(super) fn rgb_of(c: Hsla) -> [u8; 3] {
    let c: Rgba = c.into();
    [(c.r * 255.0).round() as u8, (c.g * 255.0).round() as u8, (c.b * 255.0).round() as u8]
}

pub(super) fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    [0, 1, 2].map(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t).round() as u8)
}

/// How the menus look and where their picks go; the same for the main menu and its submenu.
#[derive(Clone)]
pub(crate) struct Look {
    pub t: Tokens,
    pub family: String,
    pub font_px: f32,
    pub ratio: f32,
    pub queue: Queue,
    /// The screen that was clicked, where the system says which; else the one the click's point lies on.
    pub screen: Option<DisplayId>,
}

/// The windows of one open tray menu, so that they can close together.
#[derive(Default)]
pub(crate) struct Session {
    pub(super) windows: RefCell<Vec<AnyWindowHandle>>,
}

impl Session {
    pub(super) fn add(&self, h: AnyWindowHandle) {
        self.windows.borrow_mut().push(h);
    }

    pub(crate) fn is_open(&self, cx: &App) -> bool {
        let owned = self.windows.borrow();
        cx.windows().iter().any(|live| owned.iter().any(|h| live.window_id() == h.window_id()))
    }

    pub(crate) fn close_all(&self, cx: &mut App) {
        let all: Vec<AnyWindowHandle> = self.windows.borrow_mut().drain(..).collect();
        for h in all {
            let _ = h.update(cx, |_, window, _| window.remove_window());
        }
    }
}

fn font_for(window: &Window, look: &Look) -> Font {
    let mut font = window.text_style().font();
    if !look.family.is_empty() {
        font.family = SharedString::from(look.family.clone());
    }
    font
}

pub(super) fn text_width(window: &Window, look: &Look, text: &str, size: f32) -> f32 {
    let font = font_for(window, look);
    let run = TextRun { len: text.len(), font, color: black(), background_color: None, underline: None, strikethrough: None };
    f32::from(window.text_system().shape_line(SharedString::from(text.to_string()), px(size), &[run], None).width)
}

fn fit_ellipsis(window: &Window, look: &Look, text: &str, width: f32, size: f32) -> String {
    let ell = "\u{2026}";
    if text_width(window, look, text, size) <= width {
        return text.to_string();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let s: String = chars.iter().collect();
        if text_width(window, look, &format!("{s}{ell}"), size) <= width {
            return format!("{s}{ell}");
        }
    }
    ell.to_string()
}

/// At most `max_lines` lines, broken on words. The last line ends in … when something did not fit.
pub(super) fn wrap_lines(window: &Window, look: &Look, text: &str, width: f32, size: f32, max_lines: usize) -> Vec<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut i = 0;
    while i < words.len() && lines.len() < max_lines {
        let last = lines.len() + 1 == max_lines;
        let mut cur = words[i].to_string();
        i += 1;
        while i < words.len() {
            let trial = format!("{cur} {}", words[i]);
            if text_width(window, look, &trial, size) <= width {
                cur = trial;
                i += 1;
            } else {
                break;
            }
        }
        if last && i < words.len() {
            cur = fit_ellipsis(window, look, &cur, width, size);
            i = words.len();
        } else if text_width(window, look, &cur, size) > width {
            cur = fit_ellipsis(window, look, &cur, width, size);
        }
        lines.push(cur);
    }
    lines
}

pub(super) fn sizes(look: &Look) -> (f32, f32) {
    let row_px = (look.font_px - 1.0).clamp(12.0, 20.0);
    (row_px + 1.0, row_px)
}

pub(super) fn header_height(lines: usize, subtitle: bool, info: bool, title_px: f32, row_px: f32) -> f32 {
    if lines == 0 && !subtitle && !info {
        return 0.0;
    }
    let mut h = 2.0 + lines as f32 * (title_px + 6.0);
    if subtitle {
        h += 6.0 + row_px + 4.0;
    }
    if info {
        h += 2.0 + row_px + 4.0;
    }
    h + 8.0
}

/// Where a popup of this size goes for a click at `anchor` on a screen whose usable area is `area`: below and right of
/// the click, flipped to the other side where it would leave the area, and never outside it. A popup taller or wider
/// than the area is cut to it.
pub(super) fn fit_popup(anchor: Point<Pixels>, want: Size<Pixels>, area: Bounds<Pixels>) -> Bounds<Pixels> {
    let size = size(want.width.min(area.size.width), want.height.min(area.size.height));
    let (right, bottom) = (area.origin.x + area.size.width, area.origin.y + area.size.height);
    let (mut x, mut y) = (anchor.x, anchor.y);
    if x + size.width > right {
        x = anchor.x - size.width;
    }
    if y + size.height > bottom {
        y = anchor.y - size.height;
    }
    // a click on the task bar is outside the usable area
    let origin = point(x.min(right - size.width).max(area.origin.x), y.min(bottom - size.height).max(area.origin.y));
    Bounds { origin, size }
}

/// `fit_popup` on the screen that was clicked.
pub(super) fn place(anchor: Point<Pixels>, size: Size<Pixels>, screen: Option<DisplayId>, cx: &App) -> Bounds<Pixels> {
    let all = cx.displays();
    let found = screen
        .and_then(|id| all.iter().find(|d| d.id() == id).cloned())
        .or_else(|| all.iter().find(|d| d.bounds().contains(&anchor)).cloned())
        .or_else(|| cx.primary_display());
    match found {
        Some(d) => fit_popup(anchor, size, d.visible_bounds()),
        None => Bounds { origin: anchor, size },
    }
}
