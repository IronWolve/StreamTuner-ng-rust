//! Windows desktop integration: the tray icon (its menu is drawn by the app), the media keys as global hotkeys, the
//! pop-ups, showing and hiding the window, and where a point of the screen is. A pop-up is the tray icon's own, so the
//! system shows it under the program's name and icon (the executable's version information, written from the identity
//! file) and nothing has to be installed or registered; while the tray icon is off it goes to the system's notification
//! service instead.

use super::rules::{pop_up_fields, pop_up_from, show_step, tooltip, ClickGate, PopUpFrom, ShowStep};
use super::{FavoriteEntry, MediaKey, Playback, UiEvent};
use global_hotkey::hotkey::{Code, HotKey};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows_sys::Win32::UI::Shell::{Shell_NotifyIconW, NIF_INFO, NIIF_NONE, NIIF_RESPECT_QUIET_TIME, NIM_MODIFY, NOTIFYICONDATAW};
use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, SetForegroundWindow, ShowWindow, SW_HIDE, SW_RESTORE, SW_SHOW};

struct Look {
    key: String,
    muted: bool,
    track: String,
    visible: bool,
}

pub struct Platform {
    tray: Option<TrayIcon>,
    look: Mutex<Look>,
    clicks: Mutex<ClickGate>,
    _hotkeys: Option<GlobalHotKeyManager>,
    keys: HashMap<u32, MediaKey>,
}

fn icon(key: &str, muted: bool) -> Option<Icon> {
    let img = st_ui::trayicon::glyph_muted(key, 32, muted);
    Icon::from_rgba(img.into_raw(), 32, 32).ok()
}

impl Platform {
    pub fn new(icon_key: &str, visible: bool) -> Platform {
        // no native menu: a right-click is reported and the app draws its own, in the theme's colours
        let look = Look { key: icon_key.to_string(), muted: false, track: String::new(), visible };
        let mut b = TrayIconBuilder::new().with_tooltip(tooltip("", false));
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
        Platform { tray, look: Mutex::new(look), clicks: Mutex::default(), _hotkeys: hotkeys, keys }
    }

    fn look(&self) -> std::sync::MutexGuard<'_, Look> {
        self.look.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn repaint(&self) {
        let look = self.look();
        let Some(t) = &self.tray else { return };
        if let Some(i) = icon(&look.key, look.muted) {
            let _ = t.set_icon(Some(i));
        }
        let _ = t.set_tooltip(Some(tooltip(&look.track, look.muted)));
    }

    pub fn has_tray(&self) -> bool {
        self.tray.is_some()
    }

    pub fn set_visible(&self, v: bool) {
        self.look().visible = v;
        if let Some(t) = &self.tray {
            let _ = t.set_visible(v);
        }
    }

    pub fn set_icon(&self, key: &str) {
        self.look().key = key.to_string();
        self.repaint();
    }

    pub fn set_muted(&self, on: bool) {
        self.look().muted = on;
        self.repaint();
    }

    pub fn set_tooltip(&self, track: &str) {
        self.look().track = track.to_string();
        self.repaint();
    }

    // the menu is drawn by the app from the window's own copy of these
    pub fn set_now_playing(&self, _text: &str) {}
    pub fn set_favorites(&self, _titles: &[FavoriteEntry]) {}
    pub fn set_playback(&self, _pb: &Playback) {}

    /// Show a pop-up: from the tray icon, or through the system's service while there is no icon to show it from.
    pub fn notify(&self, title: &str, body: &str) {
        let from = pop_up_from(self.tray.is_some(), self.look().visible);
        let Some(tray) = self.tray.as_ref().filter(|_| from == PopUpFrom::TrayIcon) else {
            super::system_pop_up(title.to_string(), body.to_string());
            return;
        };
        let (title, body) = pop_up_fields(title, body);
        // SAFETY: the structure is plain data, and all zero is a valid value of it
        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = tray.window_handle() as HWND;
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_NONE | NIIF_RESPECT_QUIET_TIME;
        data.szInfoTitle = title;
        data.szInfo = body;
        // The icon's number is not told to us. The window belongs to this one icon, so only its number is accepted.
        let _ = (1..=32).any(|id| {
            data.uID = id;
            // SAFETY: a complete structure that names a window of this process
            unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) != 0 }
        });
    }

    pub fn poll(&self) -> Vec<UiEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
            match ev {
                // a double-click arrives as release, double-click, release: only the releases count, and only once
                TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } => {
                    // SAFETY: no arguments, no memory
                    let interval = Duration::from_millis(u64::from(unsafe { GetDoubleClickTime() }));
                    if self.clicks.lock().unwrap_or_else(|e| e.into_inner()).allow(Instant::now(), interval) {
                        out.push(UiEvent::ToggleWindow);
                    }
                }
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

/// Show or hide a window of this process.
///
/// # Safety
/// `hwnd` must be a live window handle.
pub(crate) unsafe fn show_window(hwnd: HWND, visible: bool) {
    // SAFETY: the caller's promise about the handle
    unsafe {
        let step = show_step(visible, IsIconic(hwnd) != 0);
        ShowWindow(hwnd, match step {
            ShowStep::Hide => SW_HIDE,
            ShowStep::Restore => SW_RESTORE,
            ShowStep::Show => SW_SHOW,
        });
        if step != ShowStep::Hide {
            SetForegroundWindow(hwnd);
        }
    }
}

/// The monitor a physical screen point is on: its number (the handle) and its scale.
pub(crate) fn monitor_at(x: i32, y: i32) -> Option<(u64, f32)> {
    // SAFETY: plain values in, a handle that is only passed back to the system
    let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) };
    if monitor.is_null() {
        return None;
    }
    let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
    // SAFETY: two valid places for the answers
    let ok = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) } == 0;
    (ok && dpi_x > 0).then(|| (monitor as usize as u64, dpi_x as f32 / 96.0))
}
