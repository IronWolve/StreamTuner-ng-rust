//! The station cache on disk: saving lists and clearing it.

use super::*;

impl Controller {
    pub(super) fn save_categories(&self, cid: String, names: Vec<String>) {
        let (disk, files) = (self.d.disk.clone(), self.d.files.clone());
        let revision = disk.revision();
        let _ = self.cache.submit(1, move || {
            let saved = disk.save_at(&cid, CATEGORIES_KEY, &Payload::Categories(names), revision);
            note_cache_save(&files, &cid, saved);
        });
    }

    pub(super) fn save_station_rows(&self, cid: String, cat: String, rows: Arc<Vec<Row>>) {
        let (disk, files) = (self.d.disk.clone(), self.d.files.clone());
        let revision = disk.revision();
        let _ = self.cache.submit(1, move || {
            let saved = disk.save_rows_at(&cid, &cat, &rows, revision);
            note_cache_save(&files, &cid, saved);
        });
    }

    /// Options: Clear station cache. Memory snapshots go and running background refreshes are discarded at once; the
    /// files are removed on the cache pool, ahead of reads queued later, and the open list is then loaded afresh.
    pub fn clear_station_cache(&mut self) {
        if self.cache_clearing {
            return;
        }
        self.cache_gen += 1;
        self.ra_index = None;
        self.ra = None;
        self.view.reload_all = false;
        for (_, j) in self.bg.drain() {
            j.cancel.cancel();
        }
        self.mem.clear();
        self.cat_mem.clear();
        let (disk, tx) = (self.d.disk.clone(), self.tx.clone());
        let queued = self.cache.submit(0, move || {
            let _ = tx.send(Event::CacheCleared(disk.clear_disk()));
        });
        self.cache_clearing = queued.is_ok();
        self.data_msg = match queued {
            Ok(()) => "Clearing station cache\u{2026}".into(),
            Err(full) => full.into(),
        };
    }

    pub(super) fn on_cache_cleared(&mut self, files: usize) {
        self.cache_clearing = false;
        self.data_msg = format!("Cleared {} station-cache file(s).", n(files));
        // what is on screen came from what was just removed
        self.mem.clear();
        self.cat_mem.clear();
        if !matches!(self.view.current_service.as_deref(), Some(FAVORITES) | Some(LOCAL)) {
            self.reload();
        }
    }
}

/// A list that could not be cached is said with the other save failures (plan 6.3, A-183). A write refused because
/// the cache was cleared meanwhile is not one.
fn note_cache_save(files: &st_store::files::Files, cid: &str, saved: st_store::Result<()>) {
    if let Err(e) = saved {
        let why = e.to_string();
        if why != st_store::cache::CLEARED {
            files.record_error(format!("Cache save for {cid} failed: {why}"));
        }
    }
}
