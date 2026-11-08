//! Per-provider snapshots with a generation (the original's `_snapshot_*` helpers): a provider caches its
//! fetched list for the whole session until `invalidate` advances the generation; a late load from an
//! older generation cannot replace a newer snapshot.

use std::collections::HashMap;
use std::sync::Mutex;

pub struct Snapshots<T: Clone> {
    inner: Mutex<(u64, HashMap<String, (u64, T)>)>,
}

impl<T: Clone> Default for Snapshots<T> {
    fn default() -> Self {
        Snapshots { inner: Mutex::new((0, HashMap::new())) }
    }
}

impl<T: Clone> Snapshots<T> {
    pub fn new() -> Self {
        Self::default()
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
