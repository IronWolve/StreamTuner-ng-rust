//! The popup window of a tray menu: opening it and drawing it.

use super::*;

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
    hover_seq: u64,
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
        let (panel, text) = (rgb_of(look.t.panel_solid), rgb_of(look.t.text));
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
            hover_seq: 0,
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

    fn cancel_sub_hover(&mut self) {
        self.hover_seq = self.hover_seq.wrapping_add(1);
    }

    /// Delay opening the Favorites submenu briefly on hover so sweeping past it to Show or Quit never flashes it open.
    fn schedule_sub(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.sub.is_some() {
            return;
        }
        self.hover_seq = self.hover_seq.wrapping_add(1);
        let seq = self.hover_seq;
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(120)).await;
            let _ = cx.update(|window, cx| {
                let _ = this.update(cx, |this, cx| {
                    if this.hover_seq == seq {
                        this.open_sub(row, window, cx);
                    }
                });
            });
        })
        .detach();
    }

    fn close_sub(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(h) = self.sub.take() {
            self.session.windows.borrow_mut().retain(|w| *w != h);
            let sub_active = h
                .update(cx, |_, w, _| {
                    let active = w.is_window_active();
                    w.remove_window();
                    active
                })
                .unwrap_or(false);
            // if the submenu held activation (for example after scrolling it), hand activation cleanly back to this card
            if sub_active && !window.is_window_active() {
                window.activate_window();
                window.focus(&self.focus, cx);
            }
        }
    }

    fn open_sub(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.sub.is_some() {
            return;
        }
        let rows = favorite_rows(&self.favs);
        let row_px = sizes(&self.look).1;
        let want_item_w = submenu_width(&rows, window, &self.look, row_px);
        let want_w = want_item_w + 2.0 * PAD_X + 2.0 * BORDER_W;
        let height = 2.0 * BORDER_W + 2.0 * PAD_Y + rows_h(&rows);
        let size = size(px(want_w), px(height));
        let top = BORDER_W + PAD_Y + self.header.height + self.rows[..row].iter().map(row_h).sum::<f32>();
        let at = place_submenu(self.origin, px(self.window_w), px(top), size, self.look.screen, cx);
        let window_w = f32::from(at.size.width);
        let item_w = (window_w - 2.0 * PAD_X - 2.0 * BORDER_W).max(0.0);
        let header = Header { lines: Vec::new(), subtitle: String::new(), info: String::new(), height: 0.0 };
        let (look, session, hold) = (self.look.clone(), self.session.clone(), self.hold);
        let scrolls = at.size.height < size.height;
        // opened without taking activation so hovering Favorites never triggers the main card's focus-loss timer
        let handle = open_popup(at, self.look.screen, false, cx, move |cx2| cx2.new(|cx| TrayMenu { scrolls, ..TrayMenu::new(rows, Vec::new(), item_w, window_w, header, at.origin, look, session, hold, cx) }));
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
            Action::Favorites => {
                self.cancel_sub_hover();
                self.open_sub(i, window, cx);
            }
            Action::Event(ev) => {
                self.look.queue.lock().unwrap().push(ev);
                self.close_all(cx);
            }
        }
    }

    /// Focus left this window: when it has not gone to the other window of the menu a moment later, close the menu.
    fn on_activation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.is_window_active() {
            window.focus(&self.focus, cx);
            return;
        }
        if self.hold {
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
fn open_popup(bounds: Bounds<Pixels>, screen: Option<DisplayId>, activate: bool, cx: &mut App, build: impl FnOnce(&mut App) -> Entity<TrayMenu> + 'static) -> Option<AnyWindowHandle> {
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: screen,
        titlebar: None,
        focus: activate,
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
            if activate {
                window.focus(&focus, cx);
                window.activate_window();
            }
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
    if let Some(h) = open_popup(at, screen, true, cx, move |cx2| cx2.new(|cx| TrayMenu { scrolls, ..TrayMenu::new(rows, favs, item_w, window_w, header, at.origin, look, s2, hold, cx) })) {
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
                                    this.schedule_sub(i, window, cx);
                                } else {
                                    this.cancel_sub_hover();
                                    this.close_sub(window, cx);
                                }
                            } else if is_fav {
                                this.cancel_sub_hover();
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
            .bg(t.panel_solid)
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
