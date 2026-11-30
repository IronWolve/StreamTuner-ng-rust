//! Linux desktop integration: the tray talks the status-notifier protocol and the media keys arrive as a media-player
//! service (`mpris.rs`), both over the session bus. The desktop draws the tray menu, so its colours and fonts are the
//! desktop's. One worker thread owns the bus work, so the window never waits on D-Bus: it queues commands and drains
//! the events the bus produced. A tray exists only while a host has accepted it: with no tray host (some desktops ship
//! none) or no session bus the window works without one, close-to-tray is unavailable, and the worker tries again now
//! and then, so a host that starts later is picked up.

use super::rules::{markup_safe, tooltip};
use super::{clip60, mpris, show_pop_up, FavoriteEntry, Playback, UiEvent};
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{MenuItem, StandardItem, SubMenu};
use ksni::{Icon, OfflineReason, Status, ToolTip, Tray};
use st_core::identity::{APP_ID, APP_NAME};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Events the bus produced, waiting for the window's next poll.
pub(super) type Inbox = Arc<Mutex<Vec<UiEvent>>>;

pub(super) fn push(inbox: &Inbox, ev: UiEvent) {
    inbox.lock().unwrap_or_else(|e| e.into_inner()).push(ev);
}

/// Pixel sizes offered to the host, which picks the one that fits its panel.
const ICON_SIZES: [u32; 5] = [16, 22, 24, 32, 48];
/// How long to wait before looking for a tray host again after a failure.
const RETRY_EVERY: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 30 });
/// Backoff before respawning a tray handle after a disconnect or registration failure.
const RESPAWN_AFTER: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 });
/// The favourites submenu lists this many stations.
const FAVORITES_SHOWN: usize = 25;

/// Cached capability of the session's notification service: 0 unknown, 1 plain text, 2 body-markup.
static MARKUP_CAP: AtomicU8 = AtomicU8::new(0);

/// Menu text: an underscore would mark an access key, so a literal one is doubled.
fn plain(s: &str) -> String {
    s.replace('_', "__")
}

/// The text of a pop-up as this desktop's service should be given it.
fn pop_up_body(body: &str, reads_markup: bool) -> String {
    if reads_markup { markup_safe(body) } else { body.to_string() }
}

/// Whether the session's notification service interprets markup; cached after the first successful query.
fn reads_markup() -> bool {
    match MARKUP_CAP.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => match notify_rust::get_capabilities() {
            Ok(all) => {
                let supports = all.iter().any(|c| c == "body-markup");
                MARKUP_CAP.store(if supports { 2 } else { 1 }, Ordering::Relaxed);
                supports
            }
            Err(_) => true,
        },
    }
}

/// A pop-up on the calling thread. A service that reads markup in the text gets the text with the markup signs escaped.
pub(super) fn pop_up_now(title: &str, body: &str) {
    let markup = reads_markup();
    if !show_pop_up(title, &pop_up_body(body, markup)) {
        // notification daemon may have gone away or restarted; re-check capabilities next time
        MARKUP_CAP.store(0, Ordering::Relaxed);
    }
}

fn pixmaps(key: &str, muted: bool) -> Vec<Icon> {
    st_ui::trayicon::glyph_muted_sizes(key, &ICON_SIZES, muted)
        .into_iter()
        .map(|img| {
            let (width, height) = (img.width() as i32, img.height() as i32);
            // the protocol wants ARGB32, network byte order
            Icon { width, height, data: img.pixels().flat_map(|p| [p[3], p[0], p[1], p[2]]).collect() }
        })
        .collect()
}

struct StTray {
    inbox: Inbox,
    up: Arc<AtomicBool>,
    pixmaps: Vec<Icon>,
    text: String,
    /// The announced song, for the tooltip.
    track: String,
    favs: Vec<FavoriteEntry>,
    muted: bool,
}

impl StTray {
    fn item(label: &str, icon: &str, ev: UiEvent) -> MenuItem<StTray> {
        StandardItem { label: label.to_string(), icon_name: icon.to_string(), activate: Box::new(move |t: &mut StTray| push(&t.inbox, ev.clone())), ..Default::default() }.into()
    }
}

impl Tray for StTray {
    fn id(&self) -> String {
        APP_ID.to_string()
    }

    fn title(&self) -> String {
        APP_NAME.to_string()
    }

    fn status(&self) -> Status {
        Status::Active
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        self.pixmaps.clone()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip { title: tooltip(&self.track, self.muted), ..Default::default() }
    }

    /// A click toggles the window; other clicks are ignored.
    fn activate(&mut self, _x: i32, _y: i32) {
        push(&self.inbox, UiEvent::ToggleWindow);
    }

