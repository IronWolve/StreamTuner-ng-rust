//! Name lookups with a bound: one lookup per name under way at a time, a few names at once, and each caller waits no
//! longer than its own time limit.

use crate::service::CancelToken;
use std::cell::RefCell;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// The most lookups under way at once. Callers beyond that wait for a place.
const MAX_LOOKUPS: usize = 16;
/// Cap for anonymous/background lookups so foreground directory and playback requests keep reserved slots.
const MAX_BG_LOOKUPS: usize = 8;
/// Wait slice when a cancel token is attached so cancellation interrupts a blocked lookup promptly.
const CANCEL_POLL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The caller's time ran out.
    TimedOut,
    /// The caller cancelled the request while waiting.
    Cancelled,
    HostNotFound,
    Other(String),
}

type Answer = Result<Vec<SocketAddr>, Failure>;

/// The answer of one lookup, filled in when it ends.
type Pending = Arc<Mutex<Option<Answer>>>;

#[derive(Clone, Default)]
pub(crate) struct LookupContext {
    pub(crate) background: bool,
    pub(crate) cancel: Option<CancelToken>,
}

thread_local! {
    static CURRENT_LOOKUP: RefCell<LookupContext> = RefCell::new(LookupContext::default());
}

/// Scopes background priority and cooperative cancellation for name lookups performed on the current thread.
pub(crate) struct LookupScope {
    prev: LookupContext,
}

impl LookupScope {
    pub(crate) fn enter(background: bool, cancel: Option<CancelToken>) -> Self {
        let prev = CURRENT_LOOKUP.with(|cell| cell.replace(LookupContext { background, cancel }));
        LookupScope { prev }
    }
}

impl Drop for LookupScope {
    fn drop(&mut self) {
        let prev = std::mem::take(&mut self.prev);
        CURRENT_LOOKUP.with(|cell| {
            *cell.borrow_mut() = prev;
        });
    }
}

pub(crate) fn current_context() -> LookupContext {
    CURRENT_LOOKUP.with(|cell| cell.borrow().clone())
}

#[derive(Default)]
struct State {
    running: usize,
    bg_running: usize,
    pending: HashMap<String, Pending>,
}

#[derive(Default)]
pub(crate) struct Lookups {
    state: Mutex<State>,
    changed: Condvar,
}

pub(crate) static LOOKUPS: LazyLock<Arc<Lookups>> = LazyLock::new(Arc::default);

impl Lookups {
    /// The answer for `key`: that of the lookup already under way for it, else `lookup` run on its own thread (a system
    /// lookup cannot be interrupted, so a caller that gives up leaves it to finish).
    #[cfg(test)]
    pub(crate) fn resolve(self: &Arc<Self>, key: &str, wait: Option<Duration>, lookup: impl FnOnce() -> Answer + Send + 'static) -> Answer {
        self.resolve_with(key, wait, false, None, lookup)
    }

    /// Bounded lookup with background slot capping and cooperative cancellation while waiting.
    pub(crate) fn resolve_with(
        self: &Arc<Self>,
        key: &str,
        wait: Option<Duration>,
        background: bool,
        cancel: Option<&CancelToken>,
        lookup: impl FnOnce() -> Answer + Send + 'static,
    ) -> Answer {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(Failure::Cancelled);
        }
        let deadline = wait.and_then(|w| Instant::now().checked_add(w));
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(Failure::TimedOut);
        }
        let mut state = self.state.lock().unwrap();
        let pending = loop {
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return Err(Failure::Cancelled);
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(Failure::TimedOut);
            }
            if let Some(p) = state.pending.get(key) {
                break p.clone();
            }
            if state.running < MAX_LOOKUPS && (!background || state.bg_running < MAX_BG_LOOKUPS) {
                break self.start(&mut state, key, background, lookup)?;
            }
            state = self.wait(state, deadline, cancel)?;
        };
        loop {
            if let Some(answer) = pending.lock().unwrap().clone() {
                return answer;
            }
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return Err(Failure::Cancelled);
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(Failure::TimedOut);
            }
            state = self.wait(state, deadline, cancel)?;
        }
    }

    fn start(
        self: &Arc<Self>,
        state: &mut State,
        key: &str,
        background: bool,
        lookup: impl FnOnce() -> Answer + Send + 'static,
    ) -> Result<Pending, Failure> {
        let pending = Pending::default();
        let (all, slot, name) = (self.clone(), pending.clone(), key.to_string());
        std::thread::Builder::new()
            .name("dns-lookup".into())
            .spawn(move || {
                let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(lookup))
                    .unwrap_or_else(|_| Err(Failure::Other("DNS worker stopped".into())));
                // the caller that started this holds the state lock until the entry below is in place
                let mut state = all.state.lock().unwrap();
                *slot.lock().unwrap() = Some(answer);
                state.running -= 1;
                if background {
                    state.bg_running -= 1;
                }
                state.pending.remove(&name);
                all.changed.notify_all();
            })
            .map_err(|e| Failure::Other(e.to_string()))?;
        state.running += 1;
        if background {
            state.bg_running += 1;
        }
        state.pending.insert(key.to_string(), pending.clone());
        Ok(pending)
    }

    fn wait<'a>(
        &self,
        state: std::sync::MutexGuard<'a, State>,
        deadline: Option<Instant>,
        cancel: Option<&CancelToken>,
    ) -> Result<std::sync::MutexGuard<'a, State>, Failure> {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(Failure::Cancelled);
        }
        let slice = match (deadline, cancel) {
            (Some(d), Some(_)) => {
                let left = d.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(Failure::TimedOut);
                }
                Some(left.min(CANCEL_POLL))
            }
            (Some(d), None) => {
                let left = d.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(Failure::TimedOut);
                }
                Some(left)
            }
            (None, Some(_)) => Some(CANCEL_POLL),
            (None, None) => None,
        };
        let state = match slice {
            Some(dur) => self.changed.wait_timeout(state, dur).unwrap().0,
            None => self.changed.wait(state).unwrap(),
        };
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(Failure::Cancelled);
        }
        Ok(state)
    }
}

#[cfg(test)]
include!("dns.tests.rs");
