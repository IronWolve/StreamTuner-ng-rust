//! Icon textures for the window (plan 5.8, R8 §8.11): asked for lazily while rows are painted, fetched on a pool, kept
//! in bounded maps, retried after 2 s / 60 s, cancelled when the service changes, and repainted in coalesced batches.

use crate::icons::{IconMode, IconStore};
use crate::pool::Pool;
use gpui_kit::RenderImage;
use st_core::Row;
use st_net::CancelToken;
use st_store::settings::Settings;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SLOT_CAP: usize = 512;
const RETRY_CAP: usize = 1024;

#[derive(Clone)]
enum Slot {
    Ready(Arc<RenderImage>),
    InFlight,
    Retry,
    Miss,
}

enum Done {
    Station { key: String, epoch: u64, img: Option<Arc<RenderImage>>, derived: bool },
    Service { cid: String, epoch: u64, img: Option<Arc<RenderImage>> },
    Art { token: String, img: Option<Arc<RenderImage>> },
    Recache { key: String, title: String, img: Option<Arc<RenderImage>> },
}

struct State {
    slots: HashMap<String, Slot>,
    order: VecDeque<String>,
    retry_at: HashMap<String, Instant>,
    retry_order: VecDeque<String>,
    service: HashMap<String, Arc<RenderImage>>,
    service_asked: HashSet<String>,
    current_service: String,
    mode: IconMode,
    cancel: CancelToken,
    /// Station-icon generation: advances when the feed changes or the cache is cleared, and drops station replies from before.
    epoch: u64,
    /// Service-logo generation: advances only when the cache is cleared. A feed switch must not drop a sidebar logo,
    /// because its id stays in `service_asked` and is never requested again.
    svc_epoch: u64,
    dirty: bool,
    art: Option<(String, Arc<RenderImage>)>,
}

pub(crate) struct IconManager {
    store: IconStore,
    pool: Pool,
    settings: Settings,
    st: Mutex<State>,
    tx: Sender<Done>,
    rx: Mutex<Receiver<Done>>,
}

/// What a drain of finished work asks the window to do.
pub(crate) struct Drained {
    pub repaint: bool,
    pub messages: Vec<String>,
}

impl IconManager {
    pub fn new(store: IconStore, settings: Settings, threads: usize) -> IconManager {
        let (tx, rx) = channel();
        let mode = IconMode::from_setting(&settings.get_str("station_icon_mode", "small"));
        IconManager {
            store,
            pool: Pool::new("icons", threads.clamp(1, 32)),
            settings,
            st: Mutex::new(State {
                slots: HashMap::new(),
                order: VecDeque::new(),
                retry_at: HashMap::new(),
                retry_order: VecDeque::new(),
                service: HashMap::new(),
                service_asked: HashSet::new(),
                current_service: String::new(),
                mode,
                cancel: CancelToken::new(),
                epoch: 0,
                svc_epoch: 0,
                dirty: false,
                art: None,
            }),
            tx,
            rx: Mutex::new(rx),
        }
    }

    pub fn set_threads(&self, n: usize) {
        self.pool.set_max_threads(n);
    }

    pub fn refresh_mode(&self) {
        let m = IconMode::from_setting(&self.settings.get_str("station_icon_mode", "small"));
        self.st.lock().unwrap().mode = m;
    }

    fn small(st: &State) -> bool {
        st.mode != IconMode::Full
    }

    /// Switching service cancels every pending icon job and forgets what was in flight.
    pub fn set_current_service(&self, cid: &str) {
        let mut st = self.st.lock().unwrap();
        if st.current_service == cid {
            return;
        }
        st.current_service = cid.to_string();
        st.cancel.cancel();
        st.cancel = CancelToken::new();
        st.epoch += 1;
        st.slots.retain(|_, s| !matches!(s, Slot::InFlight));
        let keep: HashSet<String> = st.slots.keys().cloned().collect();
        st.order.retain(|k| keep.contains(k));
    }

    fn trim(st: &mut State) {
        while st.slots.len() > SLOT_CAP {
            match st.order.pop_front() {
                Some(k) => {
                    st.slots.remove(&k);
                }
                None => break,
            }
        }
        while st.retry_at.len() > RETRY_CAP {
            match st.retry_order.pop_front() {
                Some(k) => {
                    st.retry_at.remove(&k);
                }
                None => break,
            }
        }
    }

