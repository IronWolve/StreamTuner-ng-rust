//! The tray menu drawn by the app, because a desktop menu cannot follow the theme. It is the card from the owner's
//! picture: a rounded panel, a wrapping header (the song, the station and the stream, or "Not playing"), then the
//! transport row, mute, Favorites, Show and Quit. While a station plays, Stop stays highlighted and "Favorite this
//! station" is offered. While it is stopped, the transport row is Play or "Play last station", and a muted stream
//! says Unmute in red. A second popup lists the first 25 favourites. A popup stays on the usable area of the screen
//! that was clicked and scrolls when it is taller than that. It closes when it and its sibling lose the focus, on
//! Escape and after a pick. `--tray-menu-demo` holds both cards open so a capture can show them together.

use super::integration::{self, clip60, FavoriteEntry, Queue, UiEvent};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_core::identity::APP_NAME;
use st_ui::menuicons::{ink, menu_icon, submenu_arrow, MenuIcon};
use st_ui::wallpaper::to_render_image;
use st_ui::{color, Tokens};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// The card, measured from the picture: 396 px wide, 12 px corners.
const CARD_W: f32 = 396.0;
const PAD_X: f32 = 14.0;
const PAD_Y: f32 = 12.0;
const BORDER_W: f32 = 1.0;
const RADIUS: f32 = 12.0;
const ITEM_H: f32 = 36.0;
/// A separator is a 1 px line with 8 px of air on each side.
const SEP_H: f32 = 17.0;
const ICON: f32 = 16.0;
const ROW_L: f32 = 8.0;
const ICON_GAP: f32 = 12.0;
const FAVORITES_SHOWN: usize = 25;
const TITLE_LINES: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Text,
    Blue,
    Red,
}

#[derive(Clone)]
enum Action {
    Disabled,
    Event(UiEvent),
    Favorites,
}

#[derive(Clone)]
enum Row {
    Sep,
    Item { icon: Option<MenuIcon>, text: String, action: Action, tone: Tone, lit: bool },
}

fn item(icon: Option<MenuIcon>, text: &str, action: Action, tone: Tone, lit: bool) -> Row {
    Row::Item { icon, text: text.to_string(), action, tone, lit }
}

/// What the card is showing. The header strings are already composed.
#[derive(Clone)]
pub(crate) struct TrayFacts {
    pub playing: bool,
    pub title: String,
    pub subtitle: String,
    pub info: String,
    pub can_resume: bool,
    pub is_favorite: bool,
    pub muted: bool,
}

/// `(title, subtitle, info)` for the header. A station that has not announced a song uses its name as the title.
pub(crate) fn compose_header(playing: bool, song: &str, station: &str, service: &str, bitrate: u32, codec: &str) -> (String, String, String) {
    if !playing {
        return ("Not playing".into(), "Pick a station to start".into(), String::new());
    }
    let codec = codec_label(codec);
    let br = if bitrate > 0 { format!("{bitrate}k") } else { String::new() };
    let quality = [br, codec].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
    if !song.is_empty() {
        let info = [quality.as_str(), service].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" \u{b7} ");
        (song.to_string(), station.to_string(), info)
    } else {
        (if station.is_empty() { "Playing".into() } else { station.to_string() }, service.to_string(), quality)
    }
}

/// `audio/mpeg` and `mp3` both read as MP3. Anything else is the codec in capitals, without an `audio/` prefix.
fn codec_label(raw: &str) -> String {
    let t = raw.trim();
    let t = t.strip_prefix("audio/").or_else(|| t.strip_prefix("AUDIO/")).unwrap_or(t).trim();
    if t.is_empty() {
        return String::new();
    }
    t.to_ascii_lowercase().replace("mpeg", "mp3").to_ascii_uppercase()
}

fn show_label() -> String {
    format!("Show {APP_NAME}")
}

