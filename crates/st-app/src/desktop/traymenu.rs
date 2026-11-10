//! The tray menu (plan 4.17): drawn by the app in the theme's own colours, because the system's native menu cannot
//! follow the theme. The look is the original's, measured from its captures: a 1 px `#787878` border and 4 px padding
//! around rows of 26 px (11 px for a separator), the hovered row in the theme's `on` / `on_text`, every row's text in the
//! theme's `text` (disabled rows are not greyed), and six small icons in the palette's inks. The Favorites row opens a
//! second popup beside the first. A popup closes when it and its sibling lose the focus, on Escape and after a pick.

use super::integration::{clip60, Queue, UiEvent};
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_ui::menuicons::{ink, menu_icon, submenu_arrow, MenuIcon};
use st_ui::wallpaper::to_render_image;
use st_ui::Tokens;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

const ITEM_H: f32 = 26.0;
const SEP_H: f32 = 11.0;
/// Border (1) and padding (4) on each side.
const FRAME: f32 = 10.0;
const BORDER: u32 = 0x787878;
/// The text starts this far from a row's left edge in a menu with icons, and in one without.
const TEXT_AFTER_ICON: f32 = 33.0;
const TEXT_PLAIN: f32 = 14.0;
/// Space after the text: the plain right padding, and the same plus the submenu arrow's room.
const RIGHT_PLAIN: f32 = 26.0;
const RIGHT_ARROW: f32 = 32.0;
const FAVORITES_SHOWN: usize = 25;

#[derive(Clone)]
enum Action {
    Disabled,
    Event(UiEvent),
    Favorites,
}

#[derive(Clone)]
enum Row {
    Sep,
    Item { icon: Option<MenuIcon>, text: String, action: Action },
}

fn item(icon: Option<MenuIcon>, text: &str, action: Action) -> Row {
    Row::Item { icon, text: text.to_string(), action }
}

/// The main menu: now playing, Play / Stop, Stop, Mute, Favorites, Show / Hide, Quit.
fn main_rows(now_playing: &str, muted: bool) -> Vec<Row> {
    vec![
        item(Some(MenuIcon::Note), &clip60(now_playing), Action::Disabled),
        Row::Sep,
        item(Some(MenuIcon::Play), "Play / Stop", Action::Event(UiEvent::PlayStop)),
        item(Some(MenuIcon::Stop), "Stop", Action::Event(UiEvent::Stop)),
        item(Some(if muted { MenuIcon::Muted } else { MenuIcon::Speaker }), if muted { "Unmute" } else { "Mute" }, Action::Event(UiEvent::ToggleMute)),
        Row::Sep,
        item(Some(MenuIcon::Favorite), "Favorites", Action::Favorites),
        Row::Sep,
        item(Some(MenuIcon::Window), "Show / Hide", Action::Event(UiEvent::ToggleWindow)),
        item(Some(MenuIcon::Quit), "Quit", Action::Event(UiEvent::Quit)),
    ]
}

/// The Favorites submenu: the first 25 favourites by their titles, or one disabled row.
fn favorite_rows(titles: &[String]) -> Vec<Row> {
    if titles.is_empty() {
        return vec![item(None, "(none yet)", Action::Disabled)];
    }
    titles.iter().take(FAVORITES_SHOWN).enumerate().map(|(i, t)| item(None, &if t.is_empty() { "?".to_string() } else { clip60(t) }, Action::Event(UiEvent::Favorite(i)))).collect()
}

fn rgb_of(c: Hsla) -> [u8; 3] {
    let c: Rgba = c.into();
    [(c.r * 255.0).round() as u8, (c.g * 255.0).round() as u8, (c.b * 255.0).round() as u8]
}

/// How the menus look and where their picks go; the same for the main menu and its submenu.
#[derive(Clone)]
pub(crate) struct Look {
    pub t: Tokens,
    pub family: String,
    pub font_px: f32,
    pub ratio: f32,
    pub queue: Queue,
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

    pub(crate) fn close_all(&self, cx: &mut App) {
        let all: Vec<AnyWindowHandle> = self.windows.borrow_mut().drain(..).collect();
        for h in all {
            let _ = h.update(cx, |_, window, _| window.remove_window());
        }
    }
}

fn text_width(window: &Window, look: &Look, text: &str) -> f32 {
    let mut font = window.text_style().font();
    if !look.family.is_empty() {
        font.family = SharedString::from(look.family.clone());
    }
    let run = TextRun { len: text.len(), font, color: black(), background_color: None, underline: None, strikethrough: None };
    f32::from(window.text_system().shape_line(SharedString::from(text.to_string()), px(look.font_px), &[run], None).width)
}

