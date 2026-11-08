//! Desktop integration (plan 4.17): the tray icon and its menu, the Windows global media keys and OS notifications.
//! Everything here is best effort: when a piece is not available the window works without it.
// the tray and the media keys exist on Windows only; elsewhere their event types are never produced
#![cfg_attr(not(windows), allow(dead_code))]

use st_core::compat::cut;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaKey {
    PlayPause,
    Stop,
    Next,
    Prev,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UiEvent {
    ToggleWindow,
    PlayStop,
    Stop,
    Favorite(usize),
    Quit,
    Media(MediaKey),
}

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
    use super::{clip60, MediaKey, UiEvent};
    use global_hotkey::hotkey::{Code, HotKey};
    use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
    use std::collections::HashMap;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
    use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

    pub struct Platform {
        tray: Option<TrayIcon>,
        now_playing: MenuItem,
        favorites: Submenu,
        none_yet: MenuItem,
        _hotkeys: Option<GlobalHotKeyManager>,
        keys: HashMap<u32, MediaKey>,
    }

    fn icon(key: &str) -> Option<Icon> {
        let img = st_ui::trayicon::glyph(key, 32);
        Icon::from_rgba(img.into_raw(), 32, 32).ok()
    }

    impl Platform {
        pub fn new(icon_key: &str, visible: bool) -> Platform {
            let now_playing = MenuItem::with_id("np", "Stopped", false, None);
            let favorites = Submenu::with_id("favs", "Favorites", true);
            let none_yet = MenuItem::with_id("none", "(none yet)", false, None);
            let _ = favorites.append(&none_yet);
            let menu = Menu::new();
            let _ = menu.append_items(&[
                &now_playing,
                &PredefinedMenuItem::separator(),
                &MenuItem::with_id("playstop", "Play / Stop", true, None),
                &MenuItem::with_id("stop", "Stop", true, None),
                &PredefinedMenuItem::separator(),
                &favorites,
                &PredefinedMenuItem::separator(),
                &MenuItem::with_id("showhide", "Show / Hide", true, None),
                &MenuItem::with_id("quit", "Quit", true, None),
            ]);
            let mut b = TrayIconBuilder::new().with_menu(Box::new(menu)).with_menu_on_left_click(false).with_tooltip(st_core::identity::APP_NAME);
            if let Some(i) = icon(icon_key) {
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
            Platform { tray, now_playing, favorites, none_yet, _hotkeys: hotkeys, keys }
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
            if let (Some(t), Some(i)) = (&self.tray, icon(key)) {
                let _ = t.set_icon(Some(i));
            }
        }

        pub fn set_now_playing(&self, text: &str) {
            let t = clip60(text);
            self.now_playing.set_text(&t);
            if let Some(tray) = &self.tray {
                let _ = tray.set_tooltip(Some(if t.is_empty() { st_core::identity::APP_NAME.to_string() } else { t }));
            }
        }

        pub fn set_favorites(&self, titles: &[String]) {
            while self.favorites.remove_at(0).is_some() {}
            if titles.is_empty() {
                let _ = self.favorites.append(&self.none_yet);
                return;
            }
            for (i, t) in titles.iter().enumerate() {
                let _ = self.favorites.append(&MenuItem::with_id(format!("fav:{i}"), clip60(t), true, None));
            }
        }

        pub fn poll(&self) -> Vec<UiEvent> {
            let mut out = Vec::new();
            while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
                match ev {
                    TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } | TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } => out.push(UiEvent::ToggleWindow),
                    _ => {}
                }
            }
            while let Ok(ev) = MenuEvent::receiver().try_recv() {
                match ev.id.0.as_str() {
                    "playstop" => out.push(UiEvent::PlayStop),
                    "stop" => out.push(UiEvent::Stop),
                    "showhide" => out.push(UiEvent::ToggleWindow),
                    "quit" => out.push(UiEvent::Quit),
                    id => {
                        if let Some(i) = id.strip_prefix("fav:").and_then(|n| n.parse().ok()) {
                            out.push(UiEvent::Favorite(i));
                        }
                    }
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

#[cfg(not(windows))]
mod sys {
    use super::UiEvent;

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
        pub fn set_now_playing(&self, _text: &str) {}
        pub fn set_favorites(&self, _titles: &[String]) {}
        pub fn poll(&self) -> Vec<UiEvent> {
            Vec::new()
        }
    }
}

pub(crate) struct Integration {
    p: sys::Platform,
    visible: bool,
    icon: String,
    text: String,
    favs: Vec<String>,
}

impl Integration {
    pub fn new(enabled: bool, icon_key: &str) -> Integration {
        Integration { p: sys::Platform::new(icon_key, enabled), visible: enabled, icon: icon_key.to_string(), text: String::new(), favs: Vec::new() }
    }

    /// True when a tray icon exists and is shown (close-to-tray needs this).
    pub fn tray_visible(&self) -> bool {
        self.p.has_tray() && self.visible
    }

    /// Bring the tray in line with the settings and what is playing; cheap when nothing changed.
    pub fn sync(&mut self, enabled: bool, icon_key: &str, now_playing: &str, favorite_titles: &[String]) {
        if enabled != self.visible {
            self.visible = enabled;
            self.p.set_visible(enabled);
        }
        if icon_key != self.icon {
            self.icon = icon_key.to_string();
            self.p.set_icon(icon_key);
        }
        if now_playing != self.text {
            self.text = now_playing.to_string();
            self.p.set_now_playing(now_playing);
        }
        if favorite_titles != self.favs.as_slice() {
            self.favs = favorite_titles.to_vec();
            self.p.set_favorites(favorite_titles);
        }
    }

    pub fn poll(&self) -> Vec<UiEvent> {
        self.p.poll()
    }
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
