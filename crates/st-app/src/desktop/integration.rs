//! Desktop integration (plan 4.17): the tray icon and its menu, the media keys and OS notifications.
//! Windows: a tray icon with a menu the app draws itself, and global hotkeys. Linux: a tray over the session bus
//! (the status-notifier protocol, so the desktop draws the menu) and the media keys as a media-player service.
//! Everything here is best effort: when a piece is not available the window works without it.
// on a platform without a tray or media keys their event types are never produced
#![cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]

use st_core::compat::cut;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod mpris;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaKey {
    PlayPause,
    Stop,
    Next,
    Prev,
}

/// What is playing, as the media-player service and the tray menu show it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Playback {
    /// A station is selected and playing or connecting.
    pub playing: bool,
    /// The station's name.
    pub station: String,
    /// The track title the station announced last, if any.
    pub track: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FavoriteEntry {
    pub title: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UiEvent {
    ToggleWindow,
    /// Bring the window up and to the front (a media-player "Raise"); unlike `ToggleWindow` it never hides it.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    ShowWindow,
    PlayStop,
    /// A media player's explicit Play: start the selected station unless one plays or connects. Unlike `PlayStop` it is
    /// never a toggle, so a second Play (or one that follows a click on the Play button) cannot stop what the first started.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Play,
    /// A media player's explicit Pause: stop a station that plays or connects, do nothing when stopped.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Pause,
    Stop,
    /// The tray's Mute / Unmute row, and the mute key.
    ToggleMute,
    /// The tray card's "Favorite this station": the station that is playing, not a row of the Favorites submenu.
    FavoritePlaying,
    Favorite(String),
    Quit,
    Media(MediaKey),
    /// A right-click on the tray icon, at this physical screen position: the app draws its own menu there (Windows;
    /// a Linux desktop draws the tray menu itself).
    #[cfg_attr(not(windows), allow(dead_code))]
    TrayMenu { x: i32, y: i32 },
}

/// What the tray menu's popups hand to the window: picks made in a window the shell does not own.
pub(crate) type Queue = std::sync::Arc<std::sync::Mutex<Vec<UiEvent>>>;

/// Tray text and tooltip are cut to 60 characters: 57 and an ellipsis.
pub(crate) fn clip60(s: &str) -> String {
    if s.chars().count() > 60 {
        format!("{}\u{2026}", cut(s, 57))
    } else {
        s.to_string()
    }
}

/// An OS pop-up for five seconds; never disturbs playback.
pub(crate) fn notify(title: &str, body: &str) {
    let (t, b) = (title.to_string(), body.to_string());
    let _ = std::thread::Builder::new().name("notify".into()).spawn(move || {
        let _ = notify_rust::Notification::new().appname(st_core::identity::APP_NAME).summary(&t).body(&b).timeout(notify_rust::Timeout::Milliseconds(5000)).show();
    });
}

#[cfg(windows)]
mod sys {
    use super::{clip60, FavoriteEntry, MediaKey, Playback, UiEvent};
    use global_hotkey::hotkey::{Code, HotKey};
    use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
    use std::collections::HashMap;
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

    struct Look {
        key: String,
        muted: bool,
        text: String,
    }

    pub struct Platform {
        tray: Option<TrayIcon>,
        look: std::sync::Mutex<Look>,
        _hotkeys: Option<GlobalHotKeyManager>,
        keys: HashMap<u32, MediaKey>,
    }

    fn icon(key: &str, muted: bool) -> Option<Icon> {
        let img = st_ui::trayicon::glyph_muted(key, 32, muted);
        Icon::from_rgba(img.into_raw(), 32, 32).ok()
    }

    /// The station line, cut, with " (muted)" kept whole when the sound is off.
    fn tip(text: &str, muted: bool) -> String {
        let base = clip60(text);
        let base = if base.is_empty() { st_core::identity::APP_NAME.to_string() } else { base };
        if muted { format!("{base} (muted)") } else { base }
    }

    impl Platform {
        pub fn new(icon_key: &str, visible: bool) -> Platform {
            // no native menu: a right-click is reported and the app draws its own, in the theme's colours
            let look = Look { key: icon_key.to_string(), muted: false, text: String::new() };
            let mut b = TrayIconBuilder::new().with_tooltip(tip("", false));
            if let Some(i) = icon(icon_key, false) {
                b = b.with_icon(i);
            }
            let tray = b.build().ok();
            if let Some(t) = &tray {
                let _ = t.set_visible(visible);
            }
            // media keys: each dedicated key, registered best effort
            let mut keys = HashMap::new();
            let hotkeys = GlobalHotKeyManager::new().ok();
            if let Some(m) = &hotkeys {
                for (code, key) in [(Code::MediaPlayPause, MediaKey::PlayPause), (Code::MediaStop, MediaKey::Stop), (Code::MediaTrackNext, MediaKey::Next), (Code::MediaTrackPrevious, MediaKey::Prev)] {
                    let hk = HotKey::new(None, code);
                    if m.register(hk).is_ok() {
                        keys.insert(hk.id(), key);
                    }
                }
            }
            Platform { tray, look: std::sync::Mutex::new(look), _hotkeys: hotkeys, keys }
        }

        fn repaint(&self) {
            let look = self.look.lock().unwrap_or_else(|e| e.into_inner());
            let Some(t) = &self.tray else { return };
            if let Some(i) = icon(&look.key, look.muted) {
                let _ = t.set_icon(Some(i));
            }
            let _ = t.set_tooltip(Some(tip(&look.text, look.muted)));
        }

        pub fn has_tray(&self) -> bool {
            self.tray.is_some()
        }

        pub fn set_visible(&self, v: bool) {
            if let Some(t) = &self.tray {
                let _ = t.set_visible(v);
            }
        }

        pub fn set_icon(&self, key: &str) {
            self.look.lock().unwrap_or_else(|e| e.into_inner()).key = key.to_string();
            self.repaint();
        }

        pub fn set_muted(&self, on: bool) {
            self.look.lock().unwrap_or_else(|e| e.into_inner()).muted = on;
            self.repaint();
        }

        pub fn set_now_playing(&self, text: &str) {
            self.look.lock().unwrap_or_else(|e| e.into_inner()).text = text.to_string();
            self.repaint();
        }

        // the menu is drawn by the app from the window's own copy of these
        pub fn set_favorites(&self, _titles: &[FavoriteEntry]) {}
        pub fn set_playback(&self, _pb: &Playback) {}

        pub fn poll(&self) -> Vec<UiEvent> {
            let mut out = Vec::new();
            while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
                match ev {
                    TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } | TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } => out.push(UiEvent::ToggleWindow),
                    TrayIconEvent::Click { button: MouseButton::Right, button_state: MouseButtonState::Up, position, .. } => out.push(UiEvent::TrayMenu { x: position.x as i32, y: position.y as i32 }),
                    _ => {}
                }
            }
            while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
                if ev.state == HotKeyState::Pressed {
                    if let Some(k) = self.keys.get(&ev.id) {
                        out.push(UiEvent::Media(*k));
                    }
                }
            }
            out
        }
    }
}

