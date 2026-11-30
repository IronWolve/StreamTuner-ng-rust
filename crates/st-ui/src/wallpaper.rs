//! Wallpaper images (plan 4.15): the generated Synthwave picture, decoding of bundled and custom images, and the
//! conversion to the renderer's pixel format.

use gpui_kit::*;
use image::{Frame, Rgba, RgbaImage};
use std::sync::Arc;

type Rgb = [u8; 3];

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Linear interpolation between gradient stops `(position, rgba)`.
fn gradient(stops: &[(f32, [f32; 4])], t: f32) -> [f32; 4] {
    let t = t.clamp(0.0, 1.0);
    for w in stops.windows(2) {
        let ((t0, c0), (t1, c1)) = (w[0], w[1]);
        if t <= t1 {
            let u = if t1 > t0 { (t - t0) / (t1 - t0) } else { 0.0 };
            return [lerp(c0[0], c1[0], u), lerp(c0[1], c1[1], u), lerp(c0[2], c1[2], u), lerp(c0[3], c1[3], u)];
        }
    }
    stops[stops.len() - 1].1
}

fn blend(px: &mut Rgba<u8>, c: [f32; 3], alpha: f32) {
    let a = alpha.clamp(0.0, 1.0);
    for i in 0..3 {
        px.0[i] = (px.0[i] as f32 * (1.0 - a) + c[i] * a).round().clamp(0.0, 255.0) as u8;
    }
}

/// An antialiased line: coverage falls off over one pixel at the edge of the stroke.
fn line(img: &mut RgbaImage, (x0, y0): (f32, f32), (x1, y1): (f32, f32), width: f32, color: Rgb, alpha: f32) {
    let (w, h) = (img.width() as f32, img.height() as f32);
    let pad = width + 1.0;
    let (min_x, max_x) = ((x0.min(x1) - pad).max(0.0), (x0.max(x1) + pad).min(w - 1.0));
    let (min_y, max_y) = ((y0.min(y1) - pad).max(0.0), (y0.max(y1) + pad).min(h - 1.0));
    let (dx, dy) = (x1 - x0, y1 - y0);
    let len2 = dx * dx + dy * dy;
    let c = [color[0] as f32, color[1] as f32, color[2] as f32];
    for y in min_y as u32..=max_y as u32 {
        for x in min_x as u32..=max_x as u32 {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let t = if len2 > 0.0 { (((px - x0) * dx + (py - y0) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
            let (cx, cy) = (x0 + dx * t, y0 + dy * t);
            let d = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
            let cover = (width * 0.5 + 0.5 - d).clamp(0.0, 1.0);
            if cover > 0.0 {
                blend(img.get_pixel_mut(x, y), c, alpha * cover);
            }
        }
    }
}

/// The Synthwave wallpaper: 1600 x 1000, sky gradient, sun, ground, perspective grid and a horizon glow line.
pub fn synthwave() -> RgbaImage {
    let (w, h) = (1600u32, 1000u32);
    let mut img = RgbaImage::from_pixel(w, h, Rgba([0, 0, 0, 255]));
    let horizon = (h as f32 * 0.62) as u32;
    let sky = [(0.0, [13.0, 11.0, 30.0, 255.0]), (0.55, [95.0, 10.0, 135.0, 255.0]), (1.0, [255.0, 42.0, 109.0, 255.0])];
    for y in 0..horizon {
        let c = gradient(&sky, y as f32 / horizon as f32);
        for x in 0..w {
            img.put_pixel(x, y, Rgba([c[0].round() as u8, c[1].round() as u8, c[2].round() as u8, 255]));
        }
    }
    // the sun: a radial gradient centred on the horizon
    let (cx, cy, r) = (w as f32 / 2.0, horizon as f32, h as f32 * 0.26);
    let sun = [(0.0, [255.0, 204.0, 102.0, 255.0]), (0.6, [255.0, 110.0, 199.0, 255.0]), (1.0, [255.0, 42.0, 109.0, 0.0])];
    for y in (cy - r).max(0.0) as u32..horizon {
        for x in (cx - r).max(0.0) as u32..((cx + r) as u32).min(w) {
            let d = (((x as f32 + 0.5) - cx).powi(2) + ((y as f32 + 0.5) - cy).powi(2)).sqrt() / r;
            if d <= 1.0 {
                let c = gradient(&sun, d);
                blend(img.get_pixel_mut(x, y), [c[0], c[1], c[2]], c[3] / 255.0);
            }
        }
    }
    for y in horizon..h {
        for x in 0..w {
            img.put_pixel(x, y, Rgba([5, 3, 10, 255]));
        }
    }
    let grid = [5, 217, 232];
    for i in -12i32..=12 {
        line(&mut img, (w as f32 / 2.0, horizon as f32), (w as f32 / 2.0 + i as f32 * (w as f32 / (12.0 * 1.1)), h as f32), 1.4, grid, 170.0 / 255.0);
    }
    for j in 1..=14 {
        let t = j as f32 / 14.0;
        let y = horizon as f32 + (h - horizon) as f32 * t * t;
        line(&mut img, (0.0, y), (w as f32, y), 1.4, grid, 170.0 / 255.0);
    }
    line(&mut img, (0.0, horizon as f32), (w as f32, horizon as f32), 2.5, [255, 42, 109], 200.0 / 255.0);
    img
}

const MAX_DECODE_SIDE: u32 = 16_384;
const MAX_DECODE_PIXELS: u64 = 64_000_000;
const MAX_DECODE_ALLOC: u64 = 128 << 20;

/// Decode PNG, JPEG, WebP, BMP, GIF or ICO bytes within safe dimension and allocation limits.
pub fn decode(bytes: &[u8]) -> Option<RgbaImage> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODE_SIDE);
    limits.max_image_height = Some(MAX_DECODE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);

    let mut probe = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let format = probe.format()?;
    probe.limits(limits.clone());
    let (w, h) = probe.into_dimensions().ok()?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_DECODE_PIXELS {
        return None;
    }
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    reader.limits(limits);
    reader.decode().ok().map(|i| i.to_rgba8())
}

/// The longest side a user's wallpaper is kept at. A larger picture is scaled down once, keeping its shape.
pub const MAX_SIDE: u32 = 2560;

/// Fit a custom picture inside `MAX_SIDE` on both sides. A picture that already fits is returned as it is.
pub fn cap_side(img: RgbaImage) -> RgbaImage {
    let (w, h) = img.dimensions();
    let big = w.max(h);
    if big <= MAX_SIDE || w == 0 || h == 0 {
        return img;
    }
    let scale = MAX_SIDE as f64 / big as f64;
    let nw = ((w as f64) * scale).round().max(1.0) as u32;
    let nh = ((h as f64) * scale).round().max(1.0) as u32;
    image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle)
}

/// The renderer wants BGRA.
pub fn to_render_image(mut img: RgbaImage) -> Arc<RenderImage> {
    for p in img.pixels_mut() {
        p.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![Frame::new(img)]))
}

/// A texture from BGRA bytes (`w` x `h`, row-major), for pictures drawn every frame.
pub fn bgra_image(w: u32, h: u32, bytes: Vec<u8>) -> Option<Arc<RenderImage>> {
    RgbaImage::from_raw(w, h, bytes).map(|i| Arc::new(RenderImage::new(vec![Frame::new(i)])))
}

pub fn render_image_from_bytes(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    decode(bytes).map(to_render_image)
}

#[cfg(test)]
include!("wallpaper.tests.rs");
