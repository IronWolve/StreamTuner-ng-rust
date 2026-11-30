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
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SLOT_CAP: usize = 512;
/// Decoded pixels the station slots may hold in all (plan 9.3): the count above is kept for parity, bytes bound it as well.
const ICON_BYTES_CAP: usize = 64 << 20;
/// Longest side of a station icon kept for the table. Its cells paint it at 16 px, so this stays sharp on a dense
/// screen without holding a 1024 px picture per row.
const CELL_PX: u32 = 128;
/// Longest side of a decoded sidebar service logo texture.
const SERVICE_PX: u32 = 128;
/// Longest side of a decoded art-box texture (2x dense-screen cap for the 140 px box).
const ART_PX: u32 = 280;

#[derive(Clone)]
enum Slot {
    Ready(Arc<RenderImage>),
    InFlight,
    Retry(Instant),
    Miss,
}

#[derive(Clone, Copy)]
enum ServiceSlot {
    InFlight,
    Ready,
    Retry(Instant),
}

enum Done {
    Station { key: String, epoch: u64, img: Option<Arc<RenderImage>>, derived: bool },
    Service { cid: String, epoch: u64, img: Option<Arc<RenderImage>> },
    Art { revision: u64, token: String, img: Option<Arc<RenderImage>> },
    /// `stored`: the pixel size of the picture file that was written, which the table picture is shrunk from.
    Recache { epoch: u64, key: String, row: Box<Row>, img: Option<(Arc<RenderImage>, (u32, u32))> },
}

struct State {
    slots: HashMap<String, Slot>,
    order: VecDeque<String>,
    service: HashMap<String, Arc<RenderImage>>,
    service_slots: HashMap<String, ServiceSlot>,
    current_service: String,
    mode: IconMode,
    cancel: CancelToken,
    /// Station-icon generation: advances when the feed changes or the cache is cleared, and drops station replies from before.
    epoch: u64,
    /// Service-logo generation: advances only when the cache is cleared. A feed switch must not drop a sidebar logo,
    /// because its slot stays in `service_slots`.
    svc_epoch: u64,
    dirty: bool,
    clearing: usize,
    art: Option<(String, Arc<RenderImage>)>,
    art_wanted: Option<Row>,
    art_revision: u64,
    art_requested: bool,
    art_cancel: CancelToken,
    cache_cancel: CancelToken,
    /// Bytes of the pictures held by `Slot::Ready` slots (width x height x 4).
    bytes: usize,
    /// Pictures that left the maps; the window drops their textures on its next tick (`Drained::release`).
    release: Vec<Arc<RenderImage>>,
}