/// The rows under the header. Playing offers Stop (held highlighted) and Favorite this station. Stopped offers Play
/// or Play last station, and no favourite row.
fn main_rows(facts: &TrayFacts) -> Vec<Row> {
    let transport = if facts.playing {
        item(Some(MenuIcon::Stop), "Stop", Action::Event(UiEvent::Stop), Tone::Text, true)
    } else if facts.can_resume {
        item(Some(MenuIcon::Play), "Play last station", Action::Event(UiEvent::Play), Tone::Text, false)
    } else {
        item(Some(MenuIcon::Play), "Play", Action::Event(UiEvent::Play), Tone::Text, false)
    };
    let mute = if facts.muted {
        item(Some(MenuIcon::Muted), "Unmute", Action::Event(UiEvent::ToggleMute), Tone::Red, false)
    } else {
        item(Some(MenuIcon::Speaker), "Mute", Action::Event(UiEvent::ToggleMute), Tone::Text, false)
    };
    let mut rows = vec![transport, mute, Row::Sep];
    if facts.playing {
        let label = if facts.is_favorite { "Remove favorite" } else { "Favorite this station" };
        rows.push(item(Some(MenuIcon::Favorite), label, Action::Event(UiEvent::FavoritePlaying), Tone::Text, false));
    }
    rows.push(item(Some(MenuIcon::Stars), "Favorites", Action::Favorites, Tone::Text, false));
    rows.push(Row::Sep);
    rows.push(item(Some(MenuIcon::Window), &show_label(), Action::Event(UiEvent::ShowWindow), Tone::Blue, false));
    rows.push(Row::Sep);
    rows.push(item(Some(MenuIcon::Quit), "Quit", Action::Event(UiEvent::Quit), Tone::Text, false));
    rows
}

/// The Favorites submenu: the first 25 titles, a question mark for a blank one, or one disabled row.
fn favorite_rows(titles: &[FavoriteEntry]) -> Vec<Row> {
    if titles.is_empty() {
        return vec![item(None, "(none yet)", Action::Disabled, Tone::Text, false)];
    }
    titles
        .iter()
        .take(FAVORITES_SHOWN)
        .map(|favorite| item(None, &if favorite.title.is_empty() { "?".to_string() } else { clip60(&favorite.title) }, Action::Event(UiEvent::Favorite(favorite.url.clone())), Tone::Text, false))
        .collect()
}

fn row_h(row: &Row) -> f32 {
    if matches!(row, Row::Sep) { SEP_H } else { ITEM_H }
}

fn rows_h(rows: &[Row]) -> f32 {
    rows.iter().map(row_h).sum()
}

struct Header {
    lines: Vec<String>,
    subtitle: String,
    info: String,
    height: f32,
}

fn rgb_of(c: Hsla) -> [u8; 3] {
    let c: Rgba = c.into();
    [(c.r * 255.0).round() as u8, (c.g * 255.0).round() as u8, (c.b * 255.0).round() as u8]
}

fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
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
    windows: RefCell<Vec<AnyWindowHandle>>,
}

