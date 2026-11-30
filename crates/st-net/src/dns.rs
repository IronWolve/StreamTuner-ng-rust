//! Name lookups with a bound: one lookup per name under way at a time, a few names at once, and each caller waits no
//! longer than its own time limit.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// The most lookups under way at once. Callers beyond that wait for a place.
const MAX_LOOKUPS: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The caller's time ran out.
    TimedOut,
    HostNotFound,
    Other(String),
}

type Answer = Result<Vec<SocketAddr>, Failure>;

/// The answer of one lookup, filled in when it ends.
type Pending = Arc<Mutex<Option<Answer>>>;

#[derive(Default)]
struct State {
    running: usize,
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
    pub(crate) fn resolve(self: &Arc<Self>, key: &str, wait: Option<Duration>, lookup: impl FnOnce() -> Answer + Send + 'static) -> Answer {
        let deadline = wait.and_then(|w| Instant::now().checked_add(w));
        let mut state = self.state.lock().unwrap();
        let pending = loop {
            if let Some(p) = state.pending.get(key) {
                break p.clone();
            }
            if state.running < MAX_LOOKUPS {
                break self.start(&mut state, key, lookup)?;
            }
            state = self.wait(state, deadline)?;
        };
        loop {
            if let Some(answer) = pending.lock().unwrap().clone() {
                return answer;
            }
            state = self.wait(state, deadline)?;
        }
    }

    fn start(self: &Arc<Self>, state: &mut State, key: &str, lookup: impl FnOnce() -> Answer + Send + 'static) -> Result<Pending, Failure> {
        let pending = Pending::default();
        let (all, slot, name) = (self.clone(), pending.clone(), key.to_string());
        std::thread::Builder::new()
            .name("dns-lookup".into())
            .spawn(move || {
                let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(lookup)).unwrap_or_else(|_| Err(Failure::Other("DNS worker stopped".into())));
                // the caller that started this holds the state lock until the entry below is in place
                let mut state = all.state.lock().unwrap();
                *slot.lock().unwrap() = Some(answer);
                state.running -= 1;
                state.pending.remove(&name);
                all.changed.notify_all();
            })
            .map_err(|e| Failure::Other(e.to_string()))?;
        state.running += 1;
        state.pending.insert(key.to_string(), pending.clone());
        Ok(pending)
    }

    fn wait<'a>(&self, state: std::sync::MutexGuard<'a, State>, deadline: Option<Instant>) -> Result<std::sync::MutexGuard<'a, State>, Failure> {
        let Some(deadline) = deadline else { return Ok(self.changed.wait(state).unwrap()) };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Failure::TimedOut);
        }
        Ok(self.changed.wait_timeout(state, left).unwrap().0)
    }
}

#[cfg(test)]
include!("dns.tests.rs");
