//! Bounded priority worker pools (plan 5.1): a lower priority number runs first, FIFO within one priority,
//! threads are created lazily up to the limit, a full queue refuses the job, a panicking job never kills a thread.

use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const QUEUE_FULL: &str = "Background queue is full; try again shortly";

type Job = Box<dyn FnOnce() + Send + 'static>;

struct State {
    queue: BTreeMap<i32, VecDeque<Job>>,
    len: usize,
    threads: usize,
    idle: usize,
    /// Jobs taken from the queue and not yet finished.
    running: usize,
    stop: bool,
}

pub struct Pool {
    name: &'static str,
    /// The live limit; the workers read it too, so lowering it retires the surplus.
    max_threads: Arc<AtomicUsize>,
    max_queue: usize,
    /// Shared queue state, worker wake-up condvar, and idle-waiter condvar.
    state: Arc<(Mutex<State>, Condvar, Condvar)>,
}

impl Pool {
    pub fn new(name: &'static str, max_threads: usize) -> Pool {
        Pool {
            name,
            max_threads: Arc::new(AtomicUsize::new(max_threads.clamp(1, 32))),
            max_queue: 128,
            state: Arc::new((
                Mutex::new(State { queue: BTreeMap::new(), len: 0, threads: 0, idle: 0, running: 0, stop: false }),
                Condvar::new(),
                Condvar::new(),
            )),
        }
    }

    /// Queue a job; `Err(QUEUE_FULL)` when 128 jobs already wait.
    pub fn submit(&self, priority: i32, job: impl FnOnce() + Send + 'static) -> Result<(), &'static str> {
        self.enqueue(priority, Box::new(job), false)
    }

    /// Like `submit`, but the job goes in front of the ones waiting at the same priority, so what is wanted now (the rows
    /// on screen) is not served after what nobody looks at any more. The queue limit and the refusal are the same.
    pub fn submit_front(&self, priority: i32, job: impl FnOnce() + Send + 'static) -> Result<(), &'static str> {
        self.enqueue(priority, Box::new(job), true)
    }

    fn enqueue(&self, priority: i32, job: Job, front: bool) -> Result<(), &'static str> {
        let (lock, work_cv, _) = &*self.state;
        let mut g = lock.lock().unwrap();
        if g.stop || g.len >= self.max_queue {
            return Err(QUEUE_FULL);
        }
        let initial = g.threads == 0;
        if initial && !self.spawn_locked(&mut g) {
            return Err(QUEUE_FULL);
        }
        let waiting = g.queue.entry(priority).or_default();
        if front {
            waiting.push_front(job);
        } else {
            waiting.push_back(job);
        }
        g.len += 1;
        // A worker that has been woken still counts as idle until it has the lock again, so compare with what waits.
        if !initial && g.len > g.idle && g.threads < self.max_threads.load(Ordering::SeqCst) {
            self.spawn_locked(&mut g);
        }
        work_cv.notify_one();
        Ok(())
    }

    /// Start one more worker (the caller holds the lock and has checked the limit); false when the OS refuses.
    fn spawn_locked(&self, g: &mut State) -> bool {
        g.threads += 1;
        let (st, max) = (self.state.clone(), self.max_threads.clone());
        let name = format!("{}-{}", self.name, g.threads);
        if std::thread::Builder::new().name(name).spawn(move || worker(st, max)).is_err() {
            g.threads -= 1;
            return false;
        }
        true
    }

    /// Resize the pool: at most `n` jobs run at once from the next job on. Running jobs are never interrupted; a
    /// surplus worker retires when its job ends (or at once if it is idle); raising starts workers for queued jobs.
    pub fn set_max_threads(&self, n: usize) {
        let n = n.clamp(1, 32);
        self.max_threads.store(n, Ordering::SeqCst);
        let (lock, work_cv, _) = &*self.state;
        let mut g = lock.lock().unwrap();
        let mut want = g.len.saturating_sub(g.idle);
        while want > 0 && g.threads < n && self.spawn_locked(&mut g) {
            want -= 1;
        }
        work_cv.notify_all();
    }

    pub fn pending(&self) -> usize {
        self.state.0.lock().unwrap().len
    }

    /// For a pool dedicated to one cancellable workload, release waiting jobs from the superseded request.
    pub fn discard_pending(&self) {
        let (lock, _, idle_cv) = &*self.state;
        let mut state = lock.lock().unwrap();
        state.queue.clear();
        state.len = 0;
        if state.running == 0 {
            idle_cv.notify_all();
        }
    }

    pub fn shutdown(&self) {
        let (lock, work_cv, _) = &*self.state;
        lock.lock().unwrap_or_else(|e| e.into_inner()).stop = true;
        work_cv.notify_all();
    }

    /// Wait until nothing is queued or running, or until `limit` passes. False when work was still going.
    pub fn wait_idle(&self, limit: Duration) -> bool {
        let (lock, _, idle_cv) = &*self.state;
        let mut g = lock.lock().unwrap();
        let deadline = Instant::now() + limit;
        while g.len > 0 || g.running > 0 {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next, timeout) = idle_cv.wait_timeout(g, deadline - now).unwrap();
            g = next;
            if timeout.timed_out() && (g.len > 0 || g.running > 0) {
                return false;
            }
        }
        true
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn worker(st: Arc<(Mutex<State>, Condvar, Condvar)>, max: Arc<AtomicUsize>) {
    let (lock, work_cv, idle_cv) = &*st;
    loop {
        let job = {
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                // A lowered limit is checked here, under the lock, before any job is taken: it covers a worker that just
                // finished a job and one that was asleep. The limit is at least 1, so another worker always remains.
                if g.threads > max.load(Ordering::SeqCst) {
                    g.threads -= 1;
                    if g.len > 0 {
                        work_cv.notify_one(); // the wake-up that reached this worker was meant for a queued job
                    }
                    return;
                }
                if let Some((&p, _)) = g.queue.iter().find(|(_, q)| !q.is_empty()) {
                    let job = g.queue.get_mut(&p).unwrap().pop_front().unwrap();
                    g.len -= 1;
                    g.running += 1;
                    break Some(job);
                }
                if g.stop {
                    g.threads = g.threads.saturating_sub(1);
                    break None;
                }
                g.idle += 1;
                g = work_cv.wait(g).unwrap_or_else(|e| e.into_inner());
                g.idle -= 1;
            }
        };
        match job {
            Some(j) => {
                let _ = catch_unwind(AssertUnwindSafe(j));
                let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                g.running = g.running.saturating_sub(1);
                if g.len == 0 && g.running == 0 {
                    idle_cv.notify_all();
                }
            }
            None => return,
        }
    }
}

#[cfg(test)]
include!("pool.tests.rs");
