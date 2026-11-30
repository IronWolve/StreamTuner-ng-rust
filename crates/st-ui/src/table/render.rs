//! Drawing the table.

use super::*;

/// The tooltip of a cell whose text does not fit.
pub(super) struct NoTip;

impl Render for NoTip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// The full text of a cell, offered only when the cell cuts it off: measured when the mouse rests on it, not on every paint.
pub(super) fn clipped_tip(text: &str, room: f32, window: &mut Window, cx: &mut App) -> AnyView {
    let theme = gpui_kit::component::Theme::global(cx);
    let (family, size) = (theme.font_family.clone(), theme.font_size);
    let line: SharedString = text.replace(['\n', '\r'], " ").into();
    let run = TextRun { len: line.len(), font: font(family), color: Hsla::default(), background_color: None, underline: None, strikethrough: None };
    let width: f32 = window.text_system().shape_line(line.clone(), size, &[run], None).width.into();
    if !line.is_empty() && width > room {
        Tooltip::new(line).build(window, cx)
    } else {
        cx.new(|_| NoTip).into()
    }
}

impl Render for StationTable {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx).clone();
        let focused = self.focus.is_focused(window);
        let cols = self.visible();
        let total_w: f32 = cols.iter().map(|c| c.width).sum();
        let sort = self.list.narrow.sort.clone();
        let last = cols.len().saturating_sub(1);
        let header_menu = self.header_menu.clone();
        // while a header is carried: which column it is, where it would land and the label that follows the mouse
        let dragged: Option<String> = self.reorder.as_ref().filter(|(_, _, active)| *active).map(|(k, _, _)| k.clone());
        let drawn: Vec<f32> = cols.iter().enumerate().map(|(i, c)| if i == last { self.drawn_width(&col_key(&c.col)) } else { c.width }).collect();
        let drop_x: Option<f32> = dragged.as_ref().map(|_| drawn[..self.boundary_for(&drawn, self.drag_x).min(drawn.len())].iter().sum());
        let ghost: Option<(f32, f32, String)> = dragged.as_ref().and_then(|k| {
            let i = cols.iter().position(|c| col_key(&c.col) == *k)?;
            let left: f32 = self.hscroll.bounds().origin.x.into();
            let scrolled: f32 = self.hscroll.offset().x.into();
            Some((self.drag_x - left - scrolled - drawn[i] / 2.0, drawn[i], cols[i].label.clone()))
        });
        let dragging = self.resizing.is_some() || self.reorder.is_some();
        let me = cx.entity();
        let header = div()
            .id("table-header")
            .relative()
            .flex()
            .flex_row()
            .h(px(HEADER_HEIGHT))
            .w_full()
            .min_w(px(total_w))
            .bg(t.panel2)
            .children(cols.iter().enumerate().map(|(i, c)| {
                let col = c.col.clone();
                let key = col_key(&c.col);
                let width = c.width;
                let active = sort.as_ref().filter(|(s, _)| *s == col).map(|(_, d)| *d);
                let label = match active {
                    Some(true) => format!("{} \u{25be}", c.label),
                    Some(false) => format!("{} \u{25b4}", c.label),
                    None => c.label.clone(),
                };
                let being_dragged = dragged.as_deref() == Some(key.as_str());
                let cell = div()
                    .id(("hdr", i))
                    .relative()
                    .when(being_dragged, |d| d.opacity(0.4))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px_2()
                    .border_r_1()
                    .border_color(t.bg)
                    .text_color(t.text)
                    .when(active.is_some(), |d| d.font_weight(FontWeight::BOLD))
                    .overflow_hidden()
                    .when(i == last, |d| d.flex_1().min_w(px(width)))
                    .when(i != last, |d| d.flex_none().w(px(width)))
                    .child(label)
                    .tooltip({
                        let tip: SharedString = format!("{}\nClick to sort \u{b7} then type to jump to a row\nRight-click to choose fields \u{b7} drag to reorder", c.label).into();
                        move |window, cx| Tooltip::new(tip.clone()).build(window, cx)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener({
                            let key = col_key(&c.col);
                            move |this, ev: &MouseDownEvent, _w, cx| {
                                this.suppress_click = false;
                                if arrange::can_reorder_column(&key) {
                                    this.reorder = Some((key.clone(), ev.position.x.into(), false));
                                } else {
                                    this.reorder = None;
                                }
                                this.drag_x = ev.position.x.into();
                                cx.notify();
                            }
                        }),
                    )
                    .child(
                        div()
                            .id(("grip", i))
                            .absolute()
                            .right_0()
                            .top_0()
                            .h_full()
                            .w(px(5.0))
                            .cursor_col_resize()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _w, cx| {
                                    let x: f32 = ev.position.x.into();
                                    // start from the width the column is drawn at (the last one stretches), not the stored one
                                    let drawn_now = this.drawn_width(&key);
                                    this.resizing = Some((key.clone(), x, drawn_now));
                                    this.reorder = None;
                                    this.drag_x = x;
                                    cx.notify();
                                    cx.stop_propagation();
                                }),
                            ),
                    )
                    .on_click(cx.listener(move |this, _ev, w, cx| {
                        if std::mem::take(&mut this.suppress_click) {
                            return;
                        }
                        this.find_col = col.clone();
                        w.focus(&this.focus, cx);
                        let next = match &this.list.narrow.sort {
                            Some((s, desc)) if *s == col => Some((col.clone(), !*desc)),
                            _ => Some((col.clone(), false)),
                        };
                        this.set_sort(next, cx);
                    }));
                cell.into_any_element()
            }))
            .when_some(drop_x, |d, x| d.child(div().absolute().top_0().left(px((x - 1.0).max(0.0))).w(px(2.0)).h_full().bg(t.accent)))
            .when_some(ghost, |d, (x, w, label)| {
                d.child(div().absolute().top_0().left(px(x.max(0.0))).w(px(w)).h_full().flex().items_center().justify_center().bg(t.on).text_color(t.on_text).opacity(0.85).child(label))
            });
        let header = match header_menu {
            Some(f) => header.context_menu(move |menu, window, cx| f(menu, window, cx)).into_any_element(),
            None => header.into_any_element(),
        };
        let count = self.list.order.len();
        let cols2 = cols.clone();
        let widths = drawn.clone();
        let list = uniform_list(
            "station-rows",
            count,
            cx.processor(move |this, range: Range<usize>, _window, cx| {
                let t = tokens(cx).clone();
                let selected_idx = this.list.selected.index(&this.list.rows);
                // the list can have been swapped for a shorter one since the count was taken
                range
                    .filter(|vi| *vi < this.list.order.len())
                    .map(|vi| {
                        let row_idx = this.list.order[vi] as usize;
                        let effective = this.list.index.playing.get(&this.list.rows, row_idx);
                        let r = effective.as_ref();
                        let selected = selected_idx == Some(row_idx);
                        let url = r.url.clone();
                        let row_for_click = r.clone();
                        let row_for_ctx = r.clone();
                        let el = div()
                            .id(("row", vi))
                            .flex()
                            .flex_row()
                            .h(px(ROW_HEIGHT))
                            .w_full()
                            .min_w(px(total_w))
                            .border_b_1()
                            .border_color(t.grid)
                            .when(selected, |d| d.bg(t.on).text_color(t.on_text))
                            .when(!selected, |d| d.text_color(t.text).hover(|h| h.bg(t.panel2)))
                            .children(cols2.iter().enumerate().map(|(ci, c)| {
                                let icon = if c.col == Col::Title { this.icons.as_ref().and_then(|f| f(r)) } else { None };
                                // the service mark stands in until the station's own picture arrives
                                let mark = if icon.is_none() && c.col == Col::Title { this.marks.as_ref().and_then(|f| f(r)) } else { None };
                                let text: SharedString = this.cell(r, &c.col).into();
                                // what the text has to fit into: the column without its padding, border and picture
                                let picture = if icon.is_some() || mark.is_some() { 22.0 } else { 0.0 };
                                let room = widths[ci] - 17.0 - picture;
                                let cell = div()
                                    .id(("cell", ci))
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .px_2()
                                    .border_r_1()
                                    .border_color(t.grid)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener({
                                            let col = c.col.clone();
                                            move |this, _ev: &MouseDownEvent, _w, _cx| this.find_col = col.clone()
                                        }),
                                    )
                                    .children(icon.map(|i| gpui_kit::img(ImageSource::Render(i)).w(px(16.0)).h(px(16.0)).flex_none().object_fit(ObjectFit::Contain)))
                                    .children(mark.map(|s| div().w(px(16.0)).h(px(16.0)).flex_none().flex().items_center().justify_center().text_size(px(13.0)).child(s)))
                                    .child(div().flex_1().min_w(px(0.0)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(text.clone()))
                                    .when(this.menu_row != Some(vi), |d| d.tooltip(move |window, cx| clipped_tip(&text, room, window, cx)));
                                if ci + 1 == cols2.len() { cell.flex_1().min_w(px(c.width)) } else { cell.flex_none().w(px(c.width)) }
                            }))
                            .on_hover(cx.listener(move |this, hovered: &bool, _w, cx| {
                                if !*hovered && this.menu_row == Some(vi) {
                                    this.menu_row = None;
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                window.focus(&this.focus, cx);
                                if this.list.rows.get(row_idx).is_some_and(|r| r.url == url) {
                                    this.select_row_at(row_idx, cx);
                                } else {
                                    this.select_url(Some(url.clone()), cx);
                                }
                                if ev.click_count() >= 2 {
                                    cx.emit(TableEvent::Activate(row_for_click.clone()));
                                } else {
                                    cx.emit(TableEvent::Clicked(row_for_click.clone()));
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                    window.focus(&this.focus, cx);
                                    this.menu_row = Some(vi);
                                    cx.notify();
                                    if this.list.rows.get(row_idx).is_some_and(|r| r.url == row_for_ctx.url) {
                                        this.select_row_at(row_idx, cx);
                                    } else {
                                        this.select_url(Some(row_for_ctx.url.clone()), cx);
                                    }
                                    cx.emit(TableEvent::Context(row_for_ctx.clone(), ev.position));
                                }),
                            )
                            ;
                        match this.menu.clone() {
                            Some(f) => {
                                let row = r.clone();
                                el.context_menu(move |menu, window, cx| f(menu, &row, window, cx)).into_any_element()
                            }
                            None => el.into_any_element(),
                        }
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .w_full()
        .flex_1();
        // a right-click below the last row (or in an empty list) offers the fields alone
        let blank = self.header_menu.clone().map(|f| div().id("table-blank").absolute().left_0().right_0().bottom_0().top(px(count as f32 * ROW_HEIGHT)).context_menu(move |menu, window, cx| f(menu, window, cx)));
        let list = div().relative().flex_1().min_h(px(0.0)).w_full().flex().flex_col().child(list).children(blank);
        div()
            .id("station-table")
            .track_focus(&self.focus)
            .key_context("StationTable")
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _w, cx| this.on_key(ev, cx)))
            .size_full()
            .flex()
            .flex_col()
            .bg(t.panel)
            .border_1()
            .border_color(if focused { t.focus } else { t.panel2 })
            .relative()
            // a drag of a header or of a header's edge follows the mouse over the whole window, not just over the table
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        if dragging {
                            let moving = me.clone();
                            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _w, cx| {
                                if phase != DispatchPhase::Bubble {
                                    return;
                                }
                                let x: f32 = ev.position.x.into();
                                let held = ev.pressed_button == Some(MouseButton::Left);
                                moving.update(cx, |this, cx| if held { this.drag_to(x, cx) } else { this.drag_end(x, cx) });
                            });
                            let done = me.clone();
                            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _w, cx| {
                                if phase == DispatchPhase::Bubble && ev.button == MouseButton::Left {
                                    let x: f32 = ev.position.x.into();
                                    done.update(cx, |this, cx| this.drag_end(x, cx));
                                }
                            });
                        }
                    },
                )
                .absolute()
                .size_0(),
            )
            // the rows and columns scroll in their own area; the two scroll bars sit in strips of their own beside and below it,
            // so the last row and the last column end before the bars instead of running under them
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .flex()
                            .flex_row()
                            .child(
                                div()
                                    .id("table-x")
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .h_full()
                                    .overflow_x_scroll()
                                    // a vertical wheel notch is for the rows (the list inside), not a sideways move of this strip
                                    .restrict_scroll_to_axis()
                                    .track_scroll(&self.hscroll)
                                    .child(div().min_w(px(total_w)).h_full().flex().flex_col().child(header).child(list)),
                            )
                            .child(div().w(Scrollbar::width()).flex_none().h_full()),
                    )
                    .child(div().h(Scrollbar::width()).flex_none().w_full()),
            )
            .child(div().absolute().top_0().right_0().w(Scrollbar::width()).h(px(HEADER_HEIGHT)).bg(t.panel2))
            .child(
                div()
                    .absolute()
                    .top(px(HEADER_HEIGHT))
                    .right_0()
                    .bottom(Scrollbar::width())
                    .w(Scrollbar::width())
                    .child(Scrollbar::vertical(&self.scroll).mode(ScrollbarMode::Always).viewport_from_layout()),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right(Scrollbar::width())
                    .bottom_0()
                    .h(Scrollbar::width())
                    .child(Scrollbar::horizontal(&self.hscroll).mode(ScrollbarMode::Always).viewport_from_layout()),
            )
            .when_some(self.find_note(), |d, (note, missed)| {
                d.child(div().absolute().left(px(12.0)).bottom(px(24.0)).px(px(14.0)).py(px(5.0)).rounded(px(12.0)).bg(t.panel2).border_1().border_color(if missed { rgb(0xcd5f5f).into() } else { t.accent }).text_color(t.text).font_weight(FontWeight::SEMIBOLD).child(note))
            })
    }
}

