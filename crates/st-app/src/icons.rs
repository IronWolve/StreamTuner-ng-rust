//! Station and service icons on disk (plan 5.8): fetching, validation, re-encoding to PNG, the file naming, the 24 h
//! "no logo" markers and the size and count budget. No GUI types here; the window turns stored PNG files into textures.

use image::imageops::FilterType;
use regex::Regex;
use sha1::{Digest, Sha1};
use st_core::security::valid_url;
use st_core::Row;
use st_net::{CancelToken, HttpService, RequestOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

pub const ICON_PX: u32 = 64;
pub const FULL_PX: u32 = 1024;
pub const MAX_ICON_BYTES: u64 = 16 << 20;
pub const MAX_PIXELS: u64 = 16_000_000;
pub const CACHE_BYTES: u64 = 128 << 20;
pub const CACHE_FILES: usize = 4096;
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(4);
pub const MISS_TTL: Duration = Duration::from_secs(86_400);
const MIN_BODY: usize = 70;

/// Options → Station icons: Off (service logos only), On (up to 1024 px), Downscaled (64 px, the default).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconMode {
    Off,
    Full,
    Small,
}

impl IconMode {
    pub fn from_setting(s: &str) -> IconMode {
        match s {
            "off" => IconMode::Off,
            "full" => IconMode::Full,
            _ => IconMode::Small,
        }
    }
}

/// `sha1(url as UTF-8)` hex, first 16 characters.
pub fn hash16(s: &str) -> String {
    use std::fmt::Write as _;
    let d = Sha1::digest(s.as_bytes());
    let mut hex = String::with_capacity(16);
    for b in d.iter().take(8) {
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

fn is_svg(data: &[u8]) -> bool {
    data.starts_with(b"<svg") || data.starts_with(b"<?xml")
}

/// Raw network bytes reach an image decoder only here; the cache never holds the original bytes, only a re-encoded
/// PNG at most 64 px (1024 px in full mode) on its longer edge. Small images are scaled up to the edge as well.
pub fn decode_icon(data: &[u8], small: bool) -> Option<Vec<u8>> {
    if data.is_empty() || data.len() as u64 > MAX_ICON_BYTES || is_svg(data) {
        return None;
    }
    let reader = image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format().ok()?;
    let (w, h) = reader.into_dimensions().ok()?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return None;
    }
    let img = image::load_from_memory(data).ok()?;
    let edge = if small { ICON_PX } else { FULL_PX };
    let scaled = img.resize(edge, edge, FilterType::CatmullRom);
    let mut out = Vec::new();
    scaled.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).ok()?;
    Some(out)
}

/// `max(width, height)` read from the header of PNG, GIF, ICO or JPEG bytes; 0 when it cannot be told.
pub fn img_size(d: &[u8]) -> u32 {
    let be32 = |i: usize| d.get(i..i + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
    if d.starts_with(b"\x89PNG\r\n\x1a\n") {
        return match (be32(16), be32(20)) {
            (Some(w), Some(h)) => w.max(h),
            _ => 0,
        };
    }
    if d.starts_with(b"GIF") {
        return match (d.get(6..8), d.get(8..10)) {
            (Some(w), Some(h)) => u32::from(u16::from_le_bytes([w[0], w[1]])).max(u32::from(u16::from_le_bytes([h[0], h[1]]))),
            _ => 0,
        };
    }
    if d.starts_with(b"\x00\x00\x01\x00") {
        let Some(count) = d.get(4..6).map(|b| usize::from(u16::from_le_bytes([b[0], b[1]]))) else { return 0 };
        let mut best = 0u32;
        for i in 0..count {
            let off = 6 + 16 * i;
            let (Some(w), Some(h)) = (d.get(off), d.get(off + 1)) else { return 0 };
            let (w, h) = (if *w == 0 { 256 } else { u32::from(*w) }, if *h == 0 { 256 } else { u32::from(*h) });
            best = best.max(w.max(h));
        }
        return best;
    }
    if d.starts_with(b"\xff\xd8") {
        let mut i = 2usize;
        while i + 9 < d.len() {
            if d[i] != 0xFF {
                i += 1;
                continue;
            }
            let mk = d[i + 1];
            if (0xC0..=0xCF).contains(&mk) && ![0xC4, 0xC8, 0xCC].contains(&mk) {
                let h = u32::from(u16::from_be_bytes([d[i + 5], d[i + 6]]));
                let w = u32::from(u16::from_be_bytes([d[i + 7], d[i + 8]]));
                return w.max(h);
            }
            i += 2 + usize::from(u16::from_be_bytes([d[i + 2], d[i + 3]]));
        }
    }
    0
}

fn re_link() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"(?i)<link\b[^>]*>"#).unwrap())
}
fn re_rel_icon() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"(?i)rel=["'][^"']*icon[^"']*["']"#).unwrap())
}
fn re_href() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"(?i)href=["']([^"']+)"#).unwrap())
}
fn re_sizes() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"(?i)sizes=["']?(\d+)"#).unwrap())
}

