//! The airlock (plan 8.3): every provider call goes through `PluginHost::call`.

use crate::messages as msg;
use crate::provider::{CallContext, OptionSource, PageResult, Provider, ProviderError};
use indexmap::IndexMap;
use st_core::candidates::{check_rows, Checked};
use st_core::row::valid_columns;
use st_core::security::{is_secret_key, redact_text, valid_id, valid_url, MAX_ROWS};
use st_core::{CallResult, ExtraColumn, Row, Status};
use st_net::{CancelToken, HttpService};
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(12);
pub const AUTO_DISABLE_THRESHOLD: u32 = 3;
pub const LOG_KEEP: usize = 500;
const REGULAR_SLOTS: usize = 14;
const PLAYBACK_SLOTS: usize = 2;
const TOTAL_SLOTS: usize = 16;

/// The six whitelisted methods.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    UpdateCategories,
    RefreshCategories,
    UpdateStreams,
    RefreshStreams,
    UpdateStreamsPage,
    ResolveUrl,
}

/// What a call returns.
#[derive(Debug, Clone, PartialEq)]
pub enum CallData {
    Categories(Vec<String>),
    Rows(Vec<Row>),
    Resolved(Row),
}

/// One call request.
#[derive(Clone)]
pub struct Call {
    pub cid: String,
    pub method: Method,
    pub category: String,
    pub offset: usize,
    pub limit: Option<usize>,
    pub search: Option<String>,
    pub row: Option<Row>,
    pub timeout: Duration,
    pub cancel: Option<CancelToken>,
    pub playback: bool,
    /// Work the user is not waiting for (refreshing saved lists): it runs at a lower thread priority and fetches
    /// fewer things at once, so it never competes with the music that is playing.
    pub background: bool,
}

impl Call {
    pub fn new(cid: &str, method: Method) -> Call {
        Call {
            cid: cid.into(),
            method,
            category: String::new(),
            offset: 0,
            limit: None,
            search: None,
            row: None,
            timeout: DEFAULT_TIMEOUT,
            cancel: None,
            playback: method == Method::ResolveUrl,
            background: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Health {
    pub status: Option<Status>,
    pub message: String,
    pub consecutive_errors: u32,
    pub error_count: u32,
    pub ok_count: u32,
    pub auto_disabled: bool,
    pub log: Vec<String>,
    last_logged: String,
}

/// Persisted per-provider switches (`plugin_state`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PluginState {
    pub enabled: Option<bool>,
    pub visible: Option<bool>,
}

struct Entry {
    provider: Arc<dyn Provider>,
    default_off: bool,
}

#[derive(Default)]
struct Slots {
    regular: usize,
    playback: usize,
    total: usize,
    per_regular: HashMap<String, usize>,
    per_playback: HashMap<String, usize>,
    /// Background calls under way per provider. At most one, so a click still finds a regular slot.
    per_background: HashMap<String, usize>,
}

struct Inner {
    providers: IndexMap<String, Entry>,
    health: HashMap<String, Health>,
    state: HashMap<String, PluginState>,
    slots: Slots,
}

type PersistFn = dyn Fn(&HashMap<String, PluginState>) + Send + Sync;

pub struct PluginHost {
    inner: Arc<Mutex<Inner>>,
    http: Arc<HttpService>,
    options: Arc<dyn OptionSource>,
    persist: Arc<PersistFn>,
    secrets: Arc<dyn Fn() -> Vec<String> + Send + Sync>,
}

/// Releases one lane reservation when the worker thread really exits.
struct Reservation {
    inner: Arc<Mutex<Inner>>,
    cid: String,
    playback: bool,
    /// This call holds the provider's single background slot.
    background: bool,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let s = &mut g.slots;
        s.total = s.total.saturating_sub(1);
        let (count, per) = if self.playback { (&mut s.playback, &mut s.per_playback) } else { (&mut s.regular, &mut s.per_regular) };
        *count = count.saturating_sub(1);
        if let Some(n) = per.get_mut(&self.cid) {
            *n = n.saturating_sub(1);
        }
        if self.background {
            if let Some(n) = s.per_background.get_mut(&self.cid) {
                *n = n.saturating_sub(1);
            }
        }
    }
}

fn panic_text(p: Box<dyn std::any::Any + Send>, origin: &str) -> String {
    let m = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "panic".into());
    format!("panic: {m}  [{origin}]")
}