pub(crate) struct IconManager {
    store: IconStore,
    pool: Pool,
    important: Pool,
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

/// Shrink a picture so its longer side is at most `max_side`, keeping the aspect ratio; a smaller one is left alone.
fn fit_side(img: RgbaImage, max_side: u32) -> RgbaImage {
    let (w, h) = img.dimensions();
    let long = u64::from(w.max(h));
    if long <= u64::from(max_side) {
        return img;
    }
    let side = |v: u32| ((u64::from(v) * u64::from(max_side) / long) as u32).max(1);
    image::imageops::resize(&img, side(w), side(h), FilterType::Triangle)
}

fn capped_image(bytes: &[u8], max_side: u32) -> Option<Arc<RenderImage>> {
    st_ui::wallpaper::decode(bytes).map(|i| st_ui::wallpaper::to_render_image(fit_side(i, max_side)))
}

/// A station icon as a texture for the table cells: decoded, then shrunk to `CELL_PX`. The icon files on disk keep
/// their size, and the art box and the service logos cap to their own display bounds.
fn cell_image(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    capped_image(bytes, CELL_PX)
}

fn service_texture(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    capped_image(bytes, SERVICE_PX)
}

fn art_texture(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    capped_image(bytes, ART_PX)
}

/// A re-fetched icon: the table picture, and the stored file's own size as its header gives it.
fn recached(bytes: &[u8]) -> Option<(Arc<RenderImage>, (u32, u32))> {
    let size = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?.into_dimensions().ok()?;
    Some((cell_image(bytes)?, size))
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
            important: Pool::new("artwork", 2),
            settings,
            st: Mutex::new(State {
                slots: HashMap::new(),
                order: VecDeque::new(),
                service: HashMap::new(),
                service_slots: HashMap::new(),
                current_service: String::new(),
                mode,
                cancel: CancelToken::new(),
                epoch: 0,
                svc_epoch: 0,
                dirty: false,
                clearing: 0,
                art: None,
                art_wanted: None,
                art_revision: 0,
                art_requested: false,
                art_cancel: CancelToken::new(),
                cache_cancel: CancelToken::new(),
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

    /// Re-read the station icon mode setting; returns true only when the mode changed.
    pub fn refresh_mode(&self) -> bool {
        let m = IconMode::from_setting(&self.settings.get_str("station_icon_mode", "small"));
        let mut st = self.st.lock().unwrap();
        if st.mode == m {
            return false;
        }
        st.mode = m;
        true
    }

    /// Whether any station icon or service logo has a pending retry deadline.
    pub fn has_pending_retries(&self) -> bool {
        let st = self.st.lock().unwrap();
        st.slots.values().any(|s| matches!(s, Slot::Retry(_)))
            || st.service_slots.values().any(|s| matches!(s, ServiceSlot::Retry(_)))
    }

    /// Cancel in-flight icon work, drop queued jobs, and stop both worker pools.
    pub fn shutdown(&self) {
        if let Ok(mut st) = self.st.lock() {
            st.cancel.cancel();
            st.art_cancel.cancel();
            st.cache_cancel.cancel();
            st.art_wanted = None;
            st.art_requested = false;
            st.epoch += 1;
            st.svc_epoch += 1;
            st.art_revision += 1;
        }
        self.pool.discard_pending();
        self.important.discard_pending();
        self.pool.shutdown();
        self.important.shutdown();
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
        self.pool.discard_pending();
    }

    /// The list changed. Queued icon jobs for the list just left are dropped. Pictures already kept stay.
    pub fn drop_pending(&self) {
        drop_pending_slots(&mut self.st.lock().unwrap());
        self.pool.discard_pending();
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
        if st.mode == IconMode::Off || st.clearing != 0 {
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
            Some(Slot::Retry(at)) if Instant::now() < *at => return Self::hold(&st, row, svc),
            _ => {}
        }
        Self::begin(&mut st, &key);
        let held = Self::hold(&st, row, svc);
        let (store, tx, cancel, epoch, small) = (self.store.clone(), self.tx.clone(), st.cancel.clone(), st.epoch, Self::small(&st));
        let row = row.clone();
        let derived = kind == 'd';
        let job_key = key.clone();
        // in front of the waiting jobs: this row is painted now, the ones queued earlier belong to rows that have scrolled away
        let submitted = self.pool.submit_front(0, move || {
            if cancel.is_cancelled() {
                return;
            }
            let path = if derived { store.best_station_icon(&row, small, false, Some(&cancel)) } else { store.station_icon(&row.favicon, small, Some(&cancel)) };
            let img = path.and_then(|p| std::fs::read(p).ok()).and_then(|b| cell_image(&b));
            let _ = tx.send(Done::Station { key: job_key, epoch, img, derived });
        });
        if submitted.is_err() {
            // a full queue is retried after 2 s
            Self::put(&mut st, &key, Slot::Retry(Instant::now() + Duration::from_secs(2)));
        }
        held
    }

    /// Ask for service images after admitting each job. Row icons use a separate pool.
    pub fn request_services(&self, services: &[(String, String)]) {
        let mut st = self.st.lock().unwrap();
        if st.clearing != 0 {
            return;
        }
        let now = Instant::now();
        for (cid, home) in services {
            if home.is_empty() {
                continue;
            }
            match st.service_slots.get(cid) {
                Some(ServiceSlot::InFlight | ServiceSlot::Ready) => continue,
                Some(ServiceSlot::Retry(at)) if now < *at => continue,
                _ => {}
            }
            if self.submit_service(&st, cid, home, false) {
                st.service_slots.insert(cid.clone(), ServiceSlot::InFlight);
            } else {
                st.service_slots.insert(cid.clone(), ServiceSlot::Retry(now + Duration::from_secs(2)));
            }
        }
    }

    fn submit_service(&self, st: &State, cid: &str, home: &str, refresh: bool) -> bool {
        let (store, tx, epoch, small, cancel) = (self.store.clone(), self.tx.clone(), st.svc_epoch, Self::small(st), st.cache_cancel.clone());
        let (cid, home) = (cid.to_string(), home.to_string());
        self.important.submit(if refresh { 0 } else { 5 }, move || {
            if cancel.is_cancelled() {
                return;
            }
            if refresh {
                store.forget_service_icon(&cid, &cancel);
            }
            let img = store.service_icon(&cid, &home, small, Some(&cancel)).and_then(|p| std::fs::read(p).ok()).and_then(|b| service_texture(&b));
            let _ = tx.send(Done::Service { cid, epoch, img });
        }).is_ok()
    }

    /// Right-click a service → Refresh Icon.
    pub fn refresh_service(&self, cid: &str, home: &str) {
        let mut st = self.st.lock().unwrap();
        if st.clearing == 0 && self.submit_service(&st, cid, home, true) {
            st.service_slots.insert(cid.to_string(), ServiceSlot::InFlight);
        }
    }

    fn reset_art(st: &mut State) {
        st.art_cancel.cancel();
        st.art_cancel = CancelToken::new();
        st.art_revision += 1;
        st.art_requested = false;
        if let Some((_, old)) = st.art.take() {
            st.release.push(old);
        }
    }

    /// The art box asks even when the mode is Off. Keep the latest request when the queue is busy.
    pub fn request_art(&self, row: &Row) {
        let mut st = self.st.lock().unwrap();
        Self::reset_art(&mut st);
        st.art_wanted = Some(row.clone());
        self.submit_art(&mut st);
    }

    /// The art box shows this station and its stored files have just changed: ask for its picture once more. The old
    /// one stays up until the new one arrives.
    fn renew_art(st: &mut State, row: Row) {
        if st.art_wanted.as_ref().is_none_or(|wanted| wanted.url != row.url) {
            return;
        }
        st.art_cancel.cancel();
        st.art_cancel = CancelToken::new();
        st.art_revision += 1;
        st.art_requested = false;
        st.art_wanted = Some(row);
    }

    fn submit_art(&self, st: &mut State) {
        let Some(row) = st.art_wanted.as_ref().filter(|_| !st.art_requested && st.clearing == 0).cloned() else { return };
        let (store, tx, small, revision, cancel) = (self.store.clone(), self.tx.clone(), Self::small(st), st.art_revision, st.art_cancel.clone());
        st.art_requested = self.important.submit_front(0, move || {
            if cancel.is_cancelled() {
                return;
            }
            let img = store.best_station_icon(&row, small, false, Some(&cancel)).and_then(|p| std::fs::read(p).ok()).and_then(|b| art_texture(&b));
            let _ = tx.send(Done::Art { revision, token: row.url, img });
        }).is_ok();
    }

    pub fn art_for(&self, url: &str) -> Option<Arc<RenderImage>> {
        self.st.lock().unwrap().art.as_ref().filter(|(t, _)| t == url).map(|(_, i)| i.clone())
    }

    pub fn clear_art(&self) {
        let mut st = self.st.lock().unwrap();
        Self::reset_art(&mut st);
        st.art_wanted = None;
    }

    /// "Recache icon": forget the stored files for this station and fetch again.
    pub fn recache(&self, row: &Row) -> bool {
        let st = self.st.lock().unwrap();
        if st.clearing != 0 {
            return false;
        }
        let (store, tx, small, epoch, cancel, row2) = (self.store.clone(), self.tx.clone(), Self::small(&st), st.svc_epoch, st.cache_cancel.clone(), row.clone());
        let key = if !row.favicon.is_empty() { format!("f:{}", row.favicon) } else { format!("d:{}", row.url) };
        drop(st);
        self.important.submit(1, move || {
            if cancel.is_cancelled() {
                return;
            }
            let img = store.best_station_icon(&row2, small, true, Some(&cancel)).and_then(|p| std::fs::read(p).ok()).and_then(|b| recached(&b));
            let _ = tx.send(Done::Recache { epoch, key, row: Box::new(row2), img });
        }).is_ok()
    }

    /// A newly favourited station without an icon: stamp the derived icon's URL onto the saved favourite.
    pub fn derive_for_favorite(&self, row: &Row, bookmarks: st_store::lists::Bookmarks) {
        let cancel = self.st.lock().unwrap().cache_cancel.clone();
        let (store, row) = (self.store.clone(), row.clone());
        let _ = self.important.submit(3, move || {
            if cancel.is_cancelled() {
                return;
            }
            if let Some(url) = store.derive_favicon_url(&row, Some(&cancel)) {
                if !cancel.is_cancelled() {
                    let _ = bookmarks.set_favicon(&row.url, &url);
                }
            }
        });
    }

    /// Options: Clear icon cache. Everything cached or in flight is dropped; returns the number of files removed.
    pub fn clear_all(&self) -> usize {
        let mut st = self.st.lock().unwrap();
        st.clearing += 1;
        st.cancel.cancel();
        st.cancel = CancelToken::new();
        st.epoch += 1;
        st.svc_epoch += 1;
        st.cache_cancel.cancel();
        st.cache_cancel = CancelToken::new();
        Self::reset_art(&mut st);
        self.pool.discard_pending();
        let (slots, service) = (std::mem::take(&mut st.slots), std::mem::take(&mut st.service));
        st.release.extend(slots.into_values().filter_map(|s| if let Slot::Ready(i) = s { Some(i) } else { None }));
        st.release.extend(service.into_values());
        st.bytes = 0;
        st.order.clear();
        st.service_slots.clear();
        st.dirty = true;
        drop(st);
        let n = self.store.clear();
        let mut st = self.st.lock().unwrap();
        st.clearing -= 1;
        if st.clearing == 0 {
            st.dirty = true;
        }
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
                        }
                        None if derived => Self::put(&mut st, &key, Slot::Miss),
                        None => {
                            Self::put(&mut st, &key, Slot::Retry(Instant::now() + Duration::from_secs(60)));
                        }
                    }
                    Self::trim(&mut st);
                    out.repaint = true;
                }
                Done::Service { cid, epoch, img } => {
                    if epoch == st.svc_epoch {
                        match img {
                            Some(i) => {
                                st.service_slots.insert(cid.clone(), ServiceSlot::Ready);
                                if let Some(old) = st.service.insert(cid, i) {
                                    st.release.push(old);
                                }
                                out.repaint = true;
                            }
                            None => {
                                st.service_slots.insert(cid, ServiceSlot::Retry(Instant::now() + Duration::from_secs(60)));
                            }
                        }
                    }
                }
                Done::Art { revision, token, img } if revision == st.art_revision => {
                    if let Some(i) = img {
                        if let Some((_, old)) = st.art.replace((token, i)) {
                            st.release.push(old);
                        }
                        out.repaint = true;
                    }
                }
                Done::Recache { epoch, key, row, img } if epoch == st.svc_epoch => match img {
                    Some((i, (w, h))) => {
                        out.messages.push(format!("Re-cached icon for {}  ({w}\u{d7}{h})", row.title));
                        Self::put(&mut st, &key, Slot::Ready(i));
                        Self::trim(&mut st);
                        Self::renew_art(&mut st, *row);
                        out.repaint = true;
                    }
                    None => out.messages.push(format!("No broadcaster logo found for {}", row.title)),
                },
                _ => {}
            }
        }
        self.submit_art(&mut st);
        if st.dirty {
            st.dirty = false;
            out.repaint = true;
        }
        out.release = std::mem::take(&mut st.release);
        out
    }
}

impl Drop for IconManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
include!("icons_ui.tests.rs");