    /// The menu of plan 4.17: the now-playing line, Play / Stop, Stop, Mute, Favorites, Show / Hide, Quit.
    fn menu(&self) -> Vec<MenuItem<StTray>> {
        let line = if self.text.is_empty() { "Stopped".to_string() } else { clip60(&self.text) };
        let favorites: Vec<MenuItem<StTray>> = if self.favs.is_empty() {
            vec![StandardItem { label: "(none yet)".into(), enabled: false, ..Default::default() }.into()]
        } else {
            self.favs.iter().take(FAVORITES_SHOWN).map(|favorite| StTray::item(&plain(&if favorite.title.is_empty() { "?".to_string() } else { clip60(&favorite.title) }), "", UiEvent::Favorite(favorite.url.clone()))).collect()
        };
        vec![
            StandardItem { label: plain(&line), enabled: false, icon_name: "audio-x-generic".into(), ..Default::default() }.into(),
            MenuItem::Separator,
            StTray::item("Play / Stop", "media-playback-start", UiEvent::PlayStop),
            StTray::item("Stop", "media-playback-stop", UiEvent::Stop),
            StTray::item(if self.muted { "Unmute" } else { "Mute" }, if self.muted { "audio-volume-muted" } else { "audio-volume-high" }, UiEvent::ToggleMute),
            MenuItem::Separator,
            SubMenu { label: "Favorites".into(), icon_name: "emblem-favorite".into(), submenu: favorites, ..Default::default() }.into(),
            MenuItem::Separator,
            StTray::item("Show / Hide", "view-restore", UiEvent::ToggleWindow),
            StTray::item("Quit", "application-exit", UiEvent::Quit),
        ]
    }

    // the host went away: nothing can bring the window back from the tray until it returns.
    // On a registration or bus error, stop the task so the worker respawns a clean connection after backoff.
    fn watcher_offline(&self, reason: OfflineReason) -> bool {
        self.up.store(false, Ordering::Relaxed);
        matches!(reason, OfflineReason::No)
    }

    fn watcher_online(&self) {
        self.up.store(true, Ordering::Relaxed);
    }
}

enum Cmd {
    Visible(bool),
    Icon(String),
    Text(String),
    Tooltip(String),
    Favorites(Vec<FavoriteEntry>),
    Playback(Playback),
    Muted(bool),
}

struct Wanted {
    visible: bool,
    icon: String,
    text: String,
    track: String,
    favs: Vec<FavoriteEntry>,
    muted: bool,
}

pub struct Platform {
    tx: Sender<Cmd>,
    inbox: Inbox,
    up: Arc<AtomicBool>,
}

impl Platform {
    pub fn new(icon_key: &str, visible: bool) -> Platform {
        let (tx, rx) = channel();
        let inbox = Inbox::default();
        let up = Arc::new(AtomicBool::new(false));
        let wanted = Wanted { visible, icon: icon_key.to_string(), text: String::new(), track: String::new(), favs: Vec::new(), muted: false };
        let (i2, u2) = (inbox.clone(), up.clone());
        let _ = std::thread::Builder::new().name("desktop-bus".into()).spawn(move || run(rx, wanted, i2, u2));
        Platform { tx, inbox, up }
    }

    /// True while a tray host has accepted the icon (close-to-tray needs this).
    pub fn has_tray(&self) -> bool {
        self.up.load(Ordering::Relaxed)
    }

    pub fn set_visible(&self, v: bool) {
        let _ = self.tx.send(Cmd::Visible(v));
    }

    pub fn set_icon(&self, key: &str) {
        let _ = self.tx.send(Cmd::Icon(key.to_string()));
    }

    pub fn set_now_playing(&self, text: &str) {
        let _ = self.tx.send(Cmd::Text(text.to_string()));
    }

    pub fn set_tooltip(&self, track: &str) {
        let _ = self.tx.send(Cmd::Tooltip(track.to_string()));
    }

    /// A pop-up, on the bounded notification worker thread.
    pub fn notify(&self, title: &str, body: &str) {
        let (title, body) = (title.to_string(), body.to_string());
        let _ = super::dispatch_notify(Box::new(move || pop_up_now(&title, &body)));
    }

    pub fn set_favorites(&self, titles: &[FavoriteEntry]) {
        let _ = self.tx.send(Cmd::Favorites(titles.to_vec()));
    }

    pub fn set_playback(&self, pb: &Playback) {
        let _ = self.tx.send(Cmd::Playback(pb.clone()));
    }

    pub fn set_muted(&self, on: bool) {
        let _ = self.tx.send(Cmd::Muted(on));
    }