enum Raw {
    Categories(Vec<String>),
    Rows(Vec<Row>),
    Page(PageResult),
    Resolved(Row),
}

impl PluginHost {
    pub fn new(http: Arc<HttpService>, options: Arc<dyn OptionSource>, persist: Arc<PersistFn>) -> PluginHost {
        PluginHost {
            inner: Arc::new(Mutex::new(Inner {
                providers: IndexMap::new(),
                health: HashMap::new(),
                state: HashMap::new(),
                slots: Slots::default(),
            })),
            http,
            options,
            persist,
            secrets: Arc::new(Vec::new),
        }
    }

    /// Where the host asks for the secret values to redact from messages.
    pub fn set_secret_source(&mut self, f: Arc<dyn Fn() -> Vec<String> + Send + Sync>) {
        self.secrets = f;
    }

    /// Load the saved `plugin_state` (only valid ids are kept).
    pub fn load_state(&self, saved: HashMap<String, PluginState>) {
        let mut g = self.inner.lock().unwrap();
        g.state = saved.into_iter().filter(|(k, _)| valid_id(k)).collect();
    }

    /// Register a provider. `default_off` is the per-release default-off table of D20.
    pub fn register(&self, provider: Arc<dyn Provider>, default_off: bool) -> Result<(), String> {
        let meta = provider.meta();
        if !valid_id(&meta.id) {
            return Err(format!("provider id {:?} is not valid", meta.id));
        }
        if meta.id == "bookmarks" || meta.id == "local" {
            if !meta.test_only && !meta.id.is_empty() && meta.priority != crate::provider::Priority::Core {
                return Err(format!("provider id {:?} is reserved", meta.id));
            }
        }
        if is_secret_key(&meta.id) {
            return Err(format!("provider id {:?} looks like a credential name", meta.id));
        }
        let mut g = self.inner.lock().unwrap();
        g.health.entry(meta.id.clone()).or_default();
        g.providers.insert(meta.id.clone(), Entry { provider, default_off });
        Ok(())
    }

    pub fn ids(&self) -> Vec<String> {
        self.inner.lock().unwrap().providers.keys().cloned().collect()
    }

    pub fn meta(&self, cid: &str) -> Option<crate::provider::ProviderMeta> {
        let provider = self.inner.lock().unwrap().providers.get(cid).map(|e| e.provider.clone())?;
        catch_unwind(AssertUnwindSafe(|| provider.meta())).ok()
    }

    pub fn health(&self, cid: &str) -> Health {
        self.inner.lock().unwrap().health.get(cid).cloned().unwrap_or_default()
    }

    pub fn status(&self, cid: &str) -> Option<Status> {
        self.inner.lock().unwrap().health.get(cid).and_then(|h| h.status)
    }

    pub fn is_enabled(&self, cid: &str) -> bool {
        let provider = {
            let g = self.inner.lock().unwrap();
            if let Some(v) = g.state.get(cid).and_then(|s| s.enabled) {
                return v;
            }
            match g.providers.get(cid) {
                Some(e) if !e.default_off => e.provider.clone(),
                _ => return false,
            }
        };
        catch_unwind(AssertUnwindSafe(|| provider.default_enabled())).unwrap_or(false)
    }

    pub fn is_visible(&self, cid: &str) -> bool {
        self.inner.lock().unwrap().state.get(cid).and_then(|s| s.visible).unwrap_or(true)
    }

    pub fn set_enabled(&self, cid: &str, on: bool) {
        {
            let mut g = self.inner.lock().unwrap();
            g.state.entry(cid.to_string()).or_default().enabled = Some(on);
            if let Some(h) = g.health.get_mut(cid) {
                // Switching off by hand clears the trip, so that choice is what gets saved. The dot goes grey both
                // ways: what it showed belongs to before the switch.
                h.auto_disabled = false;
                h.consecutive_errors = 0;
                h.status = Some(Status::Disabled);
            }
        }
        self.persist_state();
    }