impl StationTable {
    pub(super) fn cell(&self, r: &Row, c: &Col) -> String {
        match c {
            Col::Title => if (self.is_fav)(&r.url) { format!("\u{2605} {}", r.title) } else { r.title.clone() },
            Col::Genre => r.genre.clone(),
            Col::Bitrate => if r.bitrate > 0 { format!("{}k", r.bitrate) } else { String::new() },
            Col::Format => r.format.replace("audio/", ""),
            Col::Listeners => if r.listeners > 0 { thousands(r.listeners as u64) } else { String::new() },
            Col::Votes => if r.votes > 0 { thousands(r.votes as u64) } else { String::new() },
            Col::Country => r.country.clone(),
            Col::Description => r.description.clone(),
            Col::Playing => r.playing.clone(),
            Col::Url => st_core::security::display_url(&crate::address::shown(&r.url)),
            Col::Homepage => st_core::security::display_url(&r.homepage),
            Col::Listformat => r.listformat.to_uppercase(),
            Col::Source => crate::address::source_of(r),
            Col::Extra(k) => {
                let kind = self.extra.iter().find(|e| &e.key == k).map(|e| e.kind);
                let text = extra_text(r, k, kind == Some(st_core::ExtraKind::Int));
                // dates are stored as UTC text; the table shows them in the computer's own time zone
                if kind == Some(st_core::ExtraKind::Date) { local_time(&text) } else { text }
            }
        }
    }
}
