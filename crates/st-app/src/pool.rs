//! Bounded priority worker pools (plan 5.1): a lower priority number runs first, FIFO within one priority,
//! threads are created lazily up to the limit, a full queue refuses the job, a panicking job never kills a thread.

use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex};

pub const QUEUE_FULL: &str = "Background queue is full; try again shortly";

type Job = Box<dyn FnOnce() + Send + 'static>;

struct State {
    queue: BTreeMap<i32, VecDeque<Job>>,
    len: usize,
    threads: usize,
    idle: usize,
    stop: bool,
}

pub struct Pool {
    name: &'static str,
    max_threads: std::sync::atomic::AtomicUsize,
    max_queue: usize,
    state: Arc<(Mutex<State>, Condvar)>,
}

impl Pool {
    pub fn new(name: &'static str, max_threads: usize) -> Pool {
        Pool {
            name,
            max_threads: std::sync::atomic::AtomicUsize::new(max_threads),
            max_queue: 128,
            state: Arc::new((Mutex::new(State { queue: BTreeMap::new(), len: 0, threads: 0, idle: 0, stop: false }), Condvar::new())),
        }
    }

    /// Queue a job; `Err(QUEUE_FULL)` when 128 jobs already wait.
    pub fn submit(&self, priority: i32, job: impl FnOnce() + Send + 'static) -> Result<(), &'static str> {
        let (lock, cv) = &*self.state;
        let mut g = lock.lock().unwrap();
        if g.stop || g.len >= self.max_queue {
            return Err(QUEUE_FULL);
        }
        g.queue.entry(priority).or_default().push_back(Box::new(job));
        g.len += 1;
        if g.idle == 0 && g.threads < self.max_threads.load(std::sync::atomic::Ordering::SeqCst) {
            g.threads += 1;
            let st = self.state.clone();
            let name = format!("{}-{}", self.name, g.threads);
            if std::thread::Builder::new().name(name).spawn(move || worker(st)).is_err() {
                g.threads -= 1;
            }
        }
        cv.notify_one();
        Ok(())
    }

    /// Resize the pool: new work may use up to `n` threads at once (running threads finish their jobs).
    pub fn set_max_threads(&self, n: usize) {
        self.max_threads.store(n.clamp(1, 32), std::sync::atomic::Ordering::SeqCst);
    }

    pub fn pending(&self) -> usize {
        self.state.0.lock().unwrap().len
    }

    pub fn shutdown(&self) {
        let (lock, cv) = &*self.state;
        lock.lock().unwrap().stop = true;
        cv.notify_all();
    }
}

fn worker(st: Arc<(Mutex<State>, Condvar)>) {
    let (lock, cv) = &*st;
    loop {
        let job = {
            let mut g = lock.lock().unwrap();
            loop {
                if let Some((&p, _)) = g.queue.iter().find(|(_, q)| !q.is_empty()) {
                    let job = g.queue.get_mut(&p).unwrap().pop_front().unwrap();
                    g.len -= 1;
                    break Some(job);
                }
                if g.stop {
                    break None;
                }
                g.idle += 1;
                g = cv.wait(g).unwrap();
                g.idle -= 1;
            }
        };
        match job {
            Some(j) => {
                let _ = catch_unwind(AssertUnwindSafe(j));
            }
            None => return,
        }
    }
}

#[cfg(test)]
include!("pool.tests.rs");