#[cfg(target_os = "linux")]
use linux as sys;

#[cfg(not(any(windows, target_os = "linux")))]
mod sys {
    use super::{FavoriteEntry, Playback, UiEvent};

    /// No tray host and no global media keys on this platform: a plain window.
    pub struct Platform;

    impl Platform {
        pub fn new(_icon_key: &str, _visible: bool) -> Platform {
            Platform
        }
        pub fn has_tray(&self) -> bool {
            false
        }
        pub fn set_visible(&self, _v: bool) {}
        pub fn set_icon(&self, _key: &str) {}
        pub fn set_muted(&self, _on: bool) {}
        pub fn set_now_playing(&self, _text: &str) {}
        pub fn set_favorites(&self, _titles: &[FavoriteEntry]) {}
        pub fn set_playback(&self, _pb: &Playback) {}
        pub fn poll(&self) -> Vec<UiEvent> {
            Vec::new()
        }
    }
}

pub(crate) struct Integration {
    p: sys::Platform,
    queue: Queue,
    visible: bool,
    icon: String,
    text: String,
    favs: Vec<FavoriteEntry>,
    playback: Playback,
    muted: bool,
}

impl Integration {
    pub fn new(enabled: bool, icon_key: &str) -> Integration {
        Integration { p: sys::Platform::new(icon_key, enabled), queue: Queue::default(), visible: enabled, icon: icon_key.to_string(), text: String::new(), favs: Vec::new(), playback: Playback::default(), muted: false }
    }