    pub fn set_visible(&self, cid: &str, on: bool) {
        self.inner.lock().unwrap().state.entry(cid.to_string()).or_default().visible = Some(on);
        self.persist_state();
    }

    /// Options: the log viewer's Clear. Empties the provider's log and its last-logged marker.
    pub fn clear_log(&self, cid: &str) {
        if let Some(h) = self.inner.lock().unwrap().health.get_mut(cid) {
            h.log.clear();
            h.last_logged.clear();
        }
    }

    /// Forget a provider's cached snapshots now, on the calling thread. Reload does this before it starts any job, so no
    /// job can be handed the list the provider fetched earlier (the category refresh does the same, but only when it runs).
    pub fn invalidate_cache(&self, cid: &str) {
        let provider = self.inner.lock().unwrap().providers.get(cid).map(|e| e.provider.clone());
        if let Some(p) = provider {
            // a provider's own code never takes the caller down, as in `call`
            let _ = catch_unwind(AssertUnwindSafe(|| p.invalidate_cache()));
        }
    }

    /// Reload/Retry re-enables a provider that was auto-disabled in this session (and only that).
    pub fn reenable_if_auto_disabled(&self, cid: &str) -> bool {
        {
            let mut g = self.inner.lock().unwrap();
            let Some(h) = g.health.get_mut(cid).filter(|h| h.auto_disabled) else { return false };
            h.auto_disabled = false;
            h.consecutive_errors = 0;
            h.status = Some(Status::Disabled);
            g.state.entry(cid.to_string()).or_default().enabled = Some(true);
        }
        self.persist_state();
        true
    }

    fn persist_state(&self) {
        // A provider switched off by the crash budget stays off for this run only. A dead network, a laptop waking
        // up or a service down for an hour must not make it vanish from the sidebar after a restart (D54).
        let snapshot = {
            let g = self.inner.lock().unwrap();
            let mut snapshot = g.state.clone();
            for (cid, entry) in snapshot.iter_mut() {
                if g.health.get(cid).is_some_and(|h| h.auto_disabled) {
                    entry.enabled = Some(true);
                }
            }
            snapshot
        };
        (self.persist)(&snapshot);
    }

    /// The address to show for a stored token such as `<provider id>://...`, from the provider it names.
    pub fn public_address(&self, url: &str) -> Option<String> {
        let (cid, _) = url.split_once("://")?;
        let provider = self.inner.lock().unwrap().providers.get(cid).map(|e| e.provider.clone())?;
        // a provider's own code never takes the caller down, as in `call`
        catch_unwind(AssertUnwindSafe(|| provider.public_address(url, self.options.as_ref()))).ok().flatten()
    }

    /// The validated extra columns a provider declares (re-validated on every call).
    pub fn columns_for(&self, cid: &str) -> Vec<ExtraColumn> {
        let decl = self.meta(cid).map(|m| m.extra_columns).unwrap_or_default();
        valid_columns(&decl, &mut Vec::new())
    }

    fn redact(&self, text: &str) -> String {
        redact_text(text, &(self.secrets)())
    }

    fn log(h: &mut Health, message: &str) {
        if message.is_empty() || message == h.last_logged {
            return;
        }
        h.last_logged = message.to_string();
        h.log.push(format!("{}  {message}", chrono::Local::now().format("%H:%M:%S")));
        let extra = h.log.len().saturating_sub(LOG_KEEP);
        h.log.drain(..extra);
    }

