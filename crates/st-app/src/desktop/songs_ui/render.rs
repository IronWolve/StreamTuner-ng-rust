//! Drawing the song history window.

use super::*;

/// A cell of the table: one line, cut with an ellipsis, never wrapped. The text sits in a block of its own inside the
/// centred flex cell, because only a block with a width of its own truncates with the ellipsis.
fn cell(width: Option<f32>, text: impl Into<SharedString>) -> Div {
    let d = div().h_full().flex().items_center().px(px(10.0)).overflow_hidden().child(div().w_full().overflow_hidden().whitespace_nowrap().text_ellipsis().child(text.into()));
    match width {
        Some(w) => d.flex_none().w(px(w)),
        None => d.flex_1().min_w(px(80.0)),
    }
}

impl Render for SongHistoryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx).clone();
        let focused = self.focus.is_focused(window);
        let (shown, total) = self.counts();
        let filtering = !self.words.is_empty();
        let count_text = match (shown, total) {
            (_, 0) => "No songs yet".to_string(),
            (s, n) if filtering => format!("{} of {} {}", thousands(s as u64), thousands(n as u64), if n == 1 { "song" } else { "songs" }),
            (_, n) => format!("{} {}", thousands(n as u64), if n == 1 { "song" } else { "songs" }),
        };
        let me = cx.entity();
        let toolbar = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.0))
            .child(div().flex_1().max_w(px(460.0)).child(Input::new(&self.filter).cleanable(true).prefix(div().pl(px(8.0)).text_color(t.dim).child(Icon::new(IconName::Search).size(px(14.0))))))
            .child(div().flex_1())
            .child(div().flex_none().text_color(t.dim).child(count_text));
        let header_cell = |label: &str, width: Option<f32>, last: bool| cell(width, label.to_string()).font_weight(FontWeight::SEMIBOLD).text_color(t.text).when(!last, |d| d.border_r_1().border_color(t.bg));
        let header = div()
            .flex_none()
            .flex()
            .flex_row()
            .h(px(HEADER_H))
            .w_full()
            .bg(t.panel2)
            .child(header_cell("Time", Some(TIME_W), false))
            .child(header_cell("Artist", None, false))
            .child(header_cell("Title", None, false))
            .child(header_cell("Station", None, false))
            .child(header_cell("Source", Some(SOURCE_W), true))
            .child(div().flex_none().w(Scrollbar::width()).h_full());
        let count = self.lines.len();
        let list = uniform_list(
            "song-rows",
            count,
            cx.processor(move |this, range: Range<usize>, _window, cx| {
                let t = tokens(cx).clone();
                let me = cx.entity();
                range
                    .filter_map(|li| {
                        let line = this.lines.get(li)?.clone();
                        Some(match line {
                            Line::Heading { label, count } => div()
                                .id(("song-day", li))
                                .flex()
                                .flex_row()
                                .items_center()
                                .h(px(ROW_H))
                                .w_full()
                                .px(px(10.0))
                                .bg(t.bg)
                                .border_b_1()
                                .border_color(t.grid)
                                .child(div().font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(label))
                                .child(div().flex_1())
                                .child(div().text_color(t.dim).child(format!("{} {}", thousands(count as u64), if count == 1 { "song" } else { "songs" })))
                                .into_any_element(),
                            Line::Entry(i) => {
                                let e = this.entries[i].clone();
                                let selected = this.picks.contains(li);
                                let time = this.entry_text[i].time.clone();
                                let (artist, title) = e.artist_title();
                                let (artist, title) = (artist.to_string(), title.to_string());
                                let dim = if selected { t.on_text } else { t.dim };
                                let (e_click, e_ctx) = (e.clone(), e.clone());
                                let (me_menu, root_menu) = (me.clone(), this.root.clone());
                                div()
                                    .id(("song-row", li))
                                    .flex()
                                    .flex_row()
                                    .h(px(ROW_H))
                                    .w_full()
                                    .border_b_1()
                                    .border_color(t.grid)
                                    .when(selected, |d| d.bg(t.on).text_color(t.on_text))
                                    .when(!selected, |d| d.text_color(t.text).hover(|h| h.bg(t.panel2)))
                                    .child(cell(Some(TIME_W), time).text_color(dim))
                                    .child(cell(None, artist))
                                    .child(cell(None, title))
                                    .child(cell(None, e.station.clone()))
                                    .child(cell(Some(SOURCE_W), e.source.clone()).text_color(dim))
                                    .when(this.menu_row != Some(li), |d| {
                                        let e_tip = e.clone();
                                        d.tooltip(move |window, cx| Tooltip::new(row_tip(&e_tip)).build(window, cx))
                                    })
                                    .on_hover(cx.listener(move |this, hovered: &bool, _w, cx| {
                                        if !*hovered && this.menu_row == Some(li) {
                                            this.menu_row = None;
                                            cx.notify();
                                        }
                                    }))
                                    .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                        window.focus(&this.focus, cx);
                                        let m = ev.modifiers();
                                        this.click_line(li, m.control || m.platform, m.shift, cx);
                                        if ev.click_count() >= 2 {
                                            play(&this.root, &e_click, cx);
                                        }
                                    }))
                                    .on_mouse_down(
                                        MouseButton::Right,
                                        cx.listener(move |this, _ev: &MouseDownEvent, window, cx| {
                                            window.focus(&this.focus, cx);
                                            this.menu_row = Some(li);
                                            this.picks.context(li);
                                            cx.notify();
                                        }),
                                    )
                                    .context_menu(move |menu, _window, cx| row_menu(menu, &e_ctx, &root_menu, &me_menu, cx))
                                    .into_any_element()
                            }
                        })
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .w_full()
        .flex_1();
        // nothing to show: a friendly note instead of a bare box
        let empty: Option<AnyElement> = if count == 0 {
            let (head, rest) = if total == 0 {
                ("No songs yet.".to_string(), "Play a station and the songs it announces appear here.".to_string())
            } else {
                (format!("No songs match \u{201c}{}\u{201d}.", self.filter.read(cx).value().trim()), format!("Clear the filter to see all {}.", thousands(total as u64)))
            };
            let clear = (total > 0).then(|| {
                let me = me.clone();
                Button::new("sh-empty-clear").label("Clear filter").on_click(move |_, window, cx| me.update(cx, |v, cx| v.clear_filter(window, cx)))
            });
            Some(div().absolute().top(px(HEADER_H)).bottom_0().left_0().right_0().flex().flex_col().items_center().justify_center().gap(px(6.0)).child(div().font_weight(FontWeight::SEMIBOLD).child(head)).child(div().text_color(t.dim).child(rest)).children(clear.map(|b| div().mt(px(8.0)).child(b))).into_any_element())
        } else {
            None
        };
        let table = div()
            .id("song-table")
            .track_focus(&self.focus)
            .key_context("SongHistory")
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.on_key(ev, window, cx)))
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .flex()
            .flex_col()
            .relative()
            .bg(t.panel)
            .border_1()
            .border_color(if focused { t.focus } else { t.panel2 })
            .child(header)
            .child(div().flex_1().min_h(px(0.0)).w_full().flex().flex_row().child(div().flex_1().min_w(px(0.0)).h_full().flex().flex_col().child(list)).child(div().flex_none().w(Scrollbar::width()).h_full()))
            .child(div().absolute().top(px(HEADER_H)).right_0().bottom_0().w(Scrollbar::width()).child(Scrollbar::vertical(&self.scroll).mode(ScrollbarMode::Always).viewport_from_layout()))
            .children(empty);
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let m = &ev.keystroke.modifiers;
                if (m.control || m.platform) && ev.keystroke.key == "f" {
                    this.focus_filter(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(toolbar)
            .child(table)
    }
}