    /// Tell the media-player service and the tray menu what is playing; cheap when nothing changed.
    pub fn set_playback(&mut self, pb: Playback) {
        if pb != self.playback {
            self.p.set_playback(&pb);
            self.playback = pb;
        }
    }

    /// True when a tray icon exists and is shown (close-to-tray needs this).
    pub fn tray_visible(&self) -> bool {
        self.p.has_tray() && self.visible
    }

    /// Bring the tray in line with the settings and what is playing; cheap when nothing changed.
    pub fn sync(&mut self, enabled: bool, icon_key: &str, now_playing: &str, favorites: &[FavoriteEntry], muted: bool) {
        if enabled != self.visible {
            self.visible = enabled;
            self.p.set_visible(enabled);
        }
        if icon_key != self.icon {
            self.icon = icon_key.to_string();
            self.p.set_icon(icon_key);
        }
        if muted != self.muted {
            self.muted = muted;
            self.p.set_muted(muted);
        }
        if now_playing != self.text {
            self.text = now_playing.to_string();
            self.p.set_now_playing(now_playing);
        }
        if favorites != self.favs.as_slice() {
            self.favs = favorites.to_vec();
            self.p.set_favorites(&self.favs);
        }
    }

    pub fn poll(&self) -> Vec<UiEvent> {
        let mut out = self.p.poll();
        out.append(&mut self.queue.lock().unwrap());
        out
    }

    /// Where the tray menu's popups leave their picks (read by `poll`).
    pub fn queue(&self) -> Queue {
        self.queue.clone()
    }
}

/// What the window does for an explicit Play or Pause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Act {
    Start,
    Stop,
}

/// An explicit Play or Pause measured against what the controller is doing right now (`playing`: a station plays or
/// connects), never against a snapshot the bus saw earlier. Any other event is no business of this function.
pub(crate) fn explicit_act(ev: &UiEvent, playing: bool) -> Option<Act> {
    match (ev, playing) {
        (UiEvent::Play, false) => Some(Act::Start),
        (UiEvent::Pause, true) => Some(Act::Stop),
        _ => None,
    }
}

/// What a tray click does (plan 4.17): hide the window only when it is shown and its frames are being presented (so not
/// minimised from its title bar), otherwise show it. `window_hidden` is the app's own flag, `presented` the window's
/// real state. True means hide.
pub(crate) fn click_hides_window(window_hidden: bool, presented: bool) -> bool {
    !window_hidden && presented
}

/// Show or hide the main window (the tray's Show / Hide and close-to-tray).
#[cfg(windows)]
pub(crate) fn set_window_visible(window: &gpui_kit::Window, visible: bool) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SetForegroundWindow, ShowWindow, SW_HIDE, SW_RESTORE};
    // the trait method: the window also has an inherent `window_handle` of its own kind
    let Ok(h) = HasWindowHandle::window_handle(window) else { return };
    let RawWindowHandle::Win32(w) = h.as_raw() else { return };
    let hwnd = w.hwnd.get() as windows_sys::Win32::Foundation::HWND;
    // SAFETY: the handle belongs to this live window
    unsafe {
        ShowWindow(hwnd, if visible { SW_RESTORE } else { SW_HIDE });
        if visible {
            SetForegroundWindow(hwnd);
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn set_window_visible(window: &gpui_kit::Window, visible: bool) {
    if visible {
        window.activate_window();
    } else {
        window.minimize_window();
    }
}

#[cfg(test)]
include!("integration.tests.rs");
