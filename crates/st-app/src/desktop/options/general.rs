//! The General and Tray tabs.

use super::*;

impl OptionsView {
    pub(super) fn general_tab(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let protection = self.root.read(cx).app.controller.deps().settings.secrets_protection();
        let storage = match protection {
            Protection::Enforced => "Secrets are kept in an owner-only file in the data folder.",
            Protection::Inherited => "Secrets are kept in a file in the data folder; this system does not let the app verify that only you can read it.",
            Protection::Unsupported => "This drive cannot keep files private, so the listen key is kept only until you close the app.",
        };
        let status = if self.key_msg.is_empty() { storage.to_string() } else { self.key_msg.clone() };
        let shown = self.key_shown;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading("Favorites"))
            .child(self.check("opt-favsong", "F5 in Favorites also gets each station's playing song", "reload_favorites_song", true, cx))
            .child(hint(t, "Reload in Favorites and History asks each listed station's stream which song it is playing now and shows it in the Playing column. Only streams that announce their titles can answer; the first 100 stations are asked."))
            .child(heading("Notifications"))
            .child(self.check("n-on", "Show desktop notifications (now playing)", "notifications", true, cx))
            .child(hint(t, "A desktop pop-up when you switch stations and when the track changes. Uses the system tray, so it needs an OS notification service."))
            .child(heading("Discord"))
            .child(self.check("d-on", "Discord rich presence (show what you're listening to on your profile)", "discord_rpc", false, cx))
            .child(hint(t, "Shows your now-playing station & track on your Discord profile. The Discord desktop app just needs to be running."))
            .child(heading("AudioAddict (DI.FM family)"))
            .child(div().flex().flex_row().gap_2().child(div().flex_1().child(Input::new(&self.key))).child(Button::new("key-show").label(if shown { "Hide" } else { "Show" }).w(px(64.0)).when(shown, |b| b.primary()).on_click(cx.listener(|this, _e, window, cx| {
                this.key_shown = !this.key_shown;
                let on = !this.key_shown;
                this.key.update(cx, |k, cx| k.set_masked(on, window, cx));
                cx.notify();
            }))))
            .child(hint(t, "AudioAddict is subscriber-only. Its old free 64k stream cluster was discontinued, so these networks browse without a key but will not play. Paste your subscriber listen key to play DI.FM / RadioTunes / JazzRadio / RockRadio / ClassicalRadio / ZenRadio; right-click the channel for 320 kbps MP3, 128 kbps AAC, or 64 kbps AAC. Get the key at di.fm -> your account -> Listen Keys."))
            .child(div().child(status))
            .child(div().child("AudioAddict playback uses the provider's required HTTP transport."))
    }

    pub(super) fn tray_tab(&self, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let cur = self.root.read(cx).app.controller.deps().settings.get_str("tray_icon", "note");
        let cur = if TRAY_ICONS.iter().any(|(k, _, _)| *k == cur) { cur } else { "note".to_string() };
        let label = TRAY_ICONS.iter().find(|(k, _, _)| *k == cur).map(|(_, e, l)| format!("{e}   {l}")).unwrap_or_default();
        let (root, me) = (self.root.clone(), cx.entity());
        let combo = Button::new("tray-icon").label(label).dropdown_menu(move |menu: PopupMenu, _w, _cx| {
            let mut menu = menu;
            for (key, emoji, name) in TRAY_ICONS {
                let (root, me) = (root.clone(), me.clone());
                menu = menu.item(PopupMenuItem::new(format!("{emoji}   {name}")).checked(cur == key).on_click(move |_e, _w, cx| {
                    root.update(cx, |r, _| r.put("tray_icon", Value::String(key.to_string())));
                    me.update(cx, |_, cx| cx.notify());
                }));
            }
            menu
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading("System tray"))
            .child(self.check("t-on", "Show a tray icon", "tray_enabled", true, cx))
            .child(self.check("t-close", "Close to tray  (\u{2715} keeps it playing in the tray \u{2014} Quit from the tray menu)", "tray_close", false, cx))
            .child(div().flex().flex_row().items_center().gap_2().child("Tray icon:").child(combo))
            .child(hint(t, "A music note is the default \u{2014} a logo doesn't read at tray size."))
    }
}
