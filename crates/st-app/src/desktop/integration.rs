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
pub(crate) mod rules;
#[cfg(windows)]
mod windows;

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
    /// The volume setting, 0 to 100.
    pub volume: u8,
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
    /// The tray menu's Play / Stop entry where the desktop draws the menu.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    PlayStop,
    /// A media player's explicit Play: start the selected station unless one plays or connects. Unlike `PlayStop` it is
    /// never a toggle, so a second Play (or one that follows a click on the Play button) cannot stop what the first started.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Play,
    /// The tray card's "Play last station": resume the last played station directly (falling back to the selected row).
    PlayLast,
    /// A media player's explicit Pause: stop a station that plays or connects, do nothing when stopped.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Pause,
    Stop,
    /// The tray's Mute / Unmute row, and the mute key.
    ToggleMute,
    /// A media controller set the volume (percent).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    SetVolume(u8),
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

#[cfg(windows)]
use windows as sys;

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
        pub fn set_tooltip(&self, _track: &str) {}
        pub fn notify(&self, title: &str, body: &str) {
            super::system_pop_up(title.to_string(), body.to_string());
        }
        pub fn set_favorites(&self, _titles: &[FavoriteEntry]) {}
        pub fn set_playback(&self, _pb: &Playback) {}
        pub fn poll(&self) -> Vec<UiEvent> {
            Vec::new()
        }
    }
}

type NotifyTask = Box<dyn FnOnce() + Send + 'static>;

/// Single bounded worker thread for OS pop-ups: a stalled notification daemon drops excess pop-ups
/// instead of spawning unbounded threads and sockets.
struct NotifyQueue {
    tx: Option<std::sync::mpsc::SyncSender<NotifyTask>>,
}

impl NotifyQueue {
    fn start(cap: usize) -> NotifyQueue {
        let (tx, rx) = std::sync::mpsc::sync_channel::<NotifyTask>(cap);
        let ok = std::thread::Builder::new()
            .name("notify".into())
            .spawn(move || {
                while let Ok(task) = rx.recv() {
                    task();
                }
            })
            .is_ok();
        NotifyQueue { tx: ok.then_some(tx) }
    }

    fn send(&self, task: NotifyTask) -> bool {
        self.tx.as_ref().is_some_and(|tx| tx.try_send(task).is_ok())
    }
}

fn dispatch_notify(job: NotifyTask) -> bool {
    static WORKER: std::sync::OnceLock<NotifyQueue> = std::sync::OnceLock::new();
    WORKER.get_or_init(|| NotifyQueue::start(4)).send(job)
}

/// An OS pop-up for five seconds, handed to the system's notification service on the bounded worker thread.
#[cfg(not(target_os = "linux"))]
fn system_pop_up(title: String, body: String) {
    let _ = dispatch_notify(Box::new(move || pop_up_now(&title, &body)));
}

/// The same pop-up, on the calling thread.
#[cfg(not(target_os = "linux"))]
fn pop_up_now(title: &str, body: &str) {
    let _ = show_pop_up(title, body);
}

fn show_pop_up(title: &str, body: &str) -> bool {
    notify_rust::Notification::new()
        .appname(st_core::identity::APP_NAME)
        .summary(title)
        .body(body)
        .timeout(notify_rust::Timeout::Milliseconds(5000))
        .show()
        .is_ok()
}

/// A failure to start, shown as a pop-up too when no console reads the message: opened from a menu or a file manager
/// the program would otherwise end without a word. Waits a moment for the hand-over, since the program ends next.
#[cfg(not(windows))]
pub fn show_failed_start(text: &str, console: bool) {
    if console {
        return;
    }
    let text = text.to_string();
    let (done, wait) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new().name("notify".into()).spawn(move || {
        #[cfg(target_os = "linux")]
        linux::pop_up_now(st_core::identity::APP_NAME, &text);
        #[cfg(not(target_os = "linux"))]
        pop_up_now(st_core::identity::APP_NAME, &text);
        let _ = done.send(());
    });
    let _ = wait.recv_timeout(std::time::Duration::from_secs(3));
}

pub(crate) struct Integration {
    /// None for the window check: no tray icon, no media keys, nothing on the session bus, no pop-ups.
    p: Option<sys::Platform>,
    queue: Queue,
    visible: bool,
    icon: String,
    text: String,
    track: String,
    favs: Vec<FavoriteEntry>,
    playback: Playback,
    muted: bool,
}

impl Integration {
    pub fn new(enabled: bool, icon_key: &str) -> Integration {
        Integration::on(Some(sys::Platform::new(icon_key, enabled)), enabled, icon_key)
    }

    /// An integration that reaches nothing of the desktop.
    pub fn none() -> Integration {
        Integration::on(None, false, "")
    }

    fn on(p: Option<sys::Platform>, enabled: bool, icon_key: &str) -> Integration {
        Integration { p, queue: Queue::default(), visible: enabled, icon: icon_key.to_string(), text: String::new(), track: String::new(), favs: Vec::new(), playback: Playback::default(), muted: false }
    }

    /// Tell the media-player service and the tray menu what is playing; cheap when nothing changed.
    pub fn set_playback(&mut self, pb: Playback) {
        if pb != self.playback {
            if let Some(p) = &self.p {
                p.set_playback(&pb);
            }
            self.playback = pb;
        }
    }

    /// True when a tray icon exists and is shown (close-to-tray needs this).
    pub fn tray_visible(&self) -> bool {
        self.p.as_ref().is_some_and(|p| p.has_tray()) && self.visible
    }

    /// Show a pop-up; it never disturbs playback.
    pub fn notify(&self, title: &str, body: &str) {
        if let Some(p) = &self.p {
            p.notify(title, body);
        }
    }

    /// Bring the tray in line with the settings and what is playing; cheap when nothing changed. `now_playing` is the
    /// menu's first line, `track` the announced song the tooltip shows (empty when there is none).
    pub fn sync(&mut self, enabled: bool, icon_key: &str, now_playing: &str, track: &str, favorites: &[FavoriteEntry], muted: bool) {
        let Some(p) = &self.p else { return };
        if enabled != self.visible {
            self.visible = enabled;
            p.set_visible(enabled);
        }
        if icon_key != self.icon {
            self.icon = icon_key.to_string();
            p.set_icon(icon_key);
        }
        if muted != self.muted {
            self.muted = muted;
            p.set_muted(muted);
        }
        if now_playing != self.text {
            self.text = now_playing.to_string();
            p.set_now_playing(now_playing);
        }
        if track != self.track {
            self.track = track.to_string();
            p.set_tooltip(track);
        }
        if favorites != self.favs.as_slice() {
            self.favs = favorites.to_vec();
            p.set_favorites(&self.favs);
        }
    }

    pub fn poll(&self) -> Vec<UiEvent> {
        let mut out = self.p.as_ref().map(|p| p.poll()).unwrap_or_default();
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
    // the trait method: the window also has an inherent `window_handle` of its own kind
    let Ok(h) = HasWindowHandle::window_handle(window) else { return };
    let RawWindowHandle::Win32(w) = h.as_raw() else { return };
    // SAFETY: the handle belongs to this live window
    unsafe { windows::show_window(w.hwnd.get() as windows_sys::Win32::Foundation::HWND, visible) }
    if visible {
        window.activate_window();
    }
}

/// The monitor a physical screen point is on (its number and scale); `None` where the toolkit's own scale serves.
pub(crate) fn monitor_at(x: i32, y: i32) -> Option<(u64, f32)> {
    #[cfg(windows)]
    return windows::monitor_at(x, y);
    #[cfg(not(windows))]
    {
        let _ = (x, y);
        None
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
