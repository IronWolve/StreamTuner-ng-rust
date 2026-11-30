//! What goes out of the window: presence, pop-ups, the track title and the player settings.

use super::*;

impl Controller {
    // ------------------------------------------------------------------ presence and notifications

    /// Tests supply their own connection to a stand-in peer.
    pub fn set_presence_connector(&mut self, f: Arc<dyn Fn() -> presence::Connector + Send + Sync>) {
        self.presence_connector = Some(f);
    }

    /// Follow the `discord_rpc` setting: build the presence when it is on, close it when it is off.
    pub(super) fn sync_presence(&mut self, announce: bool) {
        let on = self.d.settings.get_bool("discord_rpc", false);
        match (on, self.presence.is_some()) {
            (true, false) => {
                let conn = match &self.presence_connector {
                    Some(f) => f(),
                    None => presence::system_connector(),
                };
                self.presence = Some(Presence::new(presence::APP_ID, conn));
                // turning it on while something plays shows it at once
                if let Some(p) = self.view.playing.clone().filter(|_| announce) {
                    let details = if p.row.playing.is_empty() { p.row.title.clone() } else { p.row.playing.clone() };
                    self.queue_presence(PresenceAction::Update { details, state: p.row.title.clone(), reset: true });
                }
            }
            (false, true) => {
                if let Some(d) = self.presence.take() {
                    d.close();
                }
                self.presence_throttle.drop_pending();
            }
            _ => {}
        }
    }

    pub(super) fn queue_presence(&mut self, action: PresenceAction) {
        if self.presence.is_none() {
            self.presence_throttle.drop_pending();
            return;
        }
        if let Some(a) = self.presence_throttle.queue(action, Instant::now()) {
            self.write_presence(a);
        }
    }

    fn write_presence(&self, a: PresenceAction) {
        if let Some(d) = &self.presence {
            match a {
                PresenceAction::Update { details, state, reset } => d.update(&details, &state, reset),
                PresenceAction::Clear => d.clear(),
            }
        }
    }

    pub(super) fn presence_tick(&mut self) {
        self.sync_presence(true);
        if let Some(a) = self.presence_throttle.due(Instant::now()) {
            self.write_presence(a);
        }
    }

    pub(super) fn notify(&mut self, title: &str, message: &str) {
        if self.d.settings.get_bool("notifications", true) && !title.is_empty() {
            self.notifications.push((title.to_string(), message.to_string()));
            if self.notifications.len() > 8 {
                self.notifications.remove(0);
            }
        }
    }

    /// The window shows these as OS pop-ups (5 s) and empties the list.
    pub fn take_notifications(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.notifications)
    }

    /// The track title the station announced last (empty before the first one); meaningful while something plays.
    pub fn track_title(&self) -> &str {
        if self.pb.has_live_track() { &self.last_np } else { "" }
    }

    /// `track_title` as it may be shown outside the window: with any credential in it hidden.
    pub fn shown_track_title(&self) -> String {
        if self.pb.has_live_track() { self.redact(&self.last_np) } else { String::new() }
    }

    /// Stable now-playing line for the tray menu, unaffected by live VBR bitrate changes.
    pub fn tray_now_playing(&self) -> String {
        let Some(playing) = self.view.playing.as_ref() else {
            return "Stopped".to_string();
        };
        if self.pb.is_playing() {
            let shown = if self.last_np.is_empty() {
                playing.row.title.clone()
            } else {
                self.redact(&self.last_np)
            };
            let codec = self.pb.codec();
            if codec.is_empty() {
                shown
            } else {
                format!("{shown}   -   {codec}")
            }
        } else {
            self.view.player_text.clone()
        }
    }

    pub fn set_visualization(&mut self, mode: &str) {
        self.view.visualization = mode.to_string();
        let _ = self.d.settings.set("visualization", Value::String(mode.to_string()));
    }

    /// Options: Icon fetch threads. The io pool is resized at once.
    pub fn set_io_threads(&mut self, n: usize) {
        self.io.set_max_threads(n);
    }

    /// Options, Cache & Data tab: how many seconds of a station are collected before it starts playing (0 = at once).
    pub fn set_buffer_secs(&mut self, secs: u32) {
        let secs = secs.min(st_player::MAX_BUFFER_SECS);
        let _ = self.d.settings.set("stream_preroll_secs", Value::Number(secs.into()));
        self.d.player.set_buffer_secs(secs);
    }

    pub fn set_volume(&mut self, v: i32) {
        let v = v.clamp(0, 100);
        let was = self.view.muted;
        self.view.volume = v as u8;
        self.d.player.set_volume(v);
        if was {
            self.view.muted = false;
            self.d.player.set_muted(false);
            self.set_status(&format!("Volume {v}%"), false, Some(2));
        }
        let _ = self.d.settings.set("volume", Value::Number(v.into()));
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn restore_player_settings(&mut self) -> u8 {
        let s = &self.d.settings;
        let volume = s.get_int("volume", 70).clamp(0, 100) as u8;
        let normalize = s.get_bool("normalize", false);
        self.view.volume = volume;
        self.view.normalize = normalize;
        self.view.visualization = s.get_str("visualization", "vu");
        self.d.player.set_volume(volume as i32);
        self.d.player.set_normalize(normalize);
        volume
    }

    /// Mute or restore the sound. The saved volume is left as it is, and the choice is not saved.
    pub fn set_muted(&mut self, on: bool) {
        self.view.muted = on;
        self.d.player.set_muted(on);
        let back = format!("Volume {}%", self.view.volume);
        self.set_status(if on { "Muted" } else { &back }, false, Some(2));
    }

    pub fn toggle_mute(&mut self) {
        self.set_muted(!self.view.muted);
    }

    pub fn set_normalize(&mut self, on: bool) {
        self.view.normalize = on;
        self.d.player.set_normalize(on);
        let _ = self.d.settings.set("normalize", Value::Bool(on));
        self.set_status(if on { "Loudness normalization on" } else { "Loudness normalization off" }, false, Some(3));
    }
}