/// The width of a row and the height of the window for a set of rows.
fn measure(rows: &[Row], window: &Window, look: &Look) -> (f32, f32) {
    let icons = rows.iter().any(|r| matches!(r, Row::Item { icon: Some(_), .. }));
    let arrow = rows.iter().any(|r| matches!(r, Row::Item { action: Action::Favorites, .. }));
    let widest = rows.iter().filter_map(|r| if let Row::Item { text, .. } = r { Some(text_width(window, look, text)) } else { None }).fold(0.0f32, f32::max);
    let item_w = (if icons { TEXT_AFTER_ICON } else { TEXT_PLAIN }) + widest.ceil() + if arrow { RIGHT_ARROW } else { RIGHT_PLAIN };
    let height: f32 = rows.iter().map(|r| if matches!(r, Row::Sep) { SEP_H } else { ITEM_H }).sum::<f32>() + FRAME;
    (item_w, height)
}

/// Where a popup of this size goes for a click at `anchor`: below and right of it, flipped to the other side where it
/// would leave the screen the click is on.
fn place(anchor: Point<Pixels>, size: Size<Pixels>, cx: &App) -> Point<Pixels> {
    let screen = cx.displays().into_iter().map(|d| d.bounds()).find(|b| b.contains(&anchor)).or_else(|| cx.primary_display().map(|d| d.bounds()));
    let Some(b) = screen else { return anchor };
    let (mut x, mut y) = (anchor.x, anchor.y);
    if x + size.width > b.origin.x + b.size.width {
        x = anchor.x - size.width;
    }
    if y + size.height > b.origin.y + b.size.height {
        y = anchor.y - size.height;
    }
    point(x.max(b.origin.x), y.max(b.origin.y))
}

pub(crate) struct TrayMenu {
    rows: Vec<Row>,
    icons: Vec<Option<Arc<RenderImage>>>,
    arrow: Option<Arc<RenderImage>>,
    look: Look,
    item_w: f32,
    has_icons: bool,
    session: Rc<Session>,
    focus: FocusHandle,
    /// The favourites' titles, for the submenu (main menu only).
    favs: Vec<String>,
    origin: Point<Pixels>,
    sub: Option<AnyWindowHandle>,
}

impl TrayMenu {
    fn new(rows: Vec<Row>, favs: Vec<String>, item_w: f32, origin: Point<Pixels>, look: Look, session: Rc<Session>, cx: &mut Context<Self>) -> TrayMenu {
        let (panel, text) = (rgb_of(look.t.panel), rgb_of(look.t.text));
        let icons = rows
            .iter()
            .map(|r| match r {
                Row::Item { icon: Some(i), .. } => Some(to_render_image(menu_icon(*i, ink(*i, panel, text), look.ratio))),
                _ => None,
            })
            .collect();
        // the arrow is a dimmer shade of the text: 63 % of the way from the panel to the text
        let dim: [u8; 3] = std::array::from_fn(|i| (panel[i] as f32 + (text[i] as f32 - panel[i] as f32) * 0.63).round() as u8);
        let has_icons = rows.iter().any(|r| matches!(r, Row::Item { icon: Some(_), .. }));
        TrayMenu { rows, icons, arrow: Some(to_render_image(submenu_arrow(dim, look.ratio))), look, item_w, has_icons, session, focus: cx.focus_handle(), favs, origin, sub: None }
    }