    pub fn poll(&self) -> Vec<UiEvent> {
        std::mem::take(&mut *self.inbox.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

fn run(rx: Receiver<Cmd>, mut want: Wanted, inbox: Inbox, up: Arc<AtomicBool>) {
    let mut media = mpris::Service::start(inbox.clone());
    // like the tray, the media service is looked for again when it could not start or the bus went away
    let mut media_retry_at = Instant::now() + RETRY_EVERY;
    // the newest playback state, handed to a media service that comes up late
    let mut playback = Playback::default();
    let mut tray: Option<Handle<StTray>> = None;
    let mut retry_at = Instant::now();
    let mut offline_since: Option<Instant> = None;
    loop {
        let first = match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(c) => Some(c),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let (mut icon_dirty, mut text_dirty, mut track_dirty, mut favs_dirty, mut muted_dirty, mut pb_dirty) = (false, false, false, false, false, false);
        for cmd in first.into_iter().chain(rx.try_iter()) {
            match cmd {
                Cmd::Visible(v) => want.visible = v,
                Cmd::Icon(k) => {
                    want.icon = k;
                    icon_dirty = true;
                }
                Cmd::Text(s) => {
                    want.text = s;
                    text_dirty = true;
                }
                Cmd::Tooltip(s) => {
                    want.track = s;
                    track_dirty = true;
                }
                Cmd::Favorites(f) => {
                    want.favs = f;
                    favs_dirty = true;
                }
                Cmd::Playback(pb) => {
                    playback = pb;
                    pb_dirty = true;
                }
                Cmd::Muted(on) => {
                    want.muted = on;
                    icon_dirty = true;
                    muted_dirty = true;
                }
            }
        }
        let mut update_failed = false;
        let tray_dirty = icon_dirty || text_dirty || track_dirty || favs_dirty || muted_dirty;
        if tray_dirty && want.visible {
            if let Some(h) = &tray {
                let px = icon_dirty.then(|| pixmaps(&want.icon, want.muted));
                let text = text_dirty.then(|| want.text.clone());
                let track = track_dirty.then(|| want.track.clone());
                let favs = favs_dirty.then(|| want.favs.clone());
                let muted = muted_dirty.then_some(want.muted);
                if h.update(move |t| {
                    if let Some(px) = px {
                        t.pixmaps = px;
                    }
                    if let Some(text) = text {
                        t.text = text;
                    }
                    if let Some(track) = track {
                        t.track = track;
                    }
                    if let Some(favs) = favs {
                        t.favs = favs;
                    }
                    if let Some(muted) = muted {
                        t.muted = muted;
                    }
                })
                .is_none()
                {
                    update_failed = true;
                }
            }
        }
        if pb_dirty {
            if let Some(m) = &media {
                m.set_playback(&playback);
            }
        }
        if media.as_ref().is_some_and(|m| m.is_closed()) {
            media = None;
            media_retry_at = Instant::now() + RETRY_EVERY;
            // the session bus disconnected: tear down the tray handle too so it reconnects with the media service
            if let Some(h) = tray.take() {
                h.shutdown().wait();
            }
            up.store(false, Ordering::Relaxed);
            offline_since = None;
            retry_at = Instant::now() + RESPAWN_AFTER;
        }
        if media.is_none() && Instant::now() >= media_retry_at {
            media = mpris::Service::start(inbox.clone());
            match &media {
                Some(m) => m.set_playback(&playback),
                None => media_retry_at = Instant::now() + RETRY_EVERY,
            }
        }
        let stuck_offline = if tray.is_some() && !up.load(Ordering::Relaxed) {
            let since = *offline_since.get_or_insert_with(Instant::now);
            since.elapsed() >= RETRY_EVERY
        } else {
            offline_since = None;
            false
        };
        if update_failed || stuck_offline || tray.as_ref().is_some_and(|h| h.is_closed()) {
            if let Some(h) = tray.take() {
                h.shutdown().wait();
            }
            up.store(false, Ordering::Relaxed);
            offline_since = None;
            retry_at = Instant::now() + RESPAWN_AFTER;
        }
        if !want.visible {
            if let Some(h) = tray.take() {
                h.shutdown().wait();
                up.store(false, Ordering::Relaxed);
                offline_since = None;
            }
        } else if tray.is_none() && Instant::now() >= retry_at {
            let t = StTray { inbox: inbox.clone(), up: up.clone(), pixmaps: pixmaps(&want.icon, want.muted), text: want.text.clone(), track: want.track.clone(), favs: want.favs.clone(), muted: want.muted };
            match t.spawn() {
                Ok(h) => {
                    tray = Some(h);
                    up.store(true, Ordering::Relaxed);
                    offline_since = None;
                }
                Err(_) => retry_at = Instant::now() + RETRY_EVERY,
            }
        }
    }
    if let Some(h) = tray {
        h.shutdown().wait();
    }
}

#[cfg(test)]
include!("linux.tests.rs");
