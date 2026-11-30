//! The Plugins tab.

use super::*;

impl OptionsView {
    pub(super) fn plugins_tab(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let host = self.root.read(cx).app.controller.deps().host.clone();
        let mut col = div().flex().flex_col().gap_2().child(heading("Channel plugins")).child(hint(t, "Checked = on \u{b7} icons = load per-station stream icons"));
        for fixed in ["bookmarks", "local"] {
            if let Some(m) = host.meta(fixed) {
                col = col.child(
                    div().flex().flex_col().child(Checkbox::new(SharedString::from(format!("fixed-{fixed}"))).label(m.title.clone()).checked(true).disabled(true).tooltip("Always on")).child(div().pl_6().text_color(t.dim).text_size(px(13.0)).child(m.description.clone())),
                );
            }
        }
        for (id, m) in self.plugins.clone().iter() {
            col = col.child(self.plugin_row(id.clone(), m, t, cx));
        }
        col
    }

    /// One service: its status dot, the switches and View Log, with the description below.
    fn plugin_row(&self, id: String, m: &st_host::ProviderMeta, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let host = self.root.read(cx).app.controller.deps().host.clone();
        let settings = self.root.read(cx).app.controller.deps().settings.clone();
        let (enabled, visible) = (host.is_enabled(&id), host.is_visible(&id));
        let icons = settings.get_bool(&format!("stream_icons_{id}"), true);
        let dot = crate::desktop::dot(host.status(&id));
        let tip_host = host.clone();
        let tip_id = id.clone();
        let (h1, h2, h3, r1, r2, r3) = (host.clone(), host.clone(), settings.clone(), self.root.clone(), self.root.clone(), self.root.clone());
        let (i1, i2, i3, i4) = (id.clone(), id.clone(), id.clone(), id.clone());
        let title = m.title.clone();
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    // the log and the counts are copied only when the tip is asked for
                    .child(div().id(SharedString::from(format!("dot-{id}"))).p(px(3.0)).child(div().size(px(9.0)).rounded_full().bg(dot)).tooltip(move |window, cx| wrapped_tip(health_tip(&tip_host.health(&tip_id)), window, cx)))
                    .child(div().flex_1().child(Checkbox::new(SharedString::from(format!("en-{id}"))).label(m.title.clone()).checked(enabled).on_click(cx.listener(move |_this, on: &bool, _w, cx| {
                        // the box is drawn from the last render: store the state it asks for and redraw this window
                        h1.set_enabled(&i1, *on);
                        r1.update(cx, |r, cx| {
                            r.app.controller.services_changed();
                            cx.notify();
                        });
                        cx.notify();
                    }))))
                    .child(div().id(SharedString::from(format!("ic-tip-{id}"))).tooltip(|window, cx| wrapped_tip("Load each station's icon from its stream when available (if possible). Off = just this service's logo for every station \u{2014} handy on huge directories.", window, cx)).child(Checkbox::new(SharedString::from(format!("ic-{id}"))).label("icons").checked(icons).on_click(cx.listener(move |_this, on: &bool, _w, cx| {
                        let _ = h3.set(&format!("stream_icons_{i2}"), Value::Bool(*on));
                        cx.notify();
                    }))))
                    .child(Checkbox::new(SharedString::from(format!("sb-{id}"))).label("Show in sidebar").checked(visible).disabled(!enabled).on_click(cx.listener(move |_this, on: &bool, _w, cx| {
                        h2.set_visible(&i3, *on);
                        r2.update(cx, |r, cx| {
                            r.app.controller.services_changed();
                            cx.notify();
                        });
                        cx.notify();
                    })))
                    .child(Button::new(SharedString::from(format!("log-{id}"))).label("View Log").small().on_click(cx.listener(move |_this, _e, window, cx| {
                        let (i, tt) = (i4.clone(), title.clone());
                        r3.update(cx, |r, cx| r.plugin_log_dialog(&i, &tt, window, cx));
                    }))),
            )
            .child(div().pl_6().text_color(t.dim).text_size(px(13.0)).child(m.description.clone()))
    }
}
