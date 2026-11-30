//! The wallpaper behind the central area (plan 4.15): which image is wanted, loading it off the UI thread, and the
//! two-entry cache for custom images.

use super::RootView;
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_ui::wallpaper::{cap_side, decode, render_image_from_bytes, synthwave, to_render_image};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

const VAPORWAVE_1: &[u8] = include_bytes!("../../../../assets/wallpapers/vaporwave-1.jpg");
const VAPORWAVE_2: &[u8] = include_bytes!("../../../../assets/wallpapers/vaporwave-2.jpg");

type LoadRequest = (String, String, Option<PathBuf>);
type Loaded = (String, Option<Arc<RenderImage>>);

pub(crate) struct WallpaperState {
    /// The key of the image that should be shown (None: no wallpaper).
    pub wanted: Option<String>,
    pub image: Option<Arc<RenderImage>>,
    /// Decoded images by key; custom ones are limited to two.
    cache: Vec<(String, Arc<RenderImage>)>,
    loading: Option<String>,
    pending: Option<LoadRequest>,
    release: Vec<Arc<RenderImage>>,
    tx: Sender<Loaded>,
    rx: Receiver<Loaded>,
    /// The explicit custom image that could not be found (reported once).
    missing_reported: Option<String>,
    /// A key that was asked for and did not decode. It is not asked again, and it is not shown.
    failed: Option<String>,
    /// The name shown when that key cannot be read, cut to 120 characters.
    label: String,
}

impl WallpaperState {
    pub fn new() -> WallpaperState {
        let (tx, rx) = channel();
        WallpaperState { wanted: None, image: None, cache: Vec::new(), loading: None, pending: None, release: Vec::new(), tx, rx, missing_reported: None, failed: None, label: String::new() }
    }

    fn start_pending(&mut self) {
        if self.loading.is_some() {
            return;
        }
        let Some((key, spec, file)) = self.pending.take() else { return };
        self.spawn_decode(key, move || match (file, spec.as_str()) {
            (Some(p), _) => read_custom(&p),
            (None, "synthwave") => Some(to_render_image(synthwave())),
            (None, "vaporwave-1") => render_image_from_bytes(VAPORWAVE_1),
            (None, "vaporwave-2") => render_image_from_bytes(VAPORWAVE_2),
            _ => None,
        });
    }

    fn spawn_decode(&mut self, key: String, decode_job: impl FnOnce() -> Option<Arc<RenderImage>> + Send + 'static) {
        self.loading = Some(key.clone());
        let tx = self.tx.clone();
        let job = std::thread::Builder::new().name("wallpaper".into()).spawn(move || {
            let img = std::panic::catch_unwind(std::panic::AssertUnwindSafe(decode_job)).ok().flatten();
            let _ = tx.send((key, img));
        });
        if job.is_err() {
            if let Some(key) = self.loading.clone() {
                let _ = self.tx.send((key, None));
            }
        }
    }

}

/// A bare file name inside `themes/wallpapers/` or `themes/`; never an absolute path, drive-relative path, or one with
/// a directory part, and never a link (a link dropped into the folder could lead anywhere).
fn resolve_file(themes: &std::path::Path, name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." || name.as_bytes().get(1) == Some(&b':') || std::path::Path::new(name).is_absolute() {
        return None;
    }
    [themes.join("wallpapers").join(name), themes.join(name)].into_iter().find(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file()))
}

/// The largest image the picker accepts: the decoder holds the whole file in memory.
pub(crate) const MAX_WALLPAPER_BYTES: u64 = 32 << 20;

fn read_custom(path: &std::path::Path) -> Option<Arc<RenderImage>> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(MAX_WALLPAPER_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_WALLPAPER_BYTES {
        return None;
    }
    decode(&bytes).map(|image| to_render_image(cap_side(image)))
}

/// `photo.png` -> `photo-2.png`: the number goes before the extension.
fn numbered_name(name: &str, n: u32) -> String {
    let p = std::path::Path::new(name);
    match (p.file_stem().and_then(|s| s.to_str()), p.extension().and_then(|e| e.to_str())) {
        (Some(stem), Some(ext)) => format!("{stem}-{n}.{ext}"),
        _ => format!("{name}-{n}"),
    }
}

/// Do both paths lead to the same file (an alias, a link or a hard link counts)?
fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    if let (Ok(x), Ok(y)) = (a.canonicalize(), b.canonicalize()) {
        if x == y {
            return true;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(x), Ok(y)) = (std::fs::metadata(a), std::fs::metadata(b)) {
            return x.dev() == y.dev() && x.ino() == y.ino();
        }
    }
    false
}

