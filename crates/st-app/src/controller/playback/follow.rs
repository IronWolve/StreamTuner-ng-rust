//! Following the engine: the station that opens or fails, stop, the tries after a drop and the 1 s poll.

use super::*;

impl Controller {
    /// Follow the engine while a station connects: opened, refused, or not opened. True when something changed.
    pub(in crate::controller) fn sync_play_start(&mut self) -> bool {
        if !matches!(self.pb.phase, Phase::Resolving { .. } | Phase::Connecting { .. }) {
            return false;
        }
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
                    self.pb.phase = Phase::Playing { since, heard_since: snap.heard.then(Instant::now) };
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
        held.phase = Phase::Playing { since, heard_since: None };
        held.codec.clear();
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
        self.pb.codec.clear();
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
        self.sync_presence(false);
        let state = if original.genre.is_empty() { "Internet radio".to_string() } else { original.genre.clone() };
        self.queue_presence(PresenceAction::Update { details: original.title.clone(), state, reset: true });
        if !self.view.in_search && self.view.current_category.as_deref() == Some("History") && self.view.current_service.as_deref() == Some(FAVORITES) {
            // History refreshes on play
            self.show_bookmarks("History");
        }
    }

    pub fn stop(&mut self) {
        self.cancel_lookup();
        // nothing the engine still reports belongs to a station from here on
        self.pb.engine_gen = self.pb.lookup_gen;
        self.pb.phase = Phase::Stopped;
        self.pb.held = None;
        self.pb.heard = false;
        self.pb.retriable = false;
        self.pb.retries = 0;
        self.pb.codec.clear();
        self.d.player.stop();
        self.view.player_text = "Stopped".into();
        self.view.stream_info.clear();
        self.view.playing = None;
        self.last_np.clear();
        self.set_status("Stopped", false, None);
        self.queue_presence(PresenceAction::Clear);
    }

    /// The app is closing: no lookup answer, try or engine report is acted on any more. The engine is stopped by the caller.
    pub(in crate::controller) fn forget_playback(&mut self) {
        self.pb.engine_starting = false; // the player reports itself stopped from here on; that is not a failed start
        self.cancel_lookup();
        self.pb.engine_gen = self.pb.lookup_gen;
        self.pb.phase = Phase::Stopped;
        self.pb.held = None;
    }

    /// A network stream that had sound is started again after 2, 4, 8, 15 and 30 s and stays the current station
    /// while it waits. A station that never played is not. True when a try is now waiting.
    pub(super) fn schedule_retry(&mut self) -> bool {
        let Some(playing) = self.view.playing.as_ref() else { return false };
        if !self.pb.heard || !self.pb.retriable || self.pb.retries >= 5 {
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
    pub(super) fn end_stream(&mut self, reason: &str, line: &str) {
        let exhausted = self.pb.heard && self.pb.retries >= 5;
        self.view.playing = None;
        self.d.player.stop();
        self.view.player_text = line.into();
        self.view.stream_info.clear();
        self.pb.phase = Phase::Stopped;
        self.pb.held = None;
        self.pb.heard = false;
        self.pb.retriable = false;
        self.pb.retries = 0;
        self.pb.codec.clear();
        self.last_np.clear();
        self.queue_presence(PresenceAction::Clear);
        let (text, error) = end_text(&self.redact(reason), exhausted);
        self.set_status(&text, error, None);
    }

    /// The playback part of the 1 s poll: start a try that is due, then follow the station that plays. Only values of
    /// the generation the engine was given this station under are read, so another station's titles never land here.
    /// True when anything on screen changed.
    pub(in crate::controller) fn poll_playback(&mut self) -> bool {
        let mut changed = false;
        if let Phase::Waiting { due } = self.pb.phase {
            if Instant::now() >= due {
                if let Some(row) = self.view.playing.as_ref().map(|p| p.row.clone()) {
                    self.request(&row, true);
                    changed = true;
                }
            }
        }
        let Phase::Playing { since, mut heard_since } = self.pb.phase else { return changed };
        let snap = self.d.player.snapshot();
        if snap.generation != self.pb.engine_gen {
            return changed;
        }
        if snap.heard {
            self.pb.heard = true;
            if heard_since.is_none() {
                let now = Instant::now();
                heard_since = Some(now);
                if let Phase::Playing { heard_since: slot, .. } = &mut self.pb.phase {
                    *slot = Some(now);
                }
            }
        }
        if snap.playing {
            changed |= self.show_stream(&snap);
            if self.pb.retries > 0 && heard_since.is_some_and(|t| t.elapsed() > Duration::from_secs(20)) {
                self.pb.retries = 0;
            }
        } else if since.elapsed() > Duration::from_secs(1) {
            if !self.schedule_retry() {
                self.end_stream(stream_error(&snap), "Stopped");
            }
            changed = true;
        }
        changed
    }

    /// The player line and the stream label of a station that plays, and its song when that changed.
    fn show_stream(&mut self, snap: &st_player::Snapshot) -> bool {
        let np = snap.icy_title.clone();
        let title = self.view.playing.as_ref().map(|p| p.row.title.clone()).unwrap_or_default();
        let codec = snap.codec.replace("mpeg", "mp3").replace("float", "");
        let codec = codec.trim().to_string();
        let meta = [if snap.bitrate_kbps > 0 { format!("{}k", snap.bitrate_kbps) } else { String::new() }, codec.clone()]
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(" / ");
        self.pb.codec = codec;
        let shown = if np.is_empty() { title } else { self.redact(&np) };
        let player_text = match snap.buffer_percent {
            Some(b) if b < 100 => format!("Buffering \u{2014} {shown}"),
            _ if !meta.is_empty() => format!("{shown}   -   {meta}"),
            _ => format!("Connecting \u{2014} {shown}"),
        };
        let stream_info = match snap.buffer_percent {
            Some(b) if b < 100 && !meta.is_empty() => format!("\u{25b6} {meta} \u{b7} buffer {b}%"),
            Some(b) if b < 100 => format!("\u{25b6} buffer {b}%"),
            _ if !meta.is_empty() => format!("\u{25b6} {meta}"),
            _ => "\u{25b6}".into(),
        };
        let mut changed = false;
        if self.view.player_text != player_text {
            self.view.player_text = player_text;
            changed = true;
        }
        if self.view.stream_info != stream_info {
            self.view.stream_info = stream_info;
            changed = true;
        }
        if np != self.last_np {
            self.last_np = np.clone();
            if !np.is_empty() {
                self.apply_now_playing(&np);
                changed = true;
            }
        }
        changed
    }

    /// A new song of the station that plays: the pop-up, presence, the song list and the row's Playing cell.
    fn apply_now_playing(&mut self, title: &str) {
        let t = self.redact(title);
        let station = self.view.playing.as_ref().map(|p| p.row.title.clone()).unwrap_or_default();
        if self.last_notified != t {
            self.last_notified = t.clone();
            self.notify(&t, &station);
        }
        self.queue_presence(PresenceAction::Update { details: t.clone(), state: station, reset: false });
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