impl Session {
    fn add(&self, h: AnyWindowHandle) {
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

fn text_width(window: &Window, look: &Look, text: &str, size: f32) -> f32 {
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
fn wrap_lines(window: &Window, look: &Look, text: &str, width: f32, size: f32, max_lines: usize) -> Vec<String> {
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

fn sizes(look: &Look) -> (f32, f32) {
    let row_px = (look.font_px - 1.0).clamp(12.0, 20.0);
    (row_px + 1.0, row_px)
}

fn header_height(lines: usize, subtitle: bool, info: bool, title_px: f32, row_px: f32) -> f32 {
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
fn fit_popup(anchor: Point<Pixels>, want: Size<Pixels>, area: Bounds<Pixels>) -> Bounds<Pixels> {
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
fn place(anchor: Point<Pixels>, size: Size<Pixels>, screen: Option<DisplayId>, cx: &App) -> Bounds<Pixels> {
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

pub(crate) struct TrayMenu {
    rows: Vec<Row>,
    icons: Vec<Option<Arc<RenderImage>>>,
    arrow: Option<Arc<RenderImage>>,
    look: Look,
    item_w: f32,
    window_w: f32,
    has_icons: bool,
    session: Rc<Session>,
    focus: FocusHandle,
    favs: Vec<FavoriteEntry>,
    origin: Point<Pixels>,
    sub: Option<AnyWindowHandle>,
    header: Header,
    scroll: ScrollHandle,
    /// The screen is too small for the rows: they scroll.
    scrolls: bool,
    /// A demo card stays up when another card takes the focus, so both states can be captured together.
    hold: bool,
    edge: Hsla,
    muted_color: Hsla,
    wash: Hsla,
    blue: Hsla,
    red: Hsla,
    title_px: f32,
    row_px: f32,
}

impl TrayMenu {
    fn new(rows: Vec<Row>, favs: Vec<FavoriteEntry>, item_w: f32, window_w: f32, header: Header, origin: Point<Pixels>, look: Look, session: Rc<Session>, hold: bool, cx: &mut Context<Self>) -> TrayMenu {
        let (panel, text) = (rgb_of(look.t.panel), rgb_of(look.t.text));
        let (title_px, row_px) = sizes(&look);
        let icons = rows
            .iter()
            .map(|r| match r {
                Row::Item { icon: Some(i), .. } => Some(to_render_image(menu_icon(*i, ink(*i, panel, text), look.ratio))),
                _ => None,
            })
            .collect();
        let dim = mix(panel, text, 0.63);
        let blue = ink(MenuIcon::Window, panel, text);
        let red = ink(MenuIcon::Stop, panel, text);
        let has_icons = rows.iter().any(|r| matches!(r, Row::Item { icon: Some(_), .. }));
        TrayMenu {
            rows,
            icons,
            arrow: Some(to_render_image(submenu_arrow(dim, look.ratio))),
            look,
            item_w,
            window_w,
            has_icons,
            session,
            focus: cx.focus_handle(),
            favs,
            origin,
            sub: None,
            header,
            scroll: ScrollHandle::new(),
            scrolls: false,
            hold,
            edge: color(mix(panel, text, 0.14)),
            muted_color: color(mix(panel, text, 150.0 / 255.0)),
            wash: color(mix(panel, blue, 0.18)),
            blue: color(blue),
            red: color(red),
            title_px,
            row_px,
        }
    }

    fn close_all(&mut self, cx: &mut Context<Self>) {
        let session = self.session.clone();
        cx.defer(move |cx| session.close_all(cx));
    }

    fn close_sub(&mut self, cx: &mut Context<Self>) {
        if let Some(h) = self.sub.take() {
            self.session.windows.borrow_mut().retain(|w| *w != h);
            let _ = h.update(cx, |_, window, _| window.remove_window());
        }
    }

    fn open_sub(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.sub.is_some() {
            return;
        }
        let rows = favorite_rows(&self.favs);
        let row_px = sizes(&self.look).1;
        let item_w = submenu_width(&rows, window, &self.look, row_px);
        let window_w = item_w + 2.0 * PAD_X + 2.0 * BORDER_W;
        let height = 2.0 * BORDER_W + 2.0 * PAD_Y + rows_h(&rows);
        let size = size(px(window_w), px(height));
        let top = BORDER_W + PAD_Y + self.header.height + self.rows[..row].iter().map(row_h).sum::<f32>();
        let want = point(self.origin.x + px(self.window_w - 1.0), self.origin.y + px(top));
        let mut at = place(want, size, self.look.screen, cx);
        // no room on the right: it goes to the left of the card
        if at.origin.x < want.x {
            at.origin.x = self.origin.x - at.size.width + px(1.0);
        }
        let header = Header { lines: Vec::new(), subtitle: String::new(), info: String::new(), height: 0.0 };
        let (look, session, hold) = (self.look.clone(), self.session.clone(), self.hold);
        let scrolls = at.size.height < size.height;
        let handle = open_popup(at, self.look.screen, cx, move |cx2| cx2.new(|cx| TrayMenu { scrolls, ..TrayMenu::new(rows, Vec::new(), item_w, window_w, header, at.origin, look, session, hold, cx) }));
        if let Some(h) = handle {
            self.sub = Some(h);
            self.session.add(h);
        }
        cx.notify();
    }

    fn activate(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Row::Item { action, .. } = self.rows[i].clone() else { return };
        match action {
            Action::Disabled => {}
            Action::Favorites => self.open_sub(i, window, cx),
            Action::Event(ev) => {
                self.look.queue.lock().unwrap().push(ev);
                self.close_all(cx);
            }
        }
    }

    /// Focus left this window: when it has not gone to the other window of the menu a moment later, close the menu.
    fn on_activation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.hold || window.is_window_active() {
            return;
        }
        let session = self.session.clone();
        cx.spawn(async move |_this, cx| {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            let handles: Vec<AnyWindowHandle> = session.windows.borrow().clone();
            let any_active = handles.iter().any(|h| cx.update(|cx| h.update(cx, |_, w, _| w.is_window_active()).unwrap_or(false)));
            if !any_active {
                cx.update(|cx| session.close_all(cx));
            }
        })
        .detach();
    }
}

fn submenu_width(rows: &[Row], window: &Window, look: &Look, row_px: f32) -> f32 {
    let widest = rows.iter().filter_map(|r| if let Row::Item { text, .. } = r { Some(text_width(window, look, text, row_px)) } else { None }).fold(0.0_f32, f32::max);
    let left = if rows.iter().any(|r| matches!(r, Row::Item { icon: Some(_), .. })) { ROW_L + ICON + ICON_GAP } else { 14.0 };
    let right = if rows.iter().any(|r| matches!(r, Row::Item { action: Action::Favorites, .. })) { 36.0 } else { 22.0 };
    (left + widest.ceil() + right).max(160.0)
}

/// Open one borderless popup above the other windows. The window behind the rounded corners is clear.
fn open_popup(bounds: Bounds<Pixels>, screen: Option<DisplayId>, cx: &mut App, build: impl FnOnce(&mut App) -> Entity<TrayMenu> + 'static) -> Option<AnyWindowHandle> {
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: screen,
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..WindowOptions::default()
    };
    let handle = cx
        .open_window(opts, |window, cx| {
            let view = build(cx);
            let focus = view.read(cx).focus.clone();
            view.update(cx, |_, cx| {
                cx.observe_window_activation(window, |this, window, cx| this.on_activation(window, cx)).detach();
            });
            window.focus(&focus, cx);
            view
        })
        .ok()?;
    Some(handle.into())
}

fn build_header(window: &Window, look: &Look, facts: &TrayFacts) -> (Header, f32) {
    let (title_px, row_px) = sizes(look);
    let item_w = CARD_W - 2.0 * BORDER_W - 2.0 * PAD_X;
    let title_w = item_w - ROW_L - 12.0;
    let mut lines = wrap_lines(window, look, &facts.title, title_w, title_px, TITLE_LINES);
    if lines.is_empty() && !facts.title.is_empty() {
        lines.push(facts.title.clone());
    }
    let subtitle = facts.subtitle.trim();
    let info = facts.info.trim();
    let height = header_height(lines.len(), !subtitle.is_empty(), !info.is_empty(), title_px, row_px);
    let header = Header { lines, subtitle: subtitle.to_string(), info: info.to_string(), height };
    (header, item_w)
}

/// Open the tray card at a click (logical screen position). `hold` keeps it up when it loses the focus (the demo).
pub(crate) fn open_main(window: &mut Window, cx: &mut App, facts: &TrayFacts, favorites: &[FavoriteEntry], look: Look, anchor: Point<Pixels>, hold: bool) -> Rc<Session> {
    let rows = main_rows(facts);
    let (header, item_w) = build_header(window, &look, facts);
    let window_w = CARD_W;
    let height = 2.0 * BORDER_W + 2.0 * PAD_Y + header.height + rows_h(&rows);
    let size = size(px(window_w), px(height));
    let at = place(anchor, size, look.screen, cx);
    let session = Rc::new(Session::default());
    let (favs, s2, screen) = (favorites.to_vec(), session.clone(), look.screen);
    let scrolls = at.size.height < size.height;
    if let Some(h) = open_popup(at, screen, cx, move |cx2| cx2.new(|cx| TrayMenu { scrolls, ..TrayMenu::new(rows, favs, item_w, window_w, header, at.origin, look, s2, hold, cx) })) {
        session.add(h);
    }
    session
}

impl Render for TrayMenu {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.look.t.clone();
        let mut children: Vec<AnyElement> = Vec::new();
        if self.header.height > 0.0 {
            let title_lh = self.title_px + 6.0;
            let meta_lh = self.row_px + 4.0;
            let mut lines: Vec<AnyElement> = self
                .header
                .lines
                .iter()
                .map(|line| div().h(px(title_lh)).text_size(px(self.title_px)).font_weight(FontWeight::SEMIBOLD).whitespace_nowrap().child(line.clone()).into_any_element())
                .collect();
            if !self.header.subtitle.is_empty() {
                lines.push(div().mt(px(6.0)).h(px(meta_lh)).text_size(px(self.row_px)).text_color(self.muted_color).whitespace_nowrap().child(self.header.subtitle.clone()).into_any_element());
            }
            if !self.header.info.is_empty() {
                lines.push(div().mt(px(2.0)).h(px(meta_lh)).text_size(px(self.row_px)).text_color(self.muted_color).whitespace_nowrap().child(self.header.info.clone()).into_any_element());
            }
            children.push(div().w(px(self.item_w)).h(px(self.header.height)).flex_none().flex().flex_col().pl(px(ROW_L)).pr(px(12.0)).pt(px(2.0)).children(lines).into_any_element());
        }
        let (edge, wash, blue, red) = (self.edge, self.wash, self.blue, self.red);
        let row_px = self.row_px;
        for (i, row) in self.rows.iter().enumerate() {
            children.push(match row {
                Row::Sep => div().h(px(SEP_H)).w(px(self.item_w)).flex_none().px(px(8.0)).flex().items_center().child(div().h(px(1.0)).w_full().bg(edge)).into_any_element(),
                Row::Item { text, action, tone, lit, .. } => {
                    let enabled = !matches!(action, Action::Disabled);
                    let is_fav = matches!(action, Action::Favorites);
                    let open = is_fav && self.sub.is_some();
                    let tone_color = match tone {
                        Tone::Blue => Some(blue),
                        Tone::Red => Some(red),
                        Tone::Text => None,
                    };
                    div()
                        .id(("tray-row", i))
                        .h(px(ITEM_H))
                        .w(px(self.item_w))
                        .flex_none()
                        .relative()
                        .flex()
                        .flex_row()
                        .items_center()
                        .pl(px(ROW_L))
                        .rounded(px(8.0))
                        .text_size(px(row_px))
                        .when(*lit, |d| d.bg(wash))
                        .when(tone_color.is_some(), |d| d.text_color(tone_color.unwrap()))
                        .when(enabled, |d| d.hover(|h| h.bg(t.on).text_color(t.on_text)))
                        .when(open, |d| d.bg(t.on).text_color(t.on_text))
                        .child(match self.icons[i].clone() {
                            Some(img) => gpui_kit::img(ImageSource::Render(img)).w(px(ICON)).h(px(ICON)).flex_none().into_any_element(),
                            None => div().w(px(if self.has_icons { 0.0 } else { 6.0 })).flex_none().into_any_element(),
                        })
                        .child(div().ml(px(if self.icons[i].is_some() { ICON_GAP } else { 0.0 })).whitespace_nowrap().child(text.clone()))
                        .when(is_fav, |d| {
                            d.child(div().absolute().right(px(10.0)).top(px((ITEM_H - 8.0) / 2.0)).child(match self.arrow.clone() {
                                Some(a) => gpui_kit::img(ImageSource::Render(a)).w(px(6.0)).h(px(8.0)).into_any_element(),
                                None => div().into_any_element(),
                            }))
                        })
                        .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                            if *hovered {
                                if is_fav {
                                    this.open_sub(i, window, cx);
                                } else {
                                    this.close_sub(cx);
                                }
                            }
                        }))
                        .on_click(cx.listener(move |this, _e, window, cx| this.activate(i, window, cx)))
                        .into_any_element()
                }
            });
        }
        let card = div()
            .id("tray-menu")
            .key_context("TrayMenu")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _w, cx| {
                if ev.keystroke.key == "escape" {
                    this.close_all(cx);
                }
            }))
            .size_full()
            .bg(t.panel)
            .border_1()
            .border_color(self.edge)
            .rounded(px(RADIUS))
            .overflow_x_hidden()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .px(px(PAD_X))
            .py(px(PAD_Y))
            .flex()
            .flex_col()
            .text_color(t.text)
            .text_size(px(self.row_px))
            .when(!self.look.family.is_empty(), |d| d.font_family(self.look.family.clone()))
            .children(children);
        // the scroll bar says that there is more than the screen can show
        let bar = self.scrolls.then(|| div().absolute().top(px(RADIUS)).bottom(px(RADIUS)).right(px(2.0)).w(Scrollbar::width()).child(Scrollbar::vertical(&self.scroll).mode(ScrollbarMode::Always).viewport_from_layout()));
        div().size_full().relative().child(card).children(bar)
    }
}

