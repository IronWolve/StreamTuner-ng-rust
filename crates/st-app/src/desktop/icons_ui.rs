//! Icon textures for the window (plan 5.8, R8 §8.11): asked for lazily while rows are painted, fetched on a pool, kept
//! in bounded maps, retried after 2 s / 60 s, cancelled when the service changes, and repainted in coalesced batches.

use crate::icons::{IconMode, IconStore};
use crate::pool::Pool;
use gpui_kit::RenderImage;
use image::imageops::FilterType;
use image::RgbaImage;
use st_core::Row;
use st_net::CancelToken;
use st_store::settings::Settings;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SLOT_CAP: usize = 512;
/// Decoded pixels the station slots may hold in all (plan 9.3): the count above is kept for parity, bytes bound it as well.
const ICON_BYTES_CAP: usize = 64 << 20;
const RETRY_CAP: usize = 1024;
/// Longest side of a station icon kept for the table. Its cells paint it at 16 px, so this stays sharp on a dense
/// screen without holding a 1024 px picture per row.
const CELL_PX: u32 = 128;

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
    /// Bytes of the pictures held by `Slot::Ready` slots (width x height x 4).
    bytes: usize,
    /// Pictures that left the maps; the window drops their textures on its next tick (`Drained::release`).
    release: Vec<Arc<RenderImage>>,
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
    /// Pictures the window must drop from its texture atlas (`Context::drop_image`); only the window can do that.
    pub release: Vec<Arc<RenderImage>>,
}

fn image_bytes(i: &RenderImage) -> usize {
    let s = i.size(0);
    i32::from(s.width).max(0) as usize * i32::from(s.height).max(0) as usize * 4
}

/// Shrink a picture so its longer side is at most `CELL_PX`, keeping the aspect ratio; a smaller one is left alone.
fn fit_cell(img: RgbaImage) -> RgbaImage {
    let (w, h) = img.dimensions();
    let long = u64::from(w.max(h));
    if long <= u64::from(CELL_PX) {
        return img;
    }
    let side = |v: u32| ((u64::from(v) * u64::from(CELL_PX) / long) as u32).max(1);
    image::imageops::resize(&img, side(w), side(h), FilterType::Triangle)
}

/// A station icon as a texture for the table cells: decoded, then shrunk to `CELL_PX`. The icon files on disk keep
/// their size, and the art box and the service logos decode on their own paths.
fn cell_image(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    st_ui::wallpaper::decode(bytes).map(|i| st_ui::wallpaper::to_render_image(fit_cell(i)))
}

