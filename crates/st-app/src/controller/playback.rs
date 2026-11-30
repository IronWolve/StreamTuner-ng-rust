//! Playback (plan 5.5, D53, D57): the phase of the station on the player line, what the engine holds meanwhile, the
//! lookup of a station's address, the tries after a drop and the 1 s poll that follows the station that plays.

use super::*;

mod follow;

/// Where the station on the player line stands (plan 5.5).
enum Phase {
    Stopped,
    /// Its address is being looked up; the engine has not been given it. `retry`: this is a try after a drop (D57).
    Resolving { retry: bool },
    /// The engine has been given it and has not opened it yet. `original` is the row as picked, which History records.
    Connecting { original: Row, since: Instant },
    /// The engine opened it. `since` is when it was given to the engine; `heard_since` is when sound was first heard for this generation.
    Playing { since: Instant, heard_since: Option<Instant> },
    /// It dropped after it had sound and is started again at `due`.
    Waiting { due: Instant },
}

/// A station the engine holds while another one has the player line: it gets the line back when the other one never
/// replaces it in the engine.
struct Held {
    station: Playing,
    text: String,
    /// `Connecting` or `Playing`.
    phase: Phase,
    heard: bool,
    retriable: bool,
    retries: u8,
    codec: String,
}

/// The playback state. Two numbers tell late answers apart: `lookup_gen` names the newest request (a lookup answers
/// with the one it was started under), `engine_gen` is the one the engine was last given a station under (its
/// snapshot carries it). A pick that is still being looked up moves only the first, so the station the engine holds
/// can still open, be recorded and take the line back.
pub(super) struct Playback {
    phase: Phase,
    pub(super) lookup_gen: u64,
    engine_gen: u64,
    /// While `Resolving`: the station the engine holds. While `Connecting`: the opened station a refused switch
    /// leaves playing (D53). Otherwise none.
    held: Option<Held>,
    /// The station on the line has produced sound, so a drop may be tried again.
    heard: bool,
    /// The resolved URL handed to the engine is a network stream eligible for auto-reconnect.
    retriable: bool,
    /// How many times the current drop has been tried again (0 to 5).
    retries: u8,
    /// Normalized codec name of the playing stream, for the stable tray line.
    codec: String,
    /// The audio engine was still starting when last looked at; `sync_engine` watches until it is up or has failed.
    engine_starting: bool,
}

impl Playback {
    pub(super) fn new(engine_starting: bool) -> Playback {
        Playback { phase: Phase::Stopped, lookup_gen: 0, engine_gen: 0, held: None, heard: false, retriable: false, retries: 0, codec: String::new(), engine_starting }
    }

    pub(super) fn is_playing(&self) -> bool {
        matches!(self.phase, Phase::Playing { .. })
    }

    pub(super) fn has_live_track(&self) -> bool {
        matches!(self.phase, Phase::Playing { .. } | Phase::Waiting { .. })
    }

    pub(super) fn codec(&self) -> &str {
        &self.codec
    }
}

/// Seconds a dropped stream waits before each of its five tries (D57).
const RETRY_DELAYS_MS: [u64; 5] = [2_000, 4_000, 8_000, 15_000, 30_000];

fn retriable_stream(url: &str) -> bool {
    let u = url.to_ascii_lowercase();
    u.starts_with("http://") || u.starts_with("https://") || u.starts_with("icy://") || u.starts_with("mmsh://")
}

/// What the status line says when a station has ended for good; the flag is "this is an error" (plan 5.5, D57).
fn end_text(reason: &str, exhausted: bool) -> (String, bool) {
    if reason.is_empty() {
        return ("Playback ended".into(), false);
    }
    let extra = if exhausted { " - press Play to try again" } else { "" };
    (format!("\u{26a0} Stream unavailable: {reason}{extra}"), true)
}

/// Why the engine is not playing: its own failure when it has gone, else the stream's error.
fn stream_error(snap: &st_player::Snapshot) -> &str {
    if snap.state == EngineState::Failed { &snap.engine_error } else { &snap.error }
}

impl Controller {
    /// While the audio engine starts, watch for its answer. When it has failed: show the label and the status once, and
    /// a station that was queued behind the start fails like any failed play. True when something on screen changed.
    pub(super) fn sync_engine(&mut self) -> bool {
        if !self.pb.engine_starting {
            return false;
        }
        let snap = self.d.player.snapshot();
        match snap.state {
            EngineState::Starting => false,
            EngineState::Ready => {
                self.pb.engine_starting = false;
                false
            }
            EngineState::Failed => {
                self.pb.engine_starting = false;
                self.view.no_engine = Some(snap.engine_error.clone());
                // a station still being looked up reaches `start_playback` later, which then fails on its own
                let queued = !matches!(self.pb.phase, Phase::Stopped | Phase::Resolving { .. });
                self.set_status(&no_engine_text(&snap.engine_error), queued, None);
                if queued {
                    self.pb.held = None;
                    self.pb.phase = Phase::Stopped;
                    self.pb.heard = false;
                    self.pb.retriable = false;
                    self.pb.retries = 0;
                    self.pb.codec.clear();
                    self.last_np.clear();
                    self.view.playing = None;
                    self.view.player_text = "Connection failed".into();
                    self.view.stream_info.clear();
                    self.queue_presence(PresenceAction::Clear);
                }
                true
            }
        }
    }

