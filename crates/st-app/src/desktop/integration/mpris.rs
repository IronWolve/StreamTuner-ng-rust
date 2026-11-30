//! The media keys on Linux: this app as a media player on the session bus (the MPRIS interfaces). That is how the
//! desktop's media keys, the shell's now-playing widget and command-line controllers reach it, on X11 and Wayland alike.
//! Play and Pause are sent as explicit intents; the window applies them to what the player is doing at that moment
//! (Play does nothing while a station plays, Pause does nothing while stopped), because the state kept here is up to a
//! second old.
//! No stream address is ever published: only the station name and the announced track.

use super::linux::{push, Inbox};
use super::rules::volume_percent;
use super::{MediaKey, Playback, UiEvent};
use st_core::identity::{APP_ID, APP_NAME};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use zbus::connection::Builder;
use zbus::{Connection, ObjectPath, OwnedVariant, Variant, interface};

const PATH: &str = "/org/mpris/MediaPlayer2";
const NO_TRACK: &str = "/org/mpris/MediaPlayer2/TrackList/NoTrack";

#[derive(Default)]
struct Shared {
    pb: Playback,
    /// Bumped whenever the announced track changes, so each one gets its own track id.
    serial: u64,
}

type State = Arc<Mutex<Shared>>;

fn lock(s: &State) -> std::sync::MutexGuard<'_, Shared> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

/// Title, artists and album as a shell shows them. A station that announces "Artist - Title" is split; any other
/// announcement is the title with the station as the artist; with nothing announced the station is the title.
pub(super) fn fields(pb: &Playback) -> (String, Vec<String>, String) {
    let (station, track) = (pb.station.trim(), pb.track.trim());
    if track.is_empty() {
        return (station.to_string(), Vec::new(), String::new());
    }
    match track.split_once(" - ") {
        Some((artist, title)) if !artist.trim().is_empty() && !title.trim().is_empty() => (title.trim().to_string(), vec![artist.trim().to_string()], station.to_string()),
        _ => (track.to_string(), if station.is_empty() { Vec::new() } else { vec![station.to_string()] }, station.to_string()),
    }
}

pub(super) fn status(pb: &Playback) -> &'static str {
    if pb.playing { "Playing" } else { "Stopped" }
}

fn owned(v: Variant<'_>) -> Option<OwnedVariant> {
    OwnedVariant::try_from(v).ok()
}

fn metadata(s: &Shared) -> HashMap<String, OwnedVariant> {
    let mut m = HashMap::new();
    if !s.pb.playing {
        if let Some(v) = ObjectPath::try_from(NO_TRACK).ok().and_then(|p| owned(Variant::ObjectPath(p))) {
            m.insert("mpris:trackid".to_string(), v);
        }
        return m;
    }
    let (title, artists, album) = fields(&s.pb);
    if let Some(v) = ObjectPath::try_from(format!("/org/mpris/MediaPlayer2/Track/{}", s.serial)).ok().and_then(|p| owned(Variant::ObjectPath(p))) {
        m.insert("mpris:trackid".to_string(), v);
    }
    if !title.is_empty() {
        m.extend(owned(Variant::from(title)).map(|v| ("xesam:title".to_string(), v)));
    }
    if !artists.is_empty() {
        m.extend(owned(Variant::from(artists)).map(|v| ("xesam:artist".to_string(), v)));
    }
    if !album.is_empty() {
        m.extend(owned(Variant::from(album)).map(|v| ("xesam:album".to_string(), v)));
    }
    m
}

struct Root {
    inbox: Inbox,
}

