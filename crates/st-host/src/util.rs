//! Helpers providers share through the host.

use crate::provider::{CallContext, ProviderError};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

/// The most things a background call fetches at once, whatever width the provider asks for.
pub const BACKGROUND_WIDTH: usize = 3;

struct StopOnPanic<'a> {
    stop: &'a AtomicBool,
    armed: bool,
}

impl Drop for StopOnPanic<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.stop.store(true, Ordering::SeqCst);
        }
    }
}

/// Ordered concurrent map (width <= 32, or `BACKGROUND_WIDTH` in a background call): results come back in item order;
/// the first error (in item order) stops pending items from starting and is returned. Cancellation and the deadline
/// are observed per item.
pub fn fan_out<I, T, F>(ctx: &CallContext, items: &[I], width: usize, f: F) -> Result<Vec<T>, ProviderError>
where
    I: Sync,
    T: Send,
    F: Fn(&I) -> Result<T, ProviderError> + Sync,
{
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let width = width.clamp(1, if ctx.background { BACKGROUND_WIDTH } else { 32 }).min(items.len());
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let slots: Vec<Mutex<Option<Result<T, ProviderError>>>> = (0..items.len()).map(|_| Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..width {
            s.spawn(|| {
                if ctx.background {
                    st_net::prio::lower_current_thread();
                }
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    if i >= items.len() || stop.load(Ordering::SeqCst) {
                        return;
                    }
                    let r = if ctx.cancel.is_cancelled() {
                        Err(ProviderError { text: "request cancelled".into(), origin: None })
                    } else if Instant::now() >= ctx.deadline {
                        Err(ProviderError { text: "request timed out".into(), origin: None })
                    } else {
                        let mut guard = StopOnPanic { stop: &stop, armed: true };
                        let out = f(&items[i]);
                        guard.armed = false;
                        out
                    };
                    if r.is_err() {
                        stop.store(true, Ordering::SeqCst);
                    }
                    *slots[i].lock().unwrap() = Some(r);
                }
            });
        }
    });
    let mut out = Vec::with_capacity(items.len());
    for slot in slots {
        match slot.into_inner().unwrap() {
            Some(Ok(v)) => out.push(v),
            Some(Err(e)) => return Err(e),
            None => return Err(ProviderError { text: "request cancelled".into(), origin: None }),
        }
    }
    Ok(out)
}