    pub fn service_image(&self, cid: &str) -> Option<Arc<RenderImage>> {
        self.st.lock().unwrap().service.get(cid).cloned()
    }

    /// The icon for a row: its own when cached (a fetch starts when it is not), else its service's.
    pub fn lookup(&self, row: &Row) -> Option<Arc<RenderImage>> {
        let mut st = self.st.lock().unwrap();
        let source = row.source.clone().unwrap_or_else(|| st.current_service.clone());
        let svc = st.service.get(&source).cloned();
        if st.mode == IconMode::Off {
            return svc;
        }
        let (kind, ident) = if !row.favicon.is_empty() {
            ('f', row.favicon.clone())
        } else if !row.url.is_empty() && self.settings.get_bool(&format!("stream_icons_{source}"), true) {
            ('d', row.url.clone())
        } else {
            return svc;
        };
        let key = format!("{kind}:{ident}");
        match st.slots.get(&key).cloned() {
            Some(Slot::Ready(i)) => return Some(i),
            Some(Slot::InFlight) | Some(Slot::Miss) => return svc,
            Some(Slot::Retry) => {
                if !st.retry_at.get(&key).is_some_and(|t| Instant::now() >= *t) {
                    return svc;
                }
            }
            None => {}
        }
        st.slots.insert(key.clone(), Slot::InFlight);
        st.order.push_back(key.clone());
        Self::trim(&mut st);
        let (store, tx, cancel, epoch, small) = (self.store.clone(), self.tx.clone(), st.cancel.clone(), st.epoch, Self::small(&st));
        let row = row.clone();
        let derived = kind == 'd';
        let job_key = key.clone();
        let submitted = self.pool.submit(0, move || {
            let path = if derived { store.best_station_icon(&row, small, false, Some(&cancel)) } else { store.station_icon(&row.favicon, small, Some(&cancel)) };
            let img = path.and_then(|p| std::fs::read(p).ok()).and_then(|b| st_ui::render_image_from_bytes(&b));
            let _ = tx.send(Done::Station { key: job_key, epoch, img, derived });
        });
        if submitted.is_err() {
            // a full queue is retried after 2 s
            st.slots.insert(key.clone(), Slot::Retry);
            st.retry_at.insert(key.clone(), Instant::now() + Duration::from_secs(2));
            st.retry_order.push_back(key);
        }
        svc
    }

    /// Ask for the sidebar icon of each service that has a homepage and none yet.
    pub fn request_services(&self, services: &[(String, String)]) {
        let mut st = self.st.lock().unwrap();
        for (cid, home) in services {
            if home.is_empty() || !st.service_asked.insert(cid.clone()) {
                continue;
            }
            let (store, tx, epoch, small) = (self.store.clone(), self.tx.clone(), st.svc_epoch, Self::small(&st));
            let (cid, home) = (cid.clone(), home.clone());
            let _ = self.pool.submit(5, move || {
                let img = store.service_icon(&cid, &home, small, None).and_then(|p| std::fs::read(p).ok()).and_then(|b| st_ui::render_image_from_bytes(&b));
                let _ = tx.send(Done::Service { cid, epoch, img });
            });
        }
    }

    /// Right-click a service → Refresh Icon.
    pub fn refresh_service(&self, cid: &str, home: &str) {
        self.store.forget_service_icon(cid);
        {
            let mut st = self.st.lock().unwrap();
            st.service.remove(cid);
            st.service_asked.remove(cid);
        }
        self.request_services(&[(cid.to_string(), home.to_string())]);
    }

    /// The art box asks even when the mode is Off.
    pub fn request_art(&self, row: &Row) {
        let st = self.st.lock().unwrap();
        let (store, tx, small, row2) = (self.store.clone(), self.tx.clone(), Self::small(&st), row.clone());
        let token = row.url.clone();
        drop(st);
        let _ = self.pool.submit(2, move || {
            let img = store.best_station_icon(&row2, small, false, None).and_then(|p| std::fs::read(p).ok()).and_then(|b| st_ui::render_image_from_bytes(&b));
            let _ = tx.send(Done::Art { token, img });
        });
    }