#[interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    fn raise(&self) {
        push(&self.inbox, UiEvent::ShowWindow);
    }

    fn quit(&self) {
        push(&self.inbox, UiEvent::Quit);
    }

    #[zbus(property)]
    fn can_quit(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_raise(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn identity(&self) -> String {
        APP_NAME.to_string()
    }

    #[zbus(property)]
    fn desktop_entry(&self) -> String {
        APP_ID.to_string()
    }

    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

struct Player {
    inbox: Inbox,
    state: State,
}

#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    fn next(&self) {
        push(&self.inbox, UiEvent::Media(MediaKey::Next));
    }

    fn previous(&self) {
        push(&self.inbox, UiEvent::Media(MediaKey::Prev));
    }

    fn pause(&self) {
        push(&self.inbox, UiEvent::Pause);
    }

    fn play_pause(&self) {
        push(&self.inbox, UiEvent::Media(MediaKey::PlayPause));
    }

    fn stop(&self) {
        push(&self.inbox, UiEvent::Media(MediaKey::Stop));
    }

    fn play(&self) {
        push(&self.inbox, UiEvent::Play);
    }

    // a live stream has no position
    fn seek(&self, _offset: i64) {}

    fn set_position(&self, _track_id: ObjectPath<'_>, _position: i64) {}

    // stations are chosen in the window; a stream address handed in from outside is not played
    fn open_uri(&self, _uri: &str) {}

    #[zbus(property)]
    fn playback_status(&self) -> String {
        status(&lock(&self.state).pb).to_string()
    }

    #[zbus(property)]
    fn loop_status(&self) -> String {
        "None".to_string()
    }

    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn shuffle(&self) -> bool {
        false
    }

    // the volume setting; muting is the app's own switch and leaves it as it is
    #[zbus(property)]
    fn volume(&self) -> f64 {
        f64::from(lock(&self.state).pb.volume) / 100.0
    }

    #[zbus(property)]
    fn set_volume(&mut self, level: f64) {
        let Some(percent) = volume_percent(level) else { return };
        lock(&self.state).pb.volume = percent;
        push(&self.inbox, UiEvent::SetVolume(percent));
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedVariant> {
        metadata(&lock(&self.state))
    }

    #[zbus(property)]
    fn position(&self) -> i64 {
        0
    }

    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn can_control(&self) -> bool {
        true
    }
}

/// The player on the session bus; it goes away with this value (or the process).
pub(super) struct Service {
    conn: Connection,
    state: State,
}

impl Service {
    /// Claim the player name. A second copy of the app (another data folder) gets a name of its own, as the
    /// specification asks: a name that is taken is neither taken over nor given up when someone else asks. `None` when
    /// there is no session bus: the media keys are then simply absent.
    pub fn start(inbox: Inbox) -> Option<Service> {
        let state = State::default();
        for name in [format!("org.mpris.MediaPlayer2.{APP_ID}"), format!("org.mpris.MediaPlayer2.{APP_ID}.instance{}", std::process::id())] {
            let built = zbus::block_on(
                Builder::session()
                    .replace_existing_names(false)
                    .allow_name_replacements(false)
                    .name(name.as_str())
                    .serve_at(PATH, Root { inbox: inbox.clone() })
                    .serve_at(PATH, Player { inbox: inbox.clone(), state: state.clone() })
                    .build(),
            );
            if let Ok(conn) = built {
                return Some(Service { conn, state });
            }
        }
        None
    }

    /// True once the bus connection is gone (the bus quit or the socket failed); the name is lost with it.
    pub fn is_closed(&self) -> bool {
        self.conn.is_closed()
    }

    /// Record what plays now and tell listeners what changed: the status and the metadata, or the volume.
    pub fn set_playback(&self, pb: &Playback) {
        let (track_changed, volume_changed) = {
            let mut s = lock(&self.state);
            let track_changed = s.pb.track != pb.track || s.pb.station != pb.station || s.pb.playing != pb.playing;
            let volume_changed = s.pb.volume != pb.volume;
            if track_changed {
                s.serial += 1;
            }
            s.pb = pb.clone();
            (track_changed, volume_changed)
        };
        zbus::block_on(async {
            let Ok(iface) = self.conn.object_server().interface::<_, Player>(PATH).await else { return };
            let guard = iface.get().await;
            let emitter = iface.signal_emitter();
            if track_changed {
                let _ = guard.playback_status_changed(emitter).await;
                let _ = guard.metadata_changed(emitter).await;
            }
            if volume_changed {
                let _ = guard.volume_changed(emitter).await;
            }
        });
    }
}