fn join(base: &str, href: &str) -> Option<String> {
    url::Url::parse(base).ok()?.join(href).ok().map(|u| u.to_string())
}

fn site_root(home: &str) -> Option<String> {
    let u = url::Url::parse(home).ok()?;
    let host = u.host_str()?;
    Some(match u.port() {
        Some(p) => format!("{}://{host}:{p}", u.scheme()),
        None => format!("{}://{host}", u.scheme()),
    })
}

/// Icon links of a page in the order they should be tried: apple-touch icons in document order, then the others by
/// their first `sizes` number, largest first (equal sizes keep document order).
pub fn rank_linked_icons(homepage: &str, html: &str) -> Vec<String> {
    let (mut touch, mut sized): (Vec<String>, Vec<(u32, String)>) = (Vec::new(), Vec::new());
    for m in re_link().find_iter(html) {
        let tag = m.as_str();
        if !re_rel_icon().is_match(tag) {
            continue;
        }
        let Some(href) = re_href().captures(tag).and_then(|c| c.get(1)).map(|m| m.as_str()) else { continue };
        let Some(u) = join(homepage, href) else { continue };
        if tag.as_bytes().windows(16).any(|w| w.eq_ignore_ascii_case(b"apple-touch-icon")) {
            touch.push(u);
        } else {
            let n = re_sizes().captures(tag).and_then(|c| c[1].parse().ok()).unwrap_or(0);
            sized.push((n, u));
        }
    }
    sized.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
    touch.into_iter().chain(sized.into_iter().map(|(_, u)| u)).collect()
}

fn usable_cached(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return false };
    if !meta.is_file() || path.extension().is_none_or(|e| e != "png") || meta.len() > MAX_ICON_BYTES {
        return false;
    }
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let mut head = [0u8; 24];
    use std::io::Read as _;
    if f.read_exact(&mut head).is_err() || &head[..8] != b"\x89PNG\r\n\x1a\n" {
        return false;
    }
    let (w, h) = (u64::from(u32::from_be_bytes([head[16], head[17], head[18], head[19]])), u64::from(u32::from_be_bytes([head[20], head[21], head[22], head[23]])));
    w * h > 0 && w * h <= MAX_PIXELS
}

fn recent_miss(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "miss") && std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|age| age < MISS_TTL)
}