    pub fn art_for(&self, url: &str) -> Option<Arc<RenderImage>> {
        self.st.lock().unwrap().art.as_ref().filter(|(t, _)| t == url).map(|(_, i)| i.clone())
    }

    pub fn clear_art(&self) {
        self.st.lock().unwrap().art = None;
    }

    /// "Recache icon": forget the stored files for this station and fetch again.
    pub fn recache(&self, row: &Row) {
        let st = self.st.lock().unwrap();
        let (store, tx, small, row2) = (self.store.clone(), self.tx.clone(), Self::small(&st), row.clone());
        let key = if !row.favicon.is_empty() { format!("f:{}", row.favicon) } else { format!("d:{}", row.url) };
        drop(st);
        let title = row.title.clone();
        let _ = self.pool.submit(1, move || {
            let img = store.best_station_icon(&row2, small, true, None).and_then(|p| std::fs::read(p).ok()).and_then(|b| st_ui::render_image_from_bytes(&b));
            let _ = tx.send(Done::Recache { key, title, img });
        });
    }

    /// A newly favourited station without an icon: stamp the derived icon's URL onto the saved favourite.
    pub fn derive_for_favorite(&self, row: &Row, bookmarks: st_store::lists::Bookmarks) {
        let (store, row) = (self.store.clone(), row.clone());
        let _ = self.pool.submit(3, move || {
            if let Some(url) = store.derive_favicon_url(&row, None) {
                let _ = bookmarks.set_favicon(&row.url, &url);
            }
        });
    }

    /// Options: Clear icon cache. Everything cached or in flight is dropped; returns the number of files removed.
    pub fn clear_all(&self) -> usize {
        let n = self.store.clear();
        let mut st = self.st.lock().unwrap();
        st.cancel.cancel();
        st.cancel = CancelToken::new();
        st.epoch += 1;
        st.svc_epoch += 1;
        st.slots.clear();
        st.order.clear();
        st.retry_at.clear();
        st.retry_order.clear();
        st.service.clear();
        st.service_asked.clear();
        st.art = None;
        st.dirty = true;
        n
    }

    /// Apply finished fetches; the window repaints once per 150 ms when `repaint` is set.
    pub fn drain(&self) -> Drained {
        let rx = self.rx.lock().unwrap();
        let mut st = self.st.lock().unwrap();
        let mut out = Drained { repaint: false, messages: Vec::new() };
        while let Ok(done) = rx.try_recv() {
            match done {
                Done::Station { key, epoch, img, derived } => {
                    if epoch != st.epoch {
                        continue;
                    }
                    match img {
                        Some(i) => {
                            st.slots.insert(key.clone(), Slot::Ready(i));
                            st.retry_at.remove(&key);
                        }
                        None if derived => {
                            st.slots.insert(key.clone(), Slot::Miss);
                        }
                        None => {
                            st.slots.insert(key.clone(), Slot::Retry);
                            st.retry_at.insert(key.clone(), Instant::now() + Duration::from_secs(60));
                            st.retry_order.push_back(key.clone());
                        }
                    }
                    Self::trim(&mut st);
                    out.repaint = true;
                }
                Done::Service { cid, epoch, img } => {
                    if epoch == st.svc_epoch {
                        if let Some(i) = img {
                            st.service.insert(cid, i);
                            out.repaint = true;
                        }
                    }
                }
                Done::Art { token, img } => {
                    if let Some(i) = img {
                        st.art = Some((token, i));
                        out.repaint = true;
                    }
                }
                Done::Recache { key, title, img } => match img {
                    Some(i) => {
                        let sz = i.size(0);
                        out.messages.push(format!("Re-cached icon for {title}  ({}\u{d7}{})", i32::from(sz.width), i32::from(sz.height)));
                        st.slots.insert(key.clone(), Slot::Ready(i));
                        st.order.push_back(key);
                        out.repaint = true;
                    }
                    None => out.messages.push(format!("No broadcaster logo found for {title}")),
                },
            }
        }
        if st.dirty {
            st.dirty = false;
            out.repaint = true;
        }
        out
    }
}

#[cfg(test)]
include!("icons_ui.tests.rs");