    /// The station that has opened in the engine, whatever the player line is asking for now.
    #[cfg(feature = "desktop")]
    pub(crate) fn accepted_station(&self) -> Option<&Playing> {
        match self.pb.phase {
            Phase::Playing { .. } | Phase::Waiting { .. } => self.view.playing.as_ref(),
            Phase::Stopped => None,
            Phase::Resolving { .. } | Phase::Connecting { .. } => self.pb.held.as_ref().filter(|h| matches!(h.phase, Phase::Playing { .. })).map(|h| &h.station),
        }
    }

    pub(super) fn source_of(&self, row: &Row) -> String {
        if row.url.starts_with("audioaddict://") {
            return "audioaddict".into();
        }
        if let Some(s) = &row.source {
            if self.d.host.meta(s).is_some() {
                return s.clone();
            }
        }
        if row.url.contains("radiotime.com") && self.d.host.meta("tunein").is_some() {
            return "tunein".into();
        }
        self.view.current_service.clone().unwrap_or_default()
    }

    pub fn play(&mut self, row: &Row) {
        self.request(row, false);
    }

    /// A station is asked for: by the user, or (`retry`) as a try after a drop.
    fn request(&mut self, row: &Row, retry: bool) {
        let Some(mut row) = station_row(&row.to_value(), false, None).or_else(|| station_row(&row.to_value(), true, None)) else {
            // a try that cannot start is abandoned; a click on a bad row leaves whatever is playing
            if retry {
                self.stop();
            }
            self.set_status("\u{26a0} Unsupported station URL", true, None);
            return;
        };
        let source = self.source_of(&row);
        // the row keeps where it came from: a try, Play with nothing selected and History must not ask the service
        // that happens to be on screen later
        if row.source.is_none() && st_core::security::valid_id(&source) {
            row.source = Some(source.clone());
        }
        self.supersede(retry);
        let needs = self.meta(&source).is_some_and(|m| m.needs_resolve);
        self.view.playing = Some(Playing { row: row.clone(), source: source.clone() });
        if needs {
            self.look_up(row, source, retry);
        } else {
            self.start_playback(row.clone(), &row, retry);
        }
    }

    /// Play an Open Location URL (syntax and scheme checked only, no address gate).
    pub fn open_location(&mut self, url: &str) -> Result<(), String> {
        let url = url.trim();
        if !valid_url(url, false, false, false) {
            return Err("Enter a valid stream URL (http, https, icy or mmsh)".into());
        }
        let mut row = Row::make(&redact_url(url), url);
        row.source = Some(LOCAL.into());
        self.supersede(false);
        self.view.playing = Some(Playing { row: row.clone(), source: LOCAL.into() });
        self.start_playback(row.clone(), &row, false);
        Ok(())
    }

    /// A new request takes the player line: a running lookup is dropped, and the station the engine holds (playing, or
    /// still connecting) is kept so that a request which never reaches the engine can give the line back to it. A
    /// station that waits for a try is not playing, so it is not kept. A request by the user starts the try count anew.
    fn supersede(&mut self, retry: bool) {
        self.cancel_lookup();
        match std::mem::replace(&mut self.pb.phase, Phase::Stopped) {
            phase @ (Phase::Connecting { .. } | Phase::Playing { .. }) => {
                // an opened station under a connecting one has left the engine already; only the newer one is kept
                let text = self.view.player_text.clone();
                self.pb.held = self.view.playing.clone().map(|station| Held {
                    station,
                    text,
                    phase,
                    heard: self.pb.heard,
                    retriable: self.pb.retriable,
                    retries: self.pb.retries,
                    codec: self.pb.codec.clone(),
                });
            }
            // the station the engine holds was kept when that lookup began
            Phase::Resolving { .. } => {}
            Phase::Waiting { .. } | Phase::Stopped => self.pb.held = None,
        }
        if !retry {
            self.pb.heard = false;
            self.pb.retriable = false;
            self.pb.retries = 0;
            self.pb.codec.clear();
        }
    }

