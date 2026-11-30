//! Per-provider snapshots with a generation (the original's `_snapshot_*` helpers): a provider caches its
//! fetched list for the whole session until `invalidate` advances the generation; a late load from an
//! older generation cannot replace a newer snapshot.

use crate::provider::{CallContext, ProviderError, ProviderResult};
use std::collections::{HashMap, HashSet};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

pub struct Snapshots<T: Clone> {
    inner: Mutex<(u64, HashMap<String, (u64, T)>)>,
    active: Mutex<HashSet<(String, u64)>>,
    changed: Condvar,
}

struct Load<'a, T: Clone> {
    snapshots: &'a Snapshots<T>,
    key: (String, u64),
}

impl<T: Clone> Drop for Load<'_, T> {
    fn drop(&mut self) {
        self.snapshots.active.lock().unwrap().remove(&self.key);
        self.snapshots.changed.notify_all();
    }
}

impl<T: Clone> Default for Snapshots<T> {
    fn default() -> Self {
        Snapshots { inner: Mutex::new((0, HashMap::new())), active: Mutex::default(), changed: Condvar::new() }
    }
}

impl<T: Clone> Snapshots<T> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Join a fill of this snapshot generation or become its sole loader.
    pub fn get_or_load(&self, key: &str, ctx: &CallContext, fetch: impl FnOnce() -> ProviderResult<T>) -> ProviderResult<T> {
        let load = {
            let mut active = self.active.lock().unwrap();
            loop {
                let remaining = ctx.deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() || ctx.cancel.is_cancelled() {
                    return Err(ProviderError { text: "snapshot wait cancelled or timed out".into(), origin: None });
                }
                let generation = {
                    let state = self.inner.lock().unwrap();
                    if let Some((_, value)) = state.1.get(key).filter(|(revision, _)| *revision == state.0) {
                        return Ok(value.clone());
                    }
                    state.0
                };
                let key = (key.to_string(), generation);
                if active.insert(key.clone()) {
                    break Load { snapshots: self, key };
                }
                active = self.changed.wait_timeout(active, remaining.min(Duration::from_millis(50))).unwrap().0;
            }
        };
        match fetch() {
            Ok(value) => Ok(self.publish(key, load.key.1, value)),
            Err(e) => self.after_error(key, load.key.1).ok_or(e),
        }
    }

    /// `(generation, value if any, whether the value belongs to the current generation)`.
    pub fn read(&self, key: &str) -> (u64, Option<T>, bool) {
        let g = self.inner.lock().unwrap();
        match g.1.get(key) {
            Some((v, val)) => (g.0, Some(val.clone()), *v == g.0),
            None => (g.0, None, false),
        }
    }

    /// Publish into the generation that started the load; returns the value callers should use.
    pub fn publish(&self, key: &str, generation: u64, value: T) -> T {
        let mut g = self.inner.lock().unwrap();
        if generation == g.0 {
            g.1.insert(key.to_string(), (generation, value.clone()));
            return value;
        }
        match g.1.get(key) {
            Some((v, newer)) if *v == g.0 => newer.clone(),
            _ => value,
        }
    }

    /// A stale failed request may use a newer result; a current failure still raises.
    pub fn after_error(&self, key: &str, generation: u64) -> Option<T> {
        let g = self.inner.lock().unwrap();
        match g.1.get(key) {
            Some((v, val)) if generation != g.0 && *v == g.0 => Some(val.clone()),
            _ => None,
        }
    }

    /// Advance the generation without discarding last-good values.
    pub fn invalidate(&self) {
        self.inner.lock().unwrap().0 += 1;
    }
}