/// `--tray-menu-demo` (development): open both cards once at start, so a headless capture can show them.
static DEMO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_demo(on: bool) {
    DEMO.store(on, std::sync::atomic::Ordering::SeqCst);
}

pub(crate) fn demo() -> bool {
    DEMO.load(std::sync::atomic::Ordering::SeqCst)
}

/// A physical screen point in the units of a screen with this scale.
fn logical(x: i32, y: i32, scale: f32) -> Point<Pixels> {
    point(px(x as f32 / scale), px(y as f32 / scale))
}

impl super::RootView {
    fn tray_look(&self, window: &Window, cx: &App) -> Look {
        let ratio = window.scale_factor();
        let family = self.app.controller.deps().settings.get_str("app_font_family", "");
        Look { t: st_ui::tokens(cx).clone(), family, font_px: self.font_px, ratio, queue: self.integration.queue(), screen: None }
    }

    /// The card for what is playing now.
    fn tray_facts(&self) -> TrayFacts {
        let view = &self.app.controller.view;
        let Some(playing) = view.playing.as_ref() else {
            return TrayFacts { playing: false, title: "Not playing".into(), subtitle: "Pick a station to start".into(), info: String::new(), can_resume: self.last_row.is_some(), is_favorite: false, muted: view.muted };
        };
        let station = playing.row.title.clone();
        let song = st_player::clean_icy_title(&self.app.controller.shown_track_title());
        let song = if song == station { String::new() } else { song };
        let snap = self.app.controller.deps().player.snapshot();
        let bitrate = if snap.bitrate_kbps > 0 { snap.bitrate_kbps } else { playing.row.bitrate };
        let codec_raw = if snap.codec.is_empty() { playing.row.format.as_str() } else { snap.codec.as_str() };
        let service = self.app.controller.deps().host.meta(&playing.source).map(|m| m.title).unwrap_or_default();
        let (title, subtitle, info) = compose_header(true, &song, &station, &service, bitrate, codec_raw);
        TrayFacts { playing: true, title, subtitle, info, can_resume: self.last_row.is_some(), is_favorite: self.app.controller.is_favorite(&playing.row.url), muted: view.muted }
    }

