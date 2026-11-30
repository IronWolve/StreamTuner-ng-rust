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
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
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
    tray_uid: Arc<AtomicU32>,
    alive: Arc<AtomicBool>,
    _hotkeys: Option<GlobalHotKeyManager>,
    keys: HashMap<u32, MediaKey>,
}

impl Drop for Platform {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
    }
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
        Platform {
            tray,
            look: Mutex::new(look),
            clicks: Mutex::default(),
            tray_uid: Arc::new(AtomicU32::new(0)),
            alive: Arc::new(AtomicBool::new(true)),
            _hotkeys: hotkeys,
            keys,
        }
    }

    fn look(&self) -> std::sync::MutexGuard<'_, Look> {
        self.look.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn apply_icon(&self, key: &str, muted: bool) {
        let Some(t) = &self.tray else { return };
        if let Some(i) = icon(key, muted) {
            if t.set_icon(Some(i)).is_err() {
                self.tray_uid.store(0, Ordering::Relaxed);
            }
        }
    }

    fn apply_tooltip(&self, track: &str, muted: bool) {
        let Some(t) = &self.tray else { return };
        if t.set_tooltip(Some(tooltip(track, muted))).is_err() {
            self.tray_uid.store(0, Ordering::Relaxed);
        }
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
        let muted = {
            let mut look = self.look();
            look.key = key.to_string();
            look.muted
        };
        self.apply_icon(key, muted);
    }

    pub fn set_muted(&self, on: bool) {
        let (key, track) = {
            let mut look = self.look();
            look.muted = on;
            (look.key.clone(), look.track.clone())
        };
        self.apply_icon(&key, on);
        self.apply_tooltip(&track, on);
    }

    pub fn set_tooltip(&self, track: &str) {
        let muted = {
            let mut look = self.look();
            look.track = track.to_string();
            look.muted
        };
        self.apply_tooltip(track, muted);
    }

    // the menu is drawn by the app from the window's own copy of these
    pub fn set_now_playing(&self, _text: &str) {}
    pub fn set_favorites(&self, _titles: &[FavoriteEntry]) {}
    pub fn set_playback(&self, _pb: &Playback) {}

    /// Show a pop-up: from the tray icon on the bounded worker thread, or through the system's service while there is no
    /// icon to show it from.
    pub fn notify(&self, title: &str, body: &str) {
        let from = pop_up_from(self.tray.is_some(), self.look().visible);
        let Some(tray) = self.tray.as_ref().filter(|_| from == PopUpFrom::TrayIcon) else {
            super::system_pop_up(title.to_string(), body.to_string());
            return;
        };
        let hwnd = tray.window_handle() as usize;
        let uid = self.tray_uid.clone();
        let alive = self.alive.clone();
        let (title, body) = (title.to_string(), body.to_string());
        let _ = super::dispatch_notify(Box::new(move || notify_tray_icon(hwnd, &uid, &alive, &title, &body)));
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

/// Show a tray-icon pop-up off the UI thread, caching the discovered icon id and falling back to the system's service
/// if the shell rejects the request.
fn notify_tray_icon(hwnd: usize, uid_cache: &AtomicU32, alive: &AtomicBool, title: &str, body: &str) {
    if !alive.load(Ordering::Acquire) {
        return;
    }
    let (title_w, body_w) = pop_up_fields(title, body);
    // SAFETY: the structure is plain data, and all zero is a valid value of it
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd as HWND;
    data.uFlags = NIF_INFO;
    data.dwInfoFlags = NIIF_NONE | NIIF_RESPECT_QUIET_TIME;
    data.szInfoTitle = title_w;
    data.szInfo = body_w;
    let cached = uid_cache.load(Ordering::Relaxed);
    let ok = if cached != 0 {
        data.uID = cached;
        // SAFETY: a complete structure that names a window of this process
        let hit = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) != 0 };
        if !hit {
            uid_cache.store(0, Ordering::Relaxed);
        }
        hit
    } else {
        // The icon's number is not told to us; probe a small range once and cache on hit.
        let mut found = false;
        for id in 1..=8 {
            data.uID = id;
            // SAFETY: a complete structure that names a window of this process
            if unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) != 0 } {
                uid_cache.store(id, Ordering::Relaxed);
                found = true;
                break;
            }
        }
        found
    };
    if !ok && alive.load(Ordering::Acquire) {
        super::pop_up_now(title, body);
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