    fn cancel_lookup(&mut self) {
        self.resolve_cancel.cancel();
        self.playback.discard_pending();
        self.resolve_cancel = CancelToken::new();
        self.pb.lookup_gen += 1;
    }

    fn look_up(&mut self, row: Row, source: String, retry: bool) {
        self.pb.phase = Phase::Resolving { retry };
        self.view.player_text = format!("Resolving {}\u{2026}", row.title);
        self.set_status(&format!("Resolving {}\u{2026}", row.title), false, None);
        let host = self.d.host.clone();
        let tx = self.resolve_tx.clone();
        let cancel = self.resolve_cancel.clone();
        let lookup = self.pb.lookup_gen;
        let job = move || {
            if cancel.is_cancelled() {
                return;
            }
            let mut call = Call::new(&source, Method::ResolveUrl);
            call.row = Some(row.clone());
            call.timeout = RESOLVE_TIMEOUT;
            call.cancel = Some(cancel.clone());
            let result = call_asking_again(&host, &call, &cancel);
            if !cancel.is_cancelled() {
                let _ = tx.send(Event::Resolved { lookup, row, result });
            }
        };
        if self.playback.submit(0, job).is_err() {
            // nothing is looking the station up, so nothing may keep waiting for it
            self.not_started(retry, crate::pool::QUEUE_FULL, "Stopped");
        }
    }

    /// The answer of the lookup that is waited for.
    pub(super) fn on_resolved(&mut self, row: Row, result: st_core::CallResult<CallData>) {
        let Phase::Resolving { retry } = self.pb.phase else { return };
        self.refresh_services();
        match result.data {
            Some(CallData::Resolved(r)) if result.ok() => {
                let mut played = row.clone();
                played.url = r.url.clone();
                self.start_playback(played, &row, retry);
            }
            _ => {
                let msg = if result.message.is_empty() { "Unable to resolve station".to_string() } else { self.redact(&result.message) };
                self.not_started(retry, &format!("\u{26a0} {msg}"), "Connection failed");
            }
        }
    }

    /// Hand the station to the engine. `original` is the row as picked; `to_play` carries the address to open.
    fn start_playback(&mut self, to_play: Row, original: &Row, retry: bool) {
        let local = self.view.playing.as_ref().and_then(|p| self.meta(&p.source)).is_some_and(|m| m.local_files);
        if !valid_url(&to_play.url, false, false, local) {
            self.not_started(retry, "\u{26a0} This station did not resolve to a supported network stream", "Connection failed");
            return;
        }
        let generation = self.pb.lookup_gen;
        if !self.d.player.play(&to_play.url, local, generation) {
            let e = self.d.player.error();
            let msg = self.redact(if e.is_empty() { "Audio playback is unavailable" } else { &e });
            // an engine that has gone cannot be tried again
            let retry = retry && self.d.player.snapshot().state != EngineState::Failed;
            self.not_started(retry, &format!("\u{26a0} {msg}"), "Connection failed");
            return;
        }
        self.pb.engine_gen = generation;
        self.pb.retriable = retriable_stream(&to_play.url);
        self.pb.codec.clear();
        // the engine has dropped a station that was still connecting; one that plays stays until this one opens
        if !matches!(self.pb.held, Some(Held { phase: Phase::Playing { .. }, .. })) {
            self.pb.held = None;
        }
        self.pb.phase = Phase::Connecting { original: original.clone(), since: Instant::now() };
        self.view.player_text = format!("Connecting — {}", original.title);
        self.set_status(&format!("Connecting to {}", original.title), false, None);
        self.sync_play_start();
    }

    /// The request did not reach the engine (`status` says why). A try waits for its next one (D57) and after the
    /// fifth ends for good; a pick gives the line back to the station the engine holds, or leaves `line` on it.
    fn not_started(&mut self, retry: bool, status: &str, line: &str) {
        if retry {
            if !self.schedule_retry() {
                self.end_stream(status.trim_start_matches("\u{26a0} "), line);
            }
            return;
        }
        self.set_status(status, true, None);
        if !self.give_back() {
            self.view.player_text = line.into();
            self.view.stream_info.clear();
        }
    }

    /// The station the engine holds takes the player line back; true when there was one.
    fn give_back(&mut self) -> bool {
        match self.pb.held.take() {
            Some(held) => {
                self.view.playing = Some(held.station);
                self.view.player_text = held.text;
                self.pb.phase = held.phase;
                self.pb.heard = held.heard;
                self.pb.retriable = held.retriable;
                self.pb.retries = held.retries;
                self.pb.codec = held.codec;
                true
            }
            None => {
                self.view.playing = None;
                self.pb.phase = Phase::Stopped;
                self.pb.retriable = false;
                self.pb.codec.clear();
                false
            }
        }
    }
}

#[cfg(test)]
include!("playback.tests.rs");