fn valid_stem(stem: &str) -> bool {
    (1..=80).contains(&stem.len()) && stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// A name the budget may delete: `chan_<id>.png|.ico` or `st_<16 hex>.png|.miss`.
fn is_generated(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else { return false };
    if let Some(id) = stem.strip_prefix("chan_") {
        return (ext == "png" || ext == "ico") && valid_stem(id);
    }
    if let Some(h) = stem.strip_prefix("st_") {
        return (ext == "png" || ext == "miss") && h.len() == 16 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    }
    false
}

/// The icon directory and everything that reads or writes it.
#[derive(Clone)]
pub struct IconStore {
    dir: PathBuf,
    http: Arc<HttpService>,
    generation: Arc<AtomicU64>,
    lock: Arc<Mutex<(usize, u64)>>,
    budget_bytes: u64,
    budget_files: usize,
}

impl IconStore {
    pub fn new(root: &Path, http: Arc<HttpService>) -> IconStore {
        let dir = root.join("icons");
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(".nobackup"));
        IconStore { dir, http, generation: Arc::new(AtomicU64::new(0)), lock: Arc::new(Mutex::new((usize::MAX, 0))), budget_bytes: CACHE_BYTES, budget_files: CACHE_FILES }
    }

    pub fn with_budgets(mut self, bytes: u64, files: usize) -> IconStore {
        self.budget_bytes = bytes;
        self.budget_files = files;
        self
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Fence in-flight work (a fetch that finishes after this can never commit).
    pub fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    /// Options: Clear icon cache. Every regular file except `.nobackup` goes; returns how many.
    pub fn clear(&self) -> usize {
        let mut writes = self.lock.lock().unwrap();
        *writes = (0, 0);
        self.invalidate();
        let mut n = 0;
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.filter_map(Result::ok) {
                if e.file_type().is_ok_and(|t| t.is_file()) && e.file_name() != ".nobackup" && std::fs::remove_file(e.path()).is_ok() {
                    n += 1;
                }
            }
        }
        n
    }

    /// Delete the oldest-written generated files until both budgets hold; the file just written stays.
    pub fn trim(&self, protect: Option<&Path>) {
        let mut files: Vec<(PathBuf, u64, SystemTime)> = std::fs::read_dir(&self.dir)
            .map(|rd| {
                rd.filter_map(Result::ok)
                    .filter(|e| e.file_name().to_str().is_some_and(is_generated))
                    .filter_map(|e| {
                        let m = std::fs::symlink_metadata(e.path()).ok()?;
                        (m.is_file()).then(|| (e.path(), m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH)))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let (mut total, mut count) = (files.iter().map(|f| f.1).sum::<u64>(), files.len());
        if total <= self.budget_bytes && count <= self.budget_files {
            return;
        }
        files.sort_by_key(|f| f.2);
        for (p, size, _) in files {
            if total <= self.budget_bytes && count <= self.budget_files {
                break;
            }
            if Some(p.as_path()) == protect {
                continue;
            }
            if std::fs::remove_file(&p).is_ok() {
                total = total.saturating_sub(size);
                count -= 1;
            }
        }
    }

    // A sweep admits at most a small bounded burst of additional bytes and files. Tiny test budgets still sweep at once.
    fn account_write(&self, writes: &mut (usize, u64), path: &Path, bytes: usize) {
        writes.0 = writes.0.saturating_add(1);
        writes.1 = writes.1.saturating_add(bytes as u64);
        if writes.0 >= (self.budget_files / 32).clamp(1, 32)
            || writes.1 >= (self.budget_bytes / 32).clamp(1, 4 << 20)
        {
            self.trim(Some(path));
            *writes = (0, 0);
        }
    }

    /// Re-encode `data` and commit it as `<stem>.png` unless the cache was cleared meanwhile.
    pub fn store(&self, stem: &str, data: &[u8], small: bool, generation: u64) -> Option<PathBuf> {
        self.store_checked(stem, data, small, generation, None)
    }

    fn store_checked(&self, stem: &str, data: &[u8], small: bool, generation: u64, cancel: Option<&CancelToken>) -> Option<PathBuf> {
        if !valid_stem(stem) {
            return None;
        }
        let png = decode_icon(data, small)?;
        let path = self.dir.join(format!("{stem}.png"));
        let mut writes = self.lock.lock().unwrap();
        if generation != self.generation() || cancel.is_some_and(CancelToken::is_cancelled) {
            return None;
        }
        let tmp = self.dir.join(format!("icon-{}-{}", std::process::id(), hash16(&format!("{stem}{:?}", SystemTime::now()))));
        let ok = std::fs::write(&tmp, &png).and_then(|_| std::fs::rename(&tmp, &path)).is_ok();
        if !ok {
            let _ = std::fs::remove_file(&tmp);
            return None;
        }
        self.account_write(&mut writes, &path, png.len());
        Some(path)
    }

    fn write_miss(&self, stem: &str, generation: u64, cancel: Option<&CancelToken>) {
        let mut writes = self.lock.lock().unwrap();
        if generation != self.generation() || cancel.is_some_and(CancelToken::is_cancelled) {
            return;
        }
        let path = self.dir.join(format!("{stem}.miss"));
        if std::fs::write(&path, b"").is_ok() {
            self.account_write(&mut writes, &path, 0);
        }
    }

    /// The stored file for `stem`: a usable PNG, or `Err(true)` for a recent miss marker, `Err(false)` for nothing.
    fn cached(&self, stem: &str) -> Result<PathBuf, bool> {
        let png = self.dir.join(format!("{stem}.png"));
        if usable_cached(&png) {
            return Ok(png);
        }
        Err(recent_miss(&self.dir.join(format!("{stem}.miss"))))
    }

    // ------------------------------------------------------------ network

    fn opts(&self, cancel: Option<&CancelToken>) -> RequestOptions {
        RequestOptions { timeout: FETCH_TIMEOUT, max_bytes: MAX_ICON_BYTES, cancel: cancel.cloned(), ..RequestOptions::default() }
    }

    fn get_bytes(&self, url: &str, cancel: Option<&CancelToken>) -> Option<Vec<u8>> {
        if !valid_url(url, false, true, false) {
            return None;
        }
        self.http.get_bytes(url, &self.opts(cancel)).ok()
    }

    fn get_html(&self, url: &str, cancel: Option<&CancelToken>) -> Option<String> {
        if !valid_url(url, false, true, false) {
            return None;
        }
        let mut o = self.opts(cancel);
        o.max_bytes = 4 << 20;
        self.http.get_text(url, &o).ok()
    }

    /// The page's own icon: the first `<link rel="…icon…">`, else `/favicon.ico`.
    fn fetch_service_icon(&self, home: &str, cancel: Option<&CancelToken>) -> Option<Vec<u8>> {
        let mut o = self.opts(cancel);
        o.max_bytes = 4 << 20;
        let html = self.http.get_text(home, &o).unwrap_or_default();
        let href = re_link().find_iter(&html).filter(|m| re_rel_icon().is_match(m.as_str())).find_map(|m| re_href().captures(m.as_str()).map(|c| c[1].to_string())).and_then(|h| join(home, &h)).or_else(|| site_root(home).map(|r| format!("{r}/favicon.ico")))?;
        let data = self.get_bytes(&href, cancel)?;
        (data.len() > MIN_BODY).then_some(data)
    }

    /// The service's own icon, `chan_<id>.png` (the sidebar).
    pub fn service_icon(&self, cid: &str, homepage: &str, small: bool, cancel: Option<&CancelToken>) -> Option<PathBuf> {
        if homepage.is_empty() {
            return None;
        }
        let stamp = self.generation();
        let stem = format!("chan_{cid}");
        if let Ok(p) = self.cached(&stem) {
            return (stamp == self.generation()).then_some(p);
        }
        let data = self.fetch_service_icon(homepage, cancel)?;
        self.store_checked(&stem, &data, small, stamp, cancel)
    }

    /// Forget a service's cached icon (right-click → Refresh Icon).
    pub fn forget_service_icon(&self, cid: &str, cancel: &CancelToken) {
        let _g = self.lock.lock().unwrap();
        if cancel.is_cancelled() {
            return;
        }
        for ext in ["png", "ico"] {
            let _ = std::fs::remove_file(self.dir.join(format!("chan_{cid}.{ext}")));
        }
    }

    /// An icon from the directory row's `favicon` URL; never writes a miss marker.
    pub fn station_icon(&self, favicon: &str, small: bool, cancel: Option<&CancelToken>) -> Option<PathBuf> {
        if !valid_url(favicon, false, true, false) {
            return None;
        }
        let stamp = self.generation();
        let stem = format!("st_{}", hash16(favicon));
        match self.cached(&stem) {
            Ok(p) => return (stamp == self.generation()).then_some(p),
            Err(true) => return None,
            Err(false) => {}
        }
        let data = self.get_bytes(favicon, cancel)?;
        if data.len() <= MIN_BODY {
            return None;
        }
        self.store_checked(&stem, &data, small, stamp, cancel)
    }

    /// The `icy-url` header of a stream (or of the first stream inside a playlist).
    fn icy_homepage(&self, url: &str, cancel: Option<&CancelToken>) -> String {
        if url.is_empty() {
            return String::new();
        }
        let mut server = url.to_string();
        if url.contains(".pls") || url.contains(".m3u") || url.contains("tunein-station") {
            let Some(txt) = self.get_html(url, cancel) else { return String::new() };
            let first = Regex::new(r"File\d+=(\S+)").ok().and_then(|r| r.captures(&txt).map(|c| c[1].to_string())).or_else(|| Regex::new(r"https?://\S+").ok().and_then(|r| r.find(&txt).map(|m| m.as_str().to_string())));
            match first {
                Some(s) => server = s.trim().to_string(),
                None => return String::new(),
            }
        }
        let mut o = self.opts(cancel);
        // a stream request: the player agent, so a stream server's root address answers with its headers, not a web page
        o.headers.push(("User-Agent".into(), st_net::STREAM_UA.into()));
        o.headers.push(("Icy-MetaData".into(), "1".into()));
        o.header_only = true;
        let home = self.http.request(&server, &o).ok().and_then(|r| r.header("icy-url").map(str::to_string)).unwrap_or_default();
        if valid_url(&home, false, true, false) { home } else { String::new() }
    }

    fn derived_home(&self, row: &Row, cancel: Option<&CancelToken>) -> String {
        if row.homepage.is_empty() || row.homepage.contains("live365.com") {
            self.icy_homepage(&row.url, cancel)
        } else {
            row.homepage.clone()
        }
    }

    /// Candidate icon URLs of a homepage and, tried in order (at most four), the first image of 96 px or more wins,
    /// else the largest seen.
    fn best_icon_bytes(&self, home: &str, cancel: Option<&CancelToken>) -> Option<Vec<u8>> {
        let html = self.get_html(home, cancel).unwrap_or_default();
        let mut cands = rank_linked_icons(home, &html);
        if let Some(root) = site_root(home) {
            cands.extend([format!("{root}/apple-touch-icon.png"), format!("{root}/apple-touch-icon-precomposed.png"), format!("{root}/favicon.ico")]);
        }
        let (mut seen, mut tries, mut best, mut best_size) = (std::collections::HashSet::new(), 0, None, 0u32);
        for u in cands {
            if !seen.insert(u.clone()) {
                continue;
            }
            if tries >= 4 {
                break;
            }
            tries += 1;
            let Some(data) = self.get_bytes(&u, cancel) else { continue };
            if data.len() <= MIN_BODY || is_svg(&data) {
                continue;
            }
            let sz = img_size(&data);
            if sz >= 96 {
                return Some(data);
            }
            if sz > best_size {
                best_size = sz;
                best = Some(data);
            }
        }
        best
    }

    /// A broadcaster logo derived from the stream: its `icy-url` (or the row's homepage) and that site's icon.
    pub fn derived_station_icon(&self, row: &Row, small: bool, cancel: Option<&CancelToken>) -> Option<PathBuf> {
        if !valid_url(&row.url, false, true, false) {
            return None;
        }
        let stamp = self.generation();
        let stem = format!("st_{}", hash16(&format!("derived:{}", row.url)));
        match self.cached(&stem) {
            Ok(p) => return (stamp == self.generation()).then_some(p),
            Err(true) => return None,
            Err(false) => {}
        }
        let home = self.derived_home(row, cancel);
        let data = if home.is_empty() { None } else { self.best_icon_bytes(&home, cancel) };
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return None;
        }
        match data.and_then(|d| self.store_checked(&stem, &d, small, stamp, cancel)) {
            Some(p) => Some(p),
            None => {
                self.write_miss(&stem, stamp, cancel);
                None
            }
        }
    }

    /// The one entry point of the list and the art box: a cached derived icon, else the directory favicon, else derive.
    pub fn best_station_icon(&self, row: &Row, small: bool, refetch: bool, cancel: Option<&CancelToken>) -> Option<PathBuf> {
        let hd = if row.url.is_empty() { String::new() } else { hash16(&format!("derived:{}", row.url)) };
        if refetch {
            let _g = self.lock.lock().unwrap();
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return None;
            }
            for h in [hd.clone(), if row.favicon.is_empty() { String::new() } else { hash16(&row.favicon) }].iter().filter(|h| !h.is_empty()) {
                for ext in ["png", "miss"] {
                    let _ = std::fs::remove_file(self.dir.join(format!("st_{h}.{ext}")));
                }
            }
            drop(_g);
            return if hd.is_empty() { self.station_icon(&row.favicon, small, cancel) } else { self.derived_station_icon(row, small, cancel).or_else(|| self.station_icon(&row.favicon, small, cancel)) };
        }
        let mut derived_missed = false;
        if !hd.is_empty() {
            match self.cached(&format!("st_{hd}")) {
                Ok(p) => return Some(p),
                Err(missed) => derived_missed = missed,
            }
        }
        if !row.favicon.is_empty() {
            if let Some(p) = self.station_icon(&row.favicon, small, cancel) {
                return Some(p);
            }
        }
        if !hd.is_empty() && !derived_missed {
            return self.derived_station_icon(row, small, cancel);
        }
        None
    }

    /// A favourite without an icon gets the derived icon's URL stamped on it.
    pub fn derive_favicon_url(&self, row: &Row, cancel: Option<&CancelToken>) -> Option<String> {
        let home = self.derived_home(row, cancel);
        if home.is_empty() {
            return None;
        }
        let html = self.get_html(&home, cancel).unwrap_or_default();
        rank_linked_icons(&home, &html).into_iter().next().or_else(|| site_root(&home).map(|r| format!("{r}/favicon.ico")))
    }
}