    /// A `resolve_url` error does not count toward the three-error switch: a station that will not start is that
    /// station's problem. The error is still logged and `error_count` still grows, and a later success still clears
    /// the streak.
    fn record(&self, req: &Call, result: CallResult<CallData>) -> CallResult<CallData> {
        let cid = req.cid.as_str();
        let counts = req.method != Method::ResolveUrl;
        let mut g = self.inner.lock().unwrap();
        let manually_off = g.state.get(cid).and_then(|s| s.enabled) == Some(false)
            && !g.health.get(cid).is_some_and(|h| h.auto_disabled);
        let trip = {
            let h = g.health.entry(cid.to_string()).or_default();
            if manually_off || h.auto_disabled {
                if manually_off {
                    h.status = Some(Status::Disabled);
                }
                if matches!(result.status, Status::Error | Status::Timeout) {
                    h.error_count += 1;
                    Self::log(h, &result.message);
                }
                false
            } else {
                h.status = Some(result.status);
                h.message = result.message.clone();
                if matches!(result.status, Status::Error | Status::Timeout) {
                    if counts {
                        h.consecutive_errors += 1;
                    }
                    h.error_count += 1;
                    Self::log(h, &result.message);
                    if counts && h.consecutive_errors >= AUTO_DISABLE_THRESHOLD {
                        h.auto_disabled = true;
                        h.message = msg::auto_disabled(h.consecutive_errors, &result.message);
                        true
                    } else {
                        false
                    }
                } else {
                    h.consecutive_errors = 0;
                    h.ok_count += 1;
                    if result.message.contains("rejected from") {
                        Self::log(h, &result.message);
                    }
                    if result.status == Status::Partial {
                        for e in result.errors.iter().take(5) {
                            Self::log(h, &format!("partial: {e}"));
                        }
                    }
                    false
                }
            }
        };
        if trip {
            // Off for this run. The file is not written here; a later save writes this provider as still on.
            g.state.entry(cid.to_string()).or_default().enabled = Some(false);
        }
        result
    }

    fn fail(status: Status, message: &str) -> CallResult<CallData> {
        let mut r = CallResult::new(status);
        r.message = message.to_string();
        r
    }

