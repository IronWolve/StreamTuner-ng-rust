//! Playback (plan 5.5, D53, D57): the phase of the station on the player line, what the engine holds meanwhile, the
//! lookup of a station's address, the tries after a drop and the 1 s poll that follows the station that plays.

use super::*;

/// Where the station on the player line stands (plan 5.5).
enum Phase {
    Stopped,
    /// Its address is being looked up; the engine has not been given it. `retry`: this is a try after a drop (D57).
    Resolving { retry: bool },
    /// The engine has been given it and has not opened it yet. `original` is the row as picked, which History records.
    Connecting { original: Row, since: Instant },
    /// The engine opened it. `since` is when it was given to the engine.
    Playing { since: Instant },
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
    retries: u8,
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
    /// How many times the current drop has been tried again (0 to 5).
    retries: u8,
    /// The audio engine was still starting when last looked at; `sync_engine` watches until it is up or has failed.
    engine_starting: bool,
}

impl Playback {
    pub(super) fn new(engine_starting: bool) -> Playback {
        Playback { phase: Phase::Stopped, lookup_gen: 0, engine_gen: 0, held: None, heard: false, retries: 0, engine_starting }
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
                    self.view.playing = None;
                    self.view.player_text = "Connection failed".into();
                    self.view.stream_info.clear();
                    self.discord_queue(DiscordAction::Clear);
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
        row.source = self.view.current_service.clone().filter(|s| st_core::security::valid_id(s));
        self.supersede(false);
        self.view.playing = Some(Playing { row: row.clone(), source: self.view.current_service.clone().unwrap_or_default() });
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
                self.pb.held = self.view.playing.clone().map(|station| Held { station, text, phase, heard: self.pb.heard, retries: self.pb.retries });
            }
            // the station the engine holds was kept when that lookup began
            Phase::Resolving { .. } => {}
            Phase::Waiting { .. } | Phase::Stopped => self.pb.held = None,
        }
        if !retry {
            self.pb.heard = false;
            self.pb.retries = 0;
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
                self.pb.retries = held.retries;
                true
            }
            None => {
                self.view.playing = None;
                self.pb.phase = Phase::Stopped;
                false
            }
        }
    }

    /// Follow the engine while a station connects: opened, refused, or not opened. True when something changed.
    pub(super) fn sync_play_start(&mut self) -> bool {
        let snap = self.d.player.snapshot();
        if snap.generation != self.pb.engine_gen {
            return false;
        }
        let opened = snap.accepted && !snap.retained_playback;
        match &self.pb.phase {
            Phase::Resolving { .. } => opened && self.held_opened(),
            Phase::Connecting { original, since } => {
                let (original, since) = (original.clone(), *since);
                if opened {
                    self.pb.held = None;
                    self.pb.phase = Phase::Playing { since };
                    self.accept_playback(&original);
                    return true;
                }
                let failed = !snap.error.is_empty() && (snap.retained_playback || !snap.playing) || (!snap.playing && since.elapsed() > Duration::from_secs(1));
                if failed {
                    self.connect_failed(&snap);
                }
                failed
            }
            _ => false,
        }
    }

    /// The station that was connecting when another one was picked has opened while that one is looked up: it is what
    /// sounds now, so History, the pop-up and presence get it, and the line stays with the pick.
    fn held_opened(&mut self) -> bool {
        let Some(held) = &mut self.pb.held else { return false };
        let Phase::Connecting { original, since } = &held.phase else { return false };
        let (original, since) = (original.clone(), *since);
        held.phase = Phase::Playing { since };
        let source = held.station.source.clone();
        self.last_np.clear();
        self.record_start(&original, &source);
        true
    }

    /// The engine did not open the station on the line. A refused switch leaves the earlier station playing, so it
    /// takes the line back (D53); a stream that had sound is tried again (D57); anything else ends.
    fn connect_failed(&mut self, snap: &st_player::Snapshot) {
        if snap.retained_playback && self.pb.held.is_some() {
            self.give_back();
            let error = if snap.error.is_empty() { "Audio playback is unavailable" } else { &snap.error };
            self.set_status(&format!("\u{26a0} {}", self.redact(error)), true, None);
            return;
        }
        self.pb.held = None;
        if !self.schedule_retry() {
            self.end_stream(stream_error(snap), "Connection failed");
        }
    }

    fn accept_playback(&mut self, original: &Row) {
        self.last_np.clear();
        let source = self.view.playing.as_ref().map(|p| p.source.clone()).unwrap_or_default();
        self.record_start(original, &source);
    }

    /// A station has opened: History, the pop-up and presence (plan 5.5).
    fn record_start(&mut self, original: &Row, source: &str) {
        let mut hist = original.clone();
        hist.playing.clear();
        if hist.source.is_none() {
            hist.source = Some(source.to_string()).filter(|s| st_core::security::valid_id(s));
        }
        if let Err(e) = self.d.bookmarks.add_history(&hist) {
            let m = self.redact(&e.to_string());
            self.set_status(&format!("\u{26a0} {m}"), true, None);
        }
        self.last_notified.clear();
        let blurb = [original.genre.as_str(), original.description.as_str()].into_iter().find(|t| !t.is_empty()).unwrap_or("Now playing").to_string();
        self.notify(&original.title, &blurb);
        self.sync_discord(false);
        let state = if original.genre.is_empty() { "Internet radio".to_string() } else { original.genre.clone() };
        self.discord_queue(DiscordAction::Update { details: original.title.clone(), state, reset: true });
        if self.view.current_category.as_deref() == Some("History") && self.view.current_service.as_deref() == Some(FAVORITES) {
            // History refreshes on play
            let rows = self.d.bookmarks.list("History", None);
            self.view.rows = Arc::new(rows);
            self.view.rows_rev += 1;
        }
    }

    pub fn stop(&mut self) {
        self.cancel_lookup();
        // nothing the engine still reports belongs to a station from here on
        self.pb.engine_gen = self.pb.lookup_gen;
        self.pb.phase = Phase::Stopped;
        self.pb.held = None;
        self.pb.heard = false;
        self.pb.retries = 0;
        self.d.player.stop();
        self.view.player_text = "Stopped".into();
        self.view.stream_info.clear();
        self.view.playing = None;
        self.last_np.clear();
        self.set_status("Stopped", false, None);
        self.discord_queue(DiscordAction::Clear);
    }

    /// The app is closing: no lookup answer, try or engine report is acted on any more. The engine is stopped by the caller.
    pub(super) fn forget_playback(&mut self) {
        self.pb.engine_starting = false; // the player reports itself stopped from here on; that is not a failed start
        self.cancel_lookup();
        self.pb.engine_gen = self.pb.lookup_gen;
        self.pb.phase = Phase::Stopped;
        self.pb.held = None;
    }

    /// A network stream that had sound is started again after 2, 4, 8, 15 and 30 s and stays the current station
    /// while it waits. A station that never played is not. True when a try is now waiting.
    fn schedule_retry(&mut self) -> bool {
        let Some(playing) = self.view.playing.as_ref() else { return false };
        if !self.pb.heard || !retriable_stream(&playing.row.url) || self.pb.retries >= 5 {
            return false;
        }
        let title = playing.row.title.clone();
        let n = self.pb.retries;
        self.pb.retries += 1;
        self.pb.held = None;
        self.pb.phase = Phase::Waiting { due: Instant::now() + Duration::from_millis(RETRY_DELAYS_MS[n as usize]) };
        self.view.player_text = format!("Reconnecting - {title}");
        self.set_status(&format!("Stream interrupted - trying again ({} of 5)...", n + 1), false, Some(6));
        true
    }

    /// Make a waiting try due now (test hook).
    pub fn hurry_retry(&mut self) {
        if let Phase::Waiting { due } = &mut self.pb.phase {
            *due = Instant::now();
        }
    }

    /// The station on the line has ended and is not tried again: stop the engine, clear the line (`line` stays on
    /// it) and say why.
    fn end_stream(&mut self, reason: &str, line: &str) {
        let exhausted = self.pb.heard && self.pb.retries >= 5;
        self.view.playing = None;
        self.d.player.stop();
        self.view.player_text = line.into();
        self.view.stream_info.clear();
        self.pb.phase = Phase::Stopped;
        self.pb.held = None;
        self.pb.heard = false;
        self.pb.retries = 0;
        self.discord_queue(DiscordAction::Clear);
        let (text, error) = end_text(&self.redact(reason), exhausted);
        self.set_status(&text, error, None);
    }

    /// The playback part of the 1 s poll: start a try that is due, then follow the station that plays. Only values of
    /// the generation the engine was given this station under are read, so another station's titles never land here.
    pub(super) fn poll_playback(&mut self) {
        if let Phase::Waiting { due } = self.pb.phase {
            if Instant::now() >= due {
                if let Some(row) = self.view.playing.as_ref().map(|p| p.row.clone()) {
                    self.request(&row, true);
                }
            }
        }
        let Phase::Playing { since } = self.pb.phase else { return };
        let snap = self.d.player.snapshot();
        if snap.generation != self.pb.engine_gen {
            return;
        }
        if snap.heard {
            self.pb.heard = true;
        }
        if snap.playing {
            self.show_stream(&snap);
            if self.pb.retries > 0 && since.elapsed() > Duration::from_secs(20) {
                self.pb.retries = 0;
            }
        } else if since.elapsed() > Duration::from_secs(1) && !self.schedule_retry() {
            self.end_stream(stream_error(&snap), "Stopped");
        }
    }

    /// The player line and the stream label of a station that plays, and its song when that changed.
    fn show_stream(&mut self, snap: &st_player::Snapshot) {
        let np = snap.icy_title.clone();
        let title = self.view.playing.as_ref().map(|p| p.row.title.clone()).unwrap_or_default();
        let codec = snap.codec.replace("mpeg", "mp3").replace("float", "");
        let codec = codec.trim().to_string();
        let meta = [if snap.bitrate_kbps > 0 { format!("{}k", snap.bitrate_kbps) } else { String::new() }, codec].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" / ");
        let shown = if np.is_empty() { title } else { np.clone() };
        self.view.player_text = match snap.buffer_percent {
            Some(b) if b < 100 => format!("Buffering \u{2014} {shown}"),
            _ if !meta.is_empty() => format!("{shown}   -   {meta}"),
            _ => format!("Connecting \u{2014} {shown}"),
        };
        self.view.stream_info = match snap.buffer_percent {
            Some(b) if b < 100 && !meta.is_empty() => format!("\u{25b6} {meta} \u{b7} buffer {b}%"),
            Some(b) if b < 100 => format!("\u{25b6} buffer {b}%"),
            _ if !meta.is_empty() => format!("\u{25b6} {meta}"),
            _ => "\u{25b6}".into(),
        };
        if np != self.last_np {
            self.last_np = np.clone();
            if !np.is_empty() {
                self.apply_now_playing(&np);
            }
        }
    }

    /// A new song of the station that plays: the pop-up, presence, the song list and the row's Playing cell.
    fn apply_now_playing(&mut self, title: &str) {
        let t = self.redact(title);
        let station = self.view.playing.as_ref().map(|p| p.row.title.clone()).unwrap_or_default();
        if self.last_notified != t {
            self.last_notified = t.clone();
            self.notify(&t, &station);
        }
        self.discord_queue(DiscordAction::Update { details: t.clone(), state: station, reset: false });
        if let Some(p) = self.view.playing.as_ref() {
            let entry = crate::songlog::SongEntry {
                song: t.clone(),
                station: p.row.title.clone(),
                source: self.title_of(&p.source),
                cid: p.source.clone(),
                url: p.row.url.clone(),
                listformat: p.row.listformat.clone(),
                at: crate::songlog::now_secs(),
            };
            // a new entry is dropped only when both the song and the station equal the newest entry
            if !self.song_history.first().is_some_and(|f| f.song == entry.song && f.station == entry.station) {
                self.song_history.push(entry);
                self.song_rev += 1;
                self.save_songs();
            }
        }
        if let Some(p) = &mut self.view.playing {
            p.row.playing = t.clone();
        }
        // the playing row's Now Playing cell
        if let Some(url) = self.view.playing.as_ref().map(|p| p.row.url.clone()) {
            self.patch_rows_playing(&[(url, t)]);
        }
    }
}