/// Cancel queued icon jobs and forget the slots that were still fetching. A picture already kept stays.
fn drop_pending_slots(st: &mut State) {
    st.cancel.cancel();
    st.cancel = CancelToken::new();
    st.epoch += 1;
    st.slots.retain(|_, s| !matches!(s, Slot::InFlight));
    st.order.retain(|k| st.slots.contains_key(k));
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
                bytes: 0,
                release: Vec::new(),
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
        drop_pending_slots(&mut st);
    }

    /// The list changed. Queued icon jobs for the list just left are dropped. Pictures already kept stay.
    pub fn drop_pending(&self) {
        drop_pending_slots(&mut self.st.lock().unwrap());
    }

    /// Put `slot` under `key`, keeping `order` (one entry per slot) and `bytes` (the Ready pictures) in step.
    /// A picture it replaces goes to `release`.
    fn put(st: &mut State, key: &str, slot: Slot) {
        if let Slot::Ready(i) = &slot {
            st.bytes += image_bytes(i);
        }
        match st.slots.insert(key.to_string(), slot) {
            None => st.order.push_back(key.to_string()),
            Some(Slot::Ready(old)) => {
                st.bytes = st.bytes.saturating_sub(image_bytes(&old));
                st.release.push(old);
            }
            Some(_) => {}
        }
    }

    /// A fetch is about to start for `key`.
    fn begin(st: &mut State, key: &str) {
        Self::put(st, key, Slot::InFlight);
        Self::trim(st);
    }

    /// Evict the oldest slots until both caps hold; their pictures go to `release`.
    fn trim(st: &mut State) {
        while st.slots.len() > SLOT_CAP || st.bytes > ICON_BYTES_CAP {
            let Some(k) = st.order.pop_front() else { break };
            if let Some(Slot::Ready(i)) = st.slots.remove(&k) {
                st.bytes = st.bytes.saturating_sub(image_bytes(&i));
                st.release.push(i);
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

    /// The service whose icon switch and logo apply to this row. A saved favourite keeps its own
    /// source; a row without one uses the list on screen.
    pub fn current_service(&self) -> String {
        self.st.lock().unwrap().current_service.clone()
    }

    /// A derived picture already kept for this station.
    fn derived_ready(st: &State, url: &str) -> Option<Arc<RenderImage>> {
        if url.is_empty() {
            return None;
        }
        match st.slots.get(&format!("d:{url}")) {
            Some(Slot::Ready(i)) => Some(i.clone()),
            _ => None,
        }
    }

    /// What to draw while the row's own icon is not ready: the derived picture if we have it, else the service logo.
    fn hold(st: &State, row: &Row, svc: Option<Arc<RenderImage>>) -> Option<Arc<RenderImage>> {
        Self::derived_ready(st, &row.url).or(svc)
    }

    /// The icon for a row: its own when cached (a fetch starts when it is not), else its service's.
    pub fn lookup(&self, row: &Row) -> Option<Arc<RenderImage>> {
        let mut st = self.st.lock().unwrap();
        let source = row.source.as_deref().unwrap_or(st.current_service.as_str());
        let svc = st.service.get(source).cloned();
        if st.mode == IconMode::Off {
            return svc;
        }
        let (kind, ident) = if !row.favicon.is_empty() {
            ('f', row.favicon.as_str())
        } else if !row.url.is_empty() && self.settings.get_bool(&format!("stream_icons_{source}"), true) {
            ('d', row.url.as_str())
        } else {
            return svc;
        };
        let key = format!("{kind}:{ident}");
        match st.slots.get(&key) {
            Some(Slot::Ready(i)) => return Some(i.clone()),
            Some(Slot::InFlight) | Some(Slot::Miss) => return Self::hold(&st, row, svc),
            Some(Slot::Retry) => {
                if !st.retry_at.get(&key).is_some_and(|t| Instant::now() >= *t) {
                    return Self::hold(&st, row, svc);
                }
            }
            None => {}
        }
        Self::begin(&mut st, &key);
        let held = Self::hold(&st, row, svc);
        let (store, tx, cancel, epoch, small) = (self.store.clone(), self.tx.clone(), st.cancel.clone(), st.epoch, Self::small(&st));
        let row = row.clone();
        let derived = kind == 'd';
        let job_key = key.clone();
        // in front of the waiting jobs: this row is painted now, the ones queued earlier belong to rows that have scrolled away
        let submitted = self.pool.submit_front(0, move || {
            let path = if derived { store.best_station_icon(&row, small, false, Some(&cancel)) } else { store.station_icon(&row.favicon, small, Some(&cancel)) };
            let img = path.and_then(|p| std::fs::read(p).ok()).and_then(|b| cell_image(&b));
            let _ = tx.send(Done::Station { key: job_key, epoch, img, derived });
        });
        if submitted.is_err() {
            // a full queue is retried after 2 s
            Self::put(&mut st, &key, Slot::Retry);
            st.retry_at.insert(key.clone(), Instant::now() + Duration::from_secs(2));
            st.retry_order.push_back(key);
        }
        held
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
        let (slots, service, art) = (std::mem::take(&mut st.slots), std::mem::take(&mut st.service), st.art.take());
        st.release.extend(slots.into_values().filter_map(|s| if let Slot::Ready(i) = s { Some(i) } else { None }));
        st.release.extend(service.into_values());
        st.release.extend(art.map(|(_, i)| i));
        st.bytes = 0;
        st.order.clear();
        st.retry_at.clear();
        st.retry_order.clear();
        st.service_asked.clear();
        st.dirty = true;
        n
    }

    /// Apply finished fetches; the window repaints once per 150 ms when `repaint` is set.
    pub fn drain(&self) -> Drained {
        let rx = self.rx.lock().unwrap();
        let mut st = self.st.lock().unwrap();
        let mut out = Drained { repaint: false, messages: Vec::new(), release: Vec::new() };
        while let Ok(done) = rx.try_recv() {
            match done {
                Done::Station { key, epoch, img, derived } => {
                    if epoch != st.epoch {
                        continue;
                    }
                    if !st.slots.contains_key(&key) {
                        // trimmed while the fetch ran: keeping the picture would put it outside the caps for good
                        if let Some(i) = img {
                            st.release.push(i);
                        }
                        continue;
                    }
                    match img {
                        Some(i) => {
                            Self::put(&mut st, &key, Slot::Ready(i));
                            st.retry_at.remove(&key);
                        }
                        None if derived => Self::put(&mut st, &key, Slot::Miss),
                        None => {
                            Self::put(&mut st, &key, Slot::Retry);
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
                        Self::put(&mut st, &key, Slot::Ready(i));
                        Self::trim(&mut st);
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
        out.release = std::mem::take(&mut st.release);
        out
    }
}

#[cfg(test)]
include!("icons_ui.tests.rs");
