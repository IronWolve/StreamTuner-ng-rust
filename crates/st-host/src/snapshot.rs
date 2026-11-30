//! Per-provider snapshots with a generation (the original's `_snapshot_*` helpers): a provider caches its
//! fetched list for the whole session until `invalidate` advances the generation; a late load from an
//! older generation cannot replace a newer snapshot.

use crate::provider::{CallContext, ProviderError, ProviderResult};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The fills under way: who is loading each key of a generation, and whether that is a background call.
#[derive(Default)]
struct Loading {
    next: u64,
    by_key: HashMap<(String, u64), (u64, bool)>,
}

pub struct Snapshots<T> {
    inner: Mutex<(u64, HashMap<String, (u64, Arc<T>)>)>,
    active: Mutex<Loading>,
    changed: Condvar,
}

struct Load<'a, T> {
    snapshots: &'a Snapshots<T>,
    key: (String, u64),
    id: u64,
}

impl<T> Drop for Load<'_, T> {
    fn drop(&mut self) {
        let mut active = self.snapshots.active.lock().unwrap_or_else(|e| e.into_inner());
        // a foreground call may have taken the key over; its entry is not ours to remove
        if active.by_key.get(&self.key).is_some_and(|(id, _)| *id == self.id) {
            active.by_key.remove(&self.key);
        }
        drop(active);
        self.snapshots.changed.notify_all();
    }
}

impl<T> Default for Snapshots<T> {
    fn default() -> Self {
        Snapshots { inner: Mutex::new((0, HashMap::new())), active: Mutex::default(), changed: Condvar::new() }
    }
}

impl<T> Snapshots<T> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Join a fill of this snapshot generation or become its loader, returning a shared `Arc<T>` without cloning `T`.
    /// A call the user is waiting for does not join a background fill, which is narrow and runs at a low priority:
    /// it loads the list itself, and later calls join it.
    pub fn get_or_load_arc(
        &self,
        key: &str,
        ctx: &CallContext,
        fetch: impl FnOnce() -> ProviderResult<T>,
    ) -> ProviderResult<Arc<T>> {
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
                        return Ok(Arc::clone(value));
                    }
                    state.0
                };
                let key = (key.to_string(), generation);
                let join = active.by_key.get(&key).is_some_and(|(_, background)| ctx.background || !*background);
                if !join {
                    active.next += 1;
                    let id = active.next;
                    active.by_key.insert(key.clone(), (id, ctx.background));
                    break Load { snapshots: self, key, id };
                }
                active = self.changed.wait_timeout(active, remaining.min(Duration::from_millis(50))).unwrap().0;
            }
        };
        match fetch() {
            Ok(value) => Ok(self.publish_arc(key, load.key.1, value)),
            // another fill of the same generation (a foreground one beside this) may have succeeded meanwhile
            Err(e) => match self.read_arc(key) {
                Some(value) => Ok(value),
                None => Err(e),
            },
        }
    }

    /// Current-generation value for `key`, if cached (shared handle, no deep clone).
    pub fn read_arc(&self, key: &str) -> Option<Arc<T>> {
        let g = self.inner.lock().unwrap();
        g.1.get(key).filter(|(v, _)| *v == g.0).map(|(_, val)| Arc::clone(val))
    }

    fn publish_arc(&self, key: &str, generation: u64, value: T) -> Arc<T> {
        let arc = Arc::new(value);
        let mut g = self.inner.lock().unwrap();
        if generation == g.0 {
            g.1.insert(key.to_string(), (generation, Arc::clone(&arc)));
            return arc;
        }
        match g.1.get(key) {
            Some((v, newer)) if *v == g.0 => Arc::clone(newer),
            _ => arc,
        }
    }

    /// Advance the generation without discarding last-good values, waking any waiters immediately.
    pub fn invalidate(&self) {
        {
            self.inner.lock().unwrap().0 += 1;
        }
        let _active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        drop(_active);
        self.changed.notify_all();
    }
}

impl<T: Clone> Snapshots<T> {
    /// Join a fill of this snapshot generation or become its loader. Deep clones happen outside the lock.
    pub fn get_or_load(&self, key: &str, ctx: &CallContext, fetch: impl FnOnce() -> ProviderResult<T>) -> ProviderResult<T> {
        self.get_or_load_arc(key, ctx, fetch).map(|arc| (*arc).clone())
    }

    /// `(generation, value if any, whether the value belongs to the current generation)`.
    pub fn read(&self, key: &str) -> (u64, Option<T>, bool) {
        let (generation, found, current) = {
            let g = self.inner.lock().unwrap();
            match g.1.get(key) {
                Some((v, val)) => (g.0, Some(Arc::clone(val)), *v == g.0),
                None => (g.0, None, false),
            }
        };
        (generation, found.map(|arc| (*arc).clone()), current)
    }

    /// Publish into the generation that started the load; returns the value callers should use.
    pub fn publish(&self, key: &str, generation: u64, value: T) -> T {
        let arc = self.publish_arc(key, generation, value);
        Arc::try_unwrap(arc).unwrap_or_else(|a| (*a).clone())
    }
}