    /// Close every window of this menu, after the current update (a window cannot be removed from inside its own).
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
        let (item_w, height) = measure(&rows, window, &self.look);
        let size = size(px(item_w + FRAME), px(height));
        // level with the Favorites row, just right of this menu (or left of it when there is no room)
        let top: f32 = self.rows[..row].iter().map(|r| if matches!(r, Row::Sep) { SEP_H } else { ITEM_H }).sum::<f32>() + FRAME / 2.0;
        let own = px(self.item_w + FRAME);
        let want = point(self.origin.x + own - px(1.0), self.origin.y + px(top - FRAME / 2.0));
        let mut at = place(want, size, cx);
        if at.x < want.x {
            at.x = self.origin.x - size.width + px(1.0);
        }
        let (look, session) = (self.look.clone(), self.session.clone());
        let handle = open_popup(at, size, cx, move |cx2| cx2.new(|cx| TrayMenu::new(rows, Vec::new(), item_w, at, look, session, cx)));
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
        if window.is_window_active() {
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

/// Open one borderless popup above the other windows.
fn open_popup(origin: Point<Pixels>, size: Size<Pixels>, cx: &mut App, build: impl FnOnce(&mut App) -> Entity<TrayMenu> + 'static) -> Option<AnyWindowHandle> {
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds { origin, size })),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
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

/// Open the tray menu at a click (logical screen position); returns the session so that a second click can close it.
pub(crate) fn open_main(window: &mut Window, cx: &mut App, now_playing: &str, muted: bool, favorites: &[String], look: Look, anchor: Point<Pixels>) -> Rc<Session> {
    let rows = main_rows(now_playing, muted);
    let (item_w, height) = measure(&rows, window, &look);
    let size = size(px(item_w + FRAME), px(height));
    let origin = place(anchor, size, cx);
    let session = Rc::new(Session::default());
    let (favs, s2) = (favorites.to_vec(), session.clone());
    if let Some(h) = open_popup(origin, size, cx, move |cx2| cx2.new(|cx| TrayMenu::new(rows, favs, item_w, origin, look, s2, cx))) {
        session.add(h);
    }
    session
}

impl Render for TrayMenu {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.look.t.clone();
        let rows: Vec<AnyElement> = self
            .rows
            .iter()
            .enumerate()
            .map(|(i, row)| match row {
                Row::Sep => div().h(px(SEP_H)).w(px(self.item_w)).flex_none().px(px(8.0)).flex().items_center().child(div().h(px(1.0)).w_full().bg(t.panel2)).into_any_element(),
                Row::Item { text, action, .. } => {
                    let enabled = !matches!(action, Action::Disabled);
                    let is_fav = matches!(action, Action::Favorites);
                    let open = is_fav && self.sub.is_some();
                    let left = if self.has_icons { 0.0 } else { TEXT_PLAIN };
                    div()
                        .id(("tray-row", i))
                        .h(px(ITEM_H))
                        .w(px(self.item_w))
                        .flex_none()
                        .relative()
                        .flex()
                        .flex_row()
                        .items_center()
                        .rounded(px(4.0))
                        .when(enabled, |d| d.hover(|h| h.bg(t.on).text_color(t.on_text)))
                        .when(open, |d| d.bg(t.on).text_color(t.on_text))
                        .child(match self.icons[i].clone() {
                            Some(img) => gpui_kit::img(ImageSource::Render(img)).w(px(16.0)).h(px(16.0)).flex_none().into_any_element(),
                            None => div().w(px(left)).flex_none().into_any_element(),
                        })
                        .child(div().ml(px(if self.has_icons { TEXT_AFTER_ICON - 16.0 } else { 0.0 })).relative().top(px(1.0)).whitespace_nowrap().child(text.clone()))
                        .when(is_fav, |d| d.child(div().absolute().right(px(11.0)).top(px((ITEM_H - 8.0) / 2.0)).child(match self.arrow.clone() {
                            Some(a) => gpui_kit::img(ImageSource::Render(a)).w(px(6.0)).h(px(8.0)).into_any_element(),
                            None => div().into_any_element(),
                        })))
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
            })
            .collect();
        div()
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
            .border_color(rgb(BORDER))
            .p(px(4.0))
            .flex()
            .flex_col()
            .text_color(t.text)
            .text_size(px(self.look.font_px))
            .when(!self.look.family.is_empty(), |d| d.font_family(self.look.family.clone()))
            .children(rows)
    }
}

/// `--tray-menu-demo` (development): open the menu once at start, so headless captures can show it.
static DEMO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_demo(on: bool) {
    DEMO.store(on, std::sync::atomic::Ordering::SeqCst);
}

pub(crate) fn demo() -> bool {
    DEMO.load(std::sync::atomic::Ordering::SeqCst)
}

impl super::RootView {
    /// Open the tray menu for a click at a physical screen position (a second click replaces the first menu).
    pub(crate) fn open_tray_menu(&mut self, x: i32, y: i32, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(old) = self.tray_menu.take() {
            old.close_all(cx);
        }
        let ratio = window.scale_factor();
        let family = self.app.controller.deps().settings.get_str("app_font_family", "");
        let look = Look { t: st_ui::tokens(cx).clone(), family, font_px: self.font_px, ratio, queue: self.integration.queue() };
        let view = &self.app.controller.view;
        let now_playing = if view.playing.is_some() { view.player_text.clone() } else { "Stopped".to_string() };
        let muted = view.muted;
        let favs: Vec<String> = self.app.controller.deps().bookmarks.favorites().iter().take(FAVORITES_SHOWN).map(|r| r.title.clone()).collect();
        let anchor = point(px(x as f32 / ratio), px(y as f32 / ratio));
        self.tray_menu = Some(open_main(window, cx, &now_playing, muted, &favs, look, anchor));
    }
}

#[cfg(test)]
include!("traymenu.tests.rs");