/// Read until `buf` is full or the file ends; how many bytes arrived.
fn fill(f: &mut impl std::io::Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// Do two files hold the same bytes?
fn same_bytes(a: &std::path::Path, b: &std::path::Path) -> bool {
    let (Ok(mut fa), Ok(mut fb)) = (std::fs::File::open(a), std::fs::File::open(b)) else { return false };
    let (mut ba, mut bb) = (vec![0u8; 64 << 10], vec![0u8; 64 << 10]);
    loop {
        let (Ok(na), Ok(nb)) = (fill(&mut fa, &mut ba), fill(&mut fb, &mut bb)) else { return false };
        if na != nb || ba[..na] != bb[..nb] {
            return false;
        }
        if na == 0 {
            return true;
        }
    }
}

/// Bring a chosen image into the wallpapers folder `dir` and return the bare name to store. The chosen file is never
/// written to: an image that is already there (the same file, or the same bytes under its name or a numbered one) is
/// simply selected; anything else is copied to a new temporary file inside `dir` and moved to the first free name
/// (`a.png`, `a-2.png`, ...) only once the copy is complete, so an earlier import is never overwritten. Links in the
/// folder are never reused or replaced. A file over `MAX_WALLPAPER_BYTES` is refused.
pub(crate) fn import_wallpaper(src: &std::path::Path, dir: &std::path::Path) -> Result<String, String> {
    use std::io::{Read, Write};
    let name = src.file_name().and_then(|n| n.to_str()).ok_or("That file has no usable name")?.to_string();
    let meta = std::fs::metadata(src).map_err(|e| format!("Could not read the image: {e}"))?;
    if !meta.is_file() {
        return Err("That is not an image file".to_string());
    }
    if meta.len() > MAX_WALLPAPER_BYTES {
        return Err(format!("That image is {:.1} MB, which is too large; the largest wallpaper is {} MB", meta.len() as f64 / 1_048_576.0, MAX_WALLPAPER_BYTES >> 20));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Could not create the wallpapers folder: {e}"))?;
    let mut free = None;
    for n in 1..=999u32 {
        let cand = if n == 1 { name.clone() } else { numbered_name(&name, n) };
        let path = dir.join(&cand);
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                free = Some(cand);
                break;
            }
            Err(e) => return Err(format!("Could not check the wallpapers folder: {e}")),
            Ok(m) if m.file_type().is_symlink() => {}
            Ok(m) => {
                if same_file(src, &path) || (m.is_file() && m.len() == meta.len() && same_bytes(src, &path)) {
                    return Ok(cand);
                }
            }
        }
    }
    let final_name = free.ok_or("The wallpapers folder already holds too many images with that name")?;
    let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let tmp = dir.join(format!(".import-{}-{ns}.tmp", std::process::id()));
    let copied = (|| -> std::io::Result<()> {
        let mut input = std::fs::File::open(src)?.take(MAX_WALLPAPER_BYTES + 1);
        let mut out = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        let n = std::io::copy(&mut input, &mut out)?;
        if n > MAX_WALLPAPER_BYTES {
            return Err(std::io::Error::other("the image grew while it was being copied"));
        }
        out.flush()?;
        out.sync_all()
    })();
    let published = copied.and_then(|()| {
        // the name was free a moment ago; a rename would silently replace a file that appeared since
        if std::fs::symlink_metadata(dir.join(&final_name)).is_ok() {
            return Err(std::io::Error::other("a file with that name appeared; try again"));
        }
        std::fs::rename(&tmp, dir.join(&final_name))
    });
    match published {
        Ok(()) => Ok(final_name),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(format!("Could not copy the image: {e}"))
        }
    }
}

fn file_key(path: &std::path::Path) -> String {
    let (mtime, size) = std::fs::metadata(path).map(|m| (m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos()), m.len())).unwrap_or((0, 0));
    format!("file:{}|{mtime}|{size}", path.display())
}

