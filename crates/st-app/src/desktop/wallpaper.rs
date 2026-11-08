//! The wallpaper behind the central area (plan 4.15): which image is wanted, loading it off the UI thread, and the
//! two-entry cache for custom images.

use super::RootView;
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_ui::wallpaper::{render_image_from_bytes, synthwave, to_render_image};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

const VAPORWAVE_1: &[u8] = include_bytes!("../../../../assets/wallpapers/vaporwave-1.jpg");
const VAPORWAVE_2: &[u8] = include_bytes!("../../../../assets/wallpapers/vaporwave-2.jpg");

type Loaded = (String, Option<Arc<RenderImage>>);

pub(crate) struct WallpaperState {
    /// The key of the image that should be shown (None: no wallpaper).
    pub wanted: Option<String>,
    pub image: Option<Arc<RenderImage>>,
    /// Decoded images by key; custom ones are limited to two.
    cache: Vec<(String, Arc<RenderImage>)>,
    loading: Option<String>,
    tx: Sender<Loaded>,
    rx: Receiver<Loaded>,
    /// The explicit custom image that could not be found (reported once).
    missing_reported: Option<String>,
}

impl WallpaperState {
    pub fn new() -> WallpaperState {
        let (tx, rx) = channel();
        WallpaperState { wanted: None, image: None, cache: Vec::new(), loading: None, tx, rx, missing_reported: None }
    }
}

/// A bare file name inside `themes/wallpapers/` or `themes/`; never an absolute path or one with a directory part.
fn resolve_file(themes: &std::path::Path, name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." || std::path::Path::new(name).is_absolute() {
        return None;
    }
    [themes.join("wallpapers").join(name), themes.join(name)].into_iter().find(|p| p.is_file())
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
        let Some(key) = key else {
            self.wp.image = None;
            return;
        };
        if let Some((_, img)) = self.wp.cache.iter().find(|(k, _)| *k == key) {
            self.wp.image = Some(img.clone());
            return;
        }
        if self.wp.loading.as_deref() == Some(key.as_str()) {
            return;
        }
        self.wp.loading = Some(key.clone());
        let tx = self.wp.tx.clone();
        let spec2 = spec.clone();
        std::thread::spawn(move || {
            let img = match (file, spec2.as_str()) {
                (Some(p), _) => std::fs::read(&p).ok().and_then(|b| render_image_from_bytes(&b)),
                (None, "synthwave") => Some(to_render_image(synthwave())),
                (None, "vaporwave-1") => render_image_from_bytes(VAPORWAVE_1),
                (None, "vaporwave-2") => render_image_from_bytes(VAPORWAVE_2),
                _ => None,
            };
            let _ = tx.send((key, img));
        });
        cx.notify();
    }

    /// Pick up a finished decode; true when the picture changed.
    pub(crate) fn poll_wallpaper(&mut self) -> bool {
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
                        self.wp.cache.remove(customs[0]);
                    }
                }
                self.wp.cache.push((key.clone(), img.clone()));
                if self.wp.wanted.as_deref() == Some(key.as_str()) {
                    self.wp.image = Some(img);
                    changed = true;
                }
            }
        }
        changed
    }

    /// The picture and its dim overlay, drawn behind the central area. Dim alpha is `dim / 90 * 235`.
    pub(crate) fn wallpaper_layer(&self) -> Option<AnyElement> {
        let img = self.wp.image.clone()?;
        let dim = self.app.controller.deps().settings.get_int("wallpaper_dim", 35).clamp(0, 90) as f32;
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
