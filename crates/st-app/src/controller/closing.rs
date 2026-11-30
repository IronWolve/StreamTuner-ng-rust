//! Saving what is unsaved, shutting down and the hooks the tests watch it with.

use super::*;

impl Controller {
    /// Cancel Reload all and every background refresh without a status line. Used when the app is quitting.
    fn stop_background_work(&mut self) {
        self.ra_index.take();
        self.ra.take();
        for (_, job) in self.bg.drain() {
            job.cancel.cancel();
        }
        self.view.reload_all = false;
        self.cat_cancel.cancel();
    }

    fn cancel_for_shutdown(&mut self) {
        if let Some(d) = self.presence.take() {
            d.close();
        }
        self.cancel_load();
        self.stop_background_work();
        self.hunt.cancel.cancel();
        self.forget_playback();
        // nothing reads the results from here on: dropping the receiver lets a worker waiting for room go on its way
        self.rx = sync_channel(1).1;
        self.resolve_rx = sync_channel(1).1;
        self.d.player.stop();
    }

    fn shut_down_pools(&self) {
        self.d.files.shutdown();
        self.work.shutdown();
        self.playback.shutdown();
        self.song_lookups.shutdown();
        self.cache.shutdown();
        self.io.shutdown();
    }

    // The window quits with these four, in this order (public so the tests can do the same): `retry_saves` once, wait
    // while `unsaved_work`, `begin_shutdown`, then wait for its answer and for `cache_idle`.
    #[doc(hidden)]
    pub fn retry_saves(&mut self) {
        // songs heard while the saved history could not be read: one more try before the program ends
        if self.history_unread && !self.history_loading && self.song_rev != 0 {
            let loaded = crate::songlog::load(self.d.files.root());
            self.take_history(loaded);
        }
        self.d.files.retry_failed();
        self.songs_saver.retry_failed(&self.cache);
    }

    #[doc(hidden)]
    pub fn unsaved_work(&self) -> bool {
        // queues the settings.json that no longer holds a moved credential, so that a close waits for it too
        let _ = self.d.settings.finish_moves();
        self.transfer_pending != 0 || (self.history_loading && self.song_rev != 0)
            || self.d.files.unsaved() || self.songs_saver.unsaved()
    }

    #[doc(hidden)]
    pub fn begin_shutdown(&mut self) -> Receiver<()> {
        self.cancel_for_shutdown();
        self.keep_unread_songs();
        self.shut_down_pools();
        let player = self.d.player.clone();
        let (tx, rx) = sync_channel(1);
        let _ = std::thread::Builder::new().name("audio-shutdown".into()).spawn(move || {
            player.shutdown();
            let _ = tx.send(());
        });
        rx
    }

    #[doc(hidden)]
    pub fn cache_idle(&self) -> bool {
        self.cache.wait_idle(Duration::ZERO)
    }

    /// Quitting while the saved history still cannot be read: this session's songs go to a file of their own, which the
    /// next successful load takes in. The history file itself is not touched.
    fn keep_unread_songs(&self) {
        if self.history_unread && self.song_rev > 0 {
            let _ = crate::songlog::keep_unsaved(self.d.files.root(), &self.song_history.snapshot(), self.discard_loaded_history);
        }
    }

    /// Blocking shutdown for callers without a window event loop.
    pub fn shutdown(&mut self) {
        self.cancel_for_shutdown();
        self.d.player.shutdown();
        if self.song_rev > 0 {
            // the saved list may still be on its way (or could not be read): the songs heard are added to it, never
            // written in its place
            if self.history_loading || self.history_unread {
                let _ = self.cache.wait_idle(Duration::from_secs(5));
                self.take_history(crate::songlog::load(self.d.files.root()));
            }
            // the last song heard must not depend on a background job finishing before the process ends
            if !self.history_unread {
                let _ = crate::songlog::save_shared(self.d.files.root(), &self.song_history.snapshot(), self.song_rev);
            }
        }
        self.keep_unread_songs();
        self.d.files.retry_failed();
        self.d.files.flush(Duration::from_secs(5));
        let _ = self.d.settings.finish_moves();
        self.d.files.flush(Duration::from_secs(5));
        self.shut_down_pools();
        // in-flight list saves finish, or the wait ends and the process may cut them (plan 5.9, 5 s)
        let _ = self.cache.wait_idle(Duration::from_secs(5));
    }

    /// Test hook: the rows the last `pump` applied (it stops at `ROW_BUDGET`, or earlier on time).
    #[doc(hidden)]
    pub fn last_pump_rows(&self) -> usize {
        self.last_pump_rows
    }

    /// Test hook: the page messages of live loads handled so far, stale ones included.
    #[doc(hidden)]
    pub fn pages_applied(&self) -> u64 {
        self.pages_applied
    }

    /// Test hook: the page messages taken off the queue and thrown away because their load is no longer wanted.
    #[doc(hidden)]
    pub fn pages_dropped(&self) -> u64 {
        self.pages_dropped
    }

    /// Test hook: wait until no directory job is queued or running, so all it had to send is in the result queue.
    #[doc(hidden)]
    pub fn work_pool_wait_idle(&self, limit: Duration) -> bool {
        self.work.wait_idle(limit)
    }

    #[doc(hidden)]
    pub fn io_pool_pending(&self) -> usize {
        self.io.pending()
    }

    /// Test hook: a job on the pool the directory fetches run on (`Err` when its queue is full).
    #[doc(hidden)]
    pub fn work_pool_submit(&self, job: impl FnOnce() + Send + 'static) -> Result<(), &'static str> {
        self.work.submit(0, job)
    }

    /// Test hook: a job on the cache pool, the one the song history is saved on (`Err` when its queue is full).
    #[doc(hidden)]
    pub fn cache_pool_submit(&self, job: impl FnOnce() + Send + 'static) -> Result<(), &'static str> {
        self.cache.submit(0, job)
    }
}