impl RootView {
    /// Decide which wallpaper is wanted from the settings and the theme, and start loading it when it is not cached.
    pub(crate) fn sync_wallpaper(&mut self, cx: &mut Context<Self>) {
        let theme = st_theme::find(&self.themes, &self.theme_id);
        let explicit = self.wallpaper_image();
        let mut spec = if self.wallpaper_enabled() { if explicit.is_empty() { theme.wallpaper.clone().unwrap_or_default() } else { explicit.clone() } } else { String::new() };
        let mut file: Option<PathBuf> = None;
        if !spec.is_empty() && spec != "synthwave" && spec != "vaporwave-1" && spec != "vaporwave-2" {
            match resolve_file(&self.app.themes_dir, &spec) {
                Some(p) => file = Some(p),
                None => {
                    // an explicit custom image that is gone: report once and fall back to the theme's own
                    if !explicit.is_empty() && self.wp.missing_reported.as_deref() != Some(explicit.as_str()) {
                        self.wp.missing_reported = Some(explicit.clone());
                        self.app.controller.set_status("Wallpaper image is missing; using the theme default", false, None);
                    }
                    spec = theme.wallpaper.clone().filter(|w| w != &explicit).unwrap_or_default();
                    if !spec.is_empty() && spec != "synthwave" && spec != "vaporwave-1" && spec != "vaporwave-2" {
                        file = resolve_file(&self.app.themes_dir, &spec);
                        if file.is_none() {
                            spec.clear();
                        }
                    }
                }
            }
        }
        let key = if spec.is_empty() {
            None
        } else if let Some(p) = &file {
            Some(file_key(p))
        } else {
            Some(format!("builtin:{spec}"))
        };
        self.wp.wanted = key.clone();
        self.wp.pending = None;
        let Some(key) = key else {
            self.wp.image = None;
            return;
        };
        if let Some((_, img)) = self.wp.cache.iter().find(|(k, _)| *k == key) {
            self.wp.image = Some(img.clone());
            return;
        }
        if self.wp.failed.as_deref() == Some(key.as_str()) {
            self.wp.image = None;
            return;
        }
        if self.wp.loading.as_deref() == Some(key.as_str()) {
            return;
        }
        self.wp.label = spec.chars().take(120).collect();
        self.wp.pending = Some((key, spec, file));
        self.wp.start_pending();
        cx.notify();
    }

    /// Pick up a finished decode; true when the picture changed.
    pub(crate) fn poll_wallpaper(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let mut changed = false;
        while let Ok((key, img)) = self.wp.rx.try_recv() {
            if self.wp.loading.as_deref() == Some(key.as_str()) {
                self.wp.loading = None;
            }
            if let Some(img) = img {
                // custom images keep two entries, the generated and bundled ones stay
                if key.starts_with("file:") {
                    let customs: Vec<usize> = self.wp.cache.iter().enumerate().filter(|(_, (k, _))| k.starts_with("file:")).map(|(i, _)| i).collect();
                    if customs.len() >= 2 {
                        self.wp.release.push(self.wp.cache.remove(customs[0]).1);
                    }
                }
                if let Some(index) = self.wp.cache.iter().position(|(saved, _)| *saved == key) {
                    self.wp.release.push(self.wp.cache.remove(index).1);
                }
                self.wp.cache.push((key.clone(), img.clone()));
                if self.wp.wanted.as_deref() == Some(key.as_str()) {
                    self.wp.image = Some(img);
                    changed = true;
                }
            } else if self.wp.wanted.as_deref() == Some(key.as_str()) {
                // the file is there but does not decode: say so, drop the old picture, and do not ask again
                self.wp.failed = Some(key);
                self.wp.image = None;
                let label = if self.wp.label.is_empty() { "image".to_string() } else { self.wp.label.clone() };
                self.app.controller.set_status(&format!("Wallpaper image not found or unreadable: {label}"), false, Some(8));
                changed = true;
            }
        }
        self.wp.start_pending();
        self.wp.release.retain(|img| {
            if self.wp.image.as_ref().is_some_and(|visible| Arc::ptr_eq(img, visible)) {
                return true;
            }
            cx.drop_image(img.clone(), Some(window));
            false
        });
        changed
    }

    /// The picture and its dim overlay, drawn behind the central area. Dim alpha is `dim / 90 * 235`.
    pub(crate) fn wallpaper_layer(&self) -> Option<AnyElement> {
        let img = self.wp.image.clone()?;
        let dim = self.wallpaper_dim.clamp(0, 90) as f32;
        let alpha = ((dim / 90.0 * 235.0) as u32) as f32 / 255.0;
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .overflow_hidden()
                .child(gpui_kit::img(ImageSource::Render(img)).size_full().object_fit(ObjectFit::Cover))
                .child(div().absolute().top_0().left_0().size_full().bg(hsla(0.0, 0.0, 0.0, alpha)))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
include!("wallpaper.tests.rs");