    /// Run one provider call behind the guard. Never panics, never blocks past the deadline.
    pub fn call(&self, req: &Call) -> CallResult<CallData> {
        let cid = req.cid.as_str();
        let provider = {
            let g = self.inner.lock().unwrap();
            match g.providers.get(cid) {
                None => return Self::fail(Status::Error, &format!("{}{cid}", msg::NO_SUCH_PLUGIN)),
                Some(e) => e.provider.clone(),
            }
        };
        let test_only = match catch_unwind(AssertUnwindSafe(|| provider.meta())) {
            Ok(meta) => meta.test_only,
            Err(p) => {
                let text: String = self.redact(&panic_text(p, &format!("{cid}::meta"))).chars().take(2048).collect();
                return self.record(req, Self::fail(Status::Error, &text));
            }
        };
        if !test_only && !self.is_enabled(cid) {
            return Self::fail(Status::Disabled, msg::DISABLED);
        }
        if req.cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
            return self.record(req, Self::fail(Status::Cancelled, msg::CANCELLED));
        }
        let background_slot = req.background && !req.playback;
        // Capacity: one background call per provider (so a click keeps a slot), then per-provider cap 2 regular + 1
        // playback, then the lane's reserved slots, then the 16 total. Refusals are not recorded.
        {
            let mut g = self.inner.lock().unwrap();
            let s = &mut g.slots;
            if background_slot && s.per_background.get(cid).copied().unwrap_or(0) >= 1 {
                return Self::fail(Status::Timeout, msg::BACKGROUND_ALREADY);
            }
            let (per_limit, lane_used, lane_cap) =
                if req.playback { (1, s.playback, PLAYBACK_SLOTS) } else { (2, s.regular, REGULAR_SLOTS) };
            let per_used = if req.playback { s.per_playback.get(cid) } else { s.per_regular.get(cid) }.copied().unwrap_or(0);
            if per_used >= per_limit || lane_used >= lane_cap {
                return Self::fail(Status::Timeout, msg::STILL_RUNNING);
            }
            if s.total >= TOTAL_SLOTS {
                return Self::fail(Status::Timeout, msg::CAPACITY_BUSY);
            }
            if req.playback {
                s.playback += 1;
                *s.per_playback.entry(cid.to_string()).or_default() += 1;
            } else {
                s.regular += 1;
                *s.per_regular.entry(cid.to_string()).or_default() += 1;
                if background_slot {
                    *s.per_background.entry(cid.to_string()).or_default() += 1;
                }
            }
            s.total += 1;
        }
        let reservation = Reservation { inner: self.inner.clone(), cid: cid.to_string(), playback: req.playback, background: background_slot };
        let internal_cancel = CancelToken::new();
        let deadline = Instant::now() + req.timeout;
        let ctx = CallContext {
            http: self.http.clone(),
            cancel: internal_cancel.clone(),
            deadline,
            provider_id: cid.to_string(),
            options: self.options.clone(),
            background: req.background,
        };
        let (tx, rx) = channel::<Result<Raw, ProviderError>>();
        let job = req.clone();
        let origin = format!("{}::{:?}", cid, job.method);
        let background = req.background;
        let spawn = std::thread::Builder::new().name(format!("lane-{cid}")).spawn(move || {
            let _hold = reservation; // released when this thread really exits
            if background {
                st_net::prio::lower_current_thread();
            }
            let out = catch_unwind(AssertUnwindSafe(|| run_method(provider.as_ref(), &ctx, &job)));
            drop(_hold);
            let _ = tx.send(match out {
                Ok(r) => r,
                Err(p) => Err(ProviderError { text: panic_text(p, &origin), origin: None }),
            });
        });
        if spawn.is_err() {
            return Self::fail(Status::Busy, msg::QUEUE_FULL);
        }
        let external = req.cancel.clone();
        let raw = loop {
            if external.as_ref().is_some_and(CancelToken::is_cancelled) {
                internal_cancel.cancel();
                return self.record(req, Self::fail(Status::Cancelled, msg::CANCELLED));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                internal_cancel.cancel();
                return self.record(req, Self::fail(Status::Timeout, &msg::timed_out(req.timeout.as_secs_f64())));
            }
            match rx.recv_timeout(remaining.min(Duration::from_millis(50))) {
                Ok(r) => break r,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return self.record(req, Self::fail(Status::Error, "worker ended without a result"));
                }
            }
        };
        if Instant::now() >= deadline {
            internal_cancel.cancel();
            return self.record(req, Self::fail(Status::Timeout, &msg::timed_out(req.timeout.as_secs_f64())));
        }
        if external.as_ref().is_some_and(CancelToken::is_cancelled) {
            internal_cancel.cancel();
            return self.record(req, Self::fail(Status::Cancelled, msg::CANCELLED));
        }
        match raw {
            Err(e) => {
                let mut m = e.text.clone();
                if let Some(o) = &e.origin {
                    if !m.contains("  [") {
                        m.push_str(&format!("  [{o}]"));
                    }
                }
                let m: String = self.redact(&m).chars().take(2048).collect();
                self.record(req, Self::fail(Status::Error, &m))
            }
            Ok(raw) => self.finish(req, raw),
        }
    }

    fn finish(&self, req: &Call, raw: Raw) -> CallResult<CallData> {
        let cid = req.cid.as_str();
        let meta = self.meta(cid);
        let local = meta.as_ref().is_some_and(|m| m.local_files);
        match raw {
            Raw::Categories(c) => {
                let cats: Vec<String> = c.into_iter().take(MAX_ROWS).map(|s| st_core::compat::cut(&s, 256)).collect();
                if cats.is_empty() {
                    let mut r = CallResult::new(Status::Empty);
                    r.data = Some(CallData::Categories(Vec::new()));
                    r.message = msg::NO_RESULTS.into();
                    return self.record(req, r);
                }
                let mut r = CallResult::new(Status::Ok);
                r.data = Some(CallData::Categories(cats));
                self.record(req, r)
            }
            Raw::Resolved(row) => {
                if !valid_url(&row.url, false, false, local) {
                    return self.record(req, Self::fail(Status::Error, msg::INVALID_PLAYBACK_URL));
                }
                let mut r = CallResult::new(Status::Ok);
                r.data = Some(CallData::Resolved(row));
                self.record(req, r)
            }
            Raw::Rows(_) | Raw::Page(_) => {
                let (rows, has_more, next_offset, complete, errors) = match raw {
                    Raw::Page(PageResult::Page { rows, has_more, next_offset, complete, errors }) => {
                        if next_offset.is_some_and(|n| n <= req.offset) {
                            return self.record(req, Self::fail(Status::Error, msg::INVALID_PAGE_METADATA));
                        }
                        let mut next = next_offset;
                        if has_more && next.is_none() {
                            let step = req
                                .limit
                                .filter(|l| *l > 0)
                                .or(meta.as_ref().and_then(|m| m.page_batch_size))
                                .or(meta.as_ref().and_then(|m| m.page_size))
                                .filter(|s| *s > 0)
                                .unwrap_or(1);
                            next = Some(req.offset + step);
                        }
                        (rows, Some(has_more), next, complete, errors)
                    }
                    Raw::Page(PageResult::List(rows)) => {
                        let custom = meta.as_ref().is_some_and(|m| m.overrides_page);
                        if custom {
                            let more = !rows.is_empty();
                            let next = if more { req.limit.filter(|l| *l > 0).map(|l| req.offset + l) } else { None };
                            (rows, Some(more), next, true, Vec::new())
                        } else {
                            (rows, Some(false), None, true, Vec::new())
                        }
                    }
                    Raw::Rows(rows) => (rows, None, None, true, Vec::new()),
                    _ => unreachable!(),
                };
                let columns = self.columns_for(cid);
                let checked = check_rows(rows, local, &columns);
                let mut notes = checked.notes();
                let Checked { rows: data, rejected, ignored, .. } = checked;
                if !ignored.is_empty() {
                    let names: Vec<_> = ignored.iter().take(8).cloned().collect();
                    notes.push(format!("row extra value(s) ignored, not declared in extra_columns: {}", names.join(", ")));
                }
                if let Some(h) = self.inner.lock().unwrap().health.get_mut(cid) {
                    for note in &notes {
                        Self::log(h, note);
                    }
                }
                let secrets = if rejected.is_empty() && errors.is_empty() {
                    Vec::new()
                } else {
                    (self.secrets)()
                };
                let note: String = if rejected.is_empty() {
                    String::new()
                } else {
                    redact_text(&msg::rejected(rejected.len(), cid, &rejected[0]), &secrets).chars().take(512).collect()
                };
                let safe_errors: Vec<String> = errors
                    .iter()
                    .take(50)
                    .map(|e| redact_text(&st_core::compat::cut(e, 2048), &secrets).chars().take(512).collect())
                    .collect();
                let mut r;
                if !safe_errors.is_empty() || !complete {
                    r = CallResult::new(Status::Partial);
                    r.message = msg::partial(safe_errors.len());
                    if !note.is_empty() {
                        r.message.push_str("; ");
                        r.message.push_str(&note);
                    }
                    r.complete = false;
                    r.errors = safe_errors;
                } else if data.is_empty() {
                    r = CallResult::new(Status::Empty);
                    r.message = if note.is_empty() { msg::NO_RESULTS.into() } else { note };
                } else {
                    r = CallResult::new(Status::Ok);
                    r.message = note;
                }
                r.data = Some(CallData::Rows(data));
                r.has_more = has_more;
                r.next_offset = next_offset.map(|n| n as u64);
                self.record(req, r)
            }
        }
    }
}

fn run_method(p: &dyn Provider, ctx: &CallContext, j: &Call) -> Result<Raw, ProviderError> {
    let search = j.search.as_deref();
    Ok(match j.method {
        Method::UpdateCategories => Raw::Categories(p.update_categories(ctx)?),
        Method::RefreshCategories => Raw::Categories(p.refresh_categories(ctx)?),
        Method::UpdateStreams => Raw::Rows(p.update_streams(ctx, &j.category, search)?),
        Method::RefreshStreams => Raw::Rows(p.refresh_streams(ctx, &j.category, search)?),
        Method::UpdateStreamsPage => Raw::Page(p.update_streams_page(ctx, &j.category, j.offset, j.limit, search)?),
        Method::ResolveUrl => {
            let row = j.row.clone().unwrap_or_default();
            Raw::Resolved(p.resolve_url(ctx, &row)?)
        }
    })
}