    /// Open the tray card for a click at a physical screen position (a second click replaces the first card).
    pub(crate) fn open_tray_menu(&mut self, x: i32, y: i32, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(old) = self.tray_menu.take() {
            old.close_all(cx);
        }
        let mut look = self.tray_look(window, cx);
        let facts = self.tray_facts();
        let favs = self.tray_favorites();
        // the screen under the click, with its own scale: the main window may be on another screen with another one
        let (screen, scale) = match integration::monitor_at(x, y) {
            Some((id, scale)) => (Some(DisplayId::new(id)), scale),
            None => (None, window.scale_factor()),
        };
        look.screen = screen;
        if screen.is_some() {
            look.ratio = scale;
        }
        let anchor = logical(x, y, scale);
        self.tray_menu = Some(open_main(window, cx, &facts, &favs, look, anchor, false));
    }

    /// Both cards from the picture, held open: playing on the left, stopped and muted on the right.
    pub(crate) fn open_tray_samples(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let look = self.tray_look(window, cx);
        let playing = TrayFacts {
            playing: true,
            title: "Stephen Miller Just Pledged Absolute Loyalty to President Trump | 11/9/26".into(),
            subtitle: "Pat Gray Unleashed".into(),
            info: "128k MP3 \u{b7} SomaFM".into(),
            can_resume: true,
            is_favorite: false,
            muted: false,
        };
        let stopped = TrayFacts { playing: false, title: "Not playing".into(), subtitle: "Pick a station to start".into(), info: String::new(), can_resume: true, is_favorite: false, muted: true };
        let favs = self.tray_favorites();
        let _ = open_main(window, cx, &playing, &favs, look.clone(), point(px(36.0), px(28.0)), true);
        let _ = open_main(window, cx, &stopped, &favs, look, point(px(460.0), px(28.0)), true);
    }
}

#[cfg(test)]
include!("traymenu.tests.rs");
