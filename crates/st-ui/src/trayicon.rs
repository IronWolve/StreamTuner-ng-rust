//! The six tray pictures (plan 4.17): simple glyphs drawn here, so there is no dependence on an emoji font. Each is a
//! dark disc with a light glyph, readable at tray size.

use image::imageops::{resize, FilterType};
use image::{Rgba, RgbaImage};

/// The stored keys and their menu labels, in the Options order (`antenna` is shown as Broadcast).
pub const CHOICES: [(&str, &str); 6] = [("note", "Music note"), ("notes", "Music notes"), ("speaker", "Speaker"), ("radio", "Radio"), ("headphones", "Headphones"), ("antenna", "Broadcast")];

struct Canvas {
    img: RgbaImage,
    ink: Rgba<u8>,
}

impl Canvas {
    fn put(&mut self, x: i32, y: i32) {
        if x >= 0 && y >= 0 && (x as u32) < self.img.width() && (y as u32) < self.img.height() {
            self.img.put_pixel(x as u32, y as u32, self.ink);
        }
    }
    fn disc(&mut self, cx: f32, cy: f32, r: f32) {
        for y in (cy - r).floor() as i32..=(cy + r).ceil() as i32 {
            for x in (cx - r).floor() as i32..=(cx + r).ceil() as i32 {
                if (x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2) <= r * r {
                    self.put(x, y);
                }
            }
        }
    }
    fn ellipse(&mut self, cx: f32, cy: f32, rx: f32, ry: f32, tilt: f32) {
        let (s, c) = tilt.sin_cos();
        for y in (cy - rx - ry) as i32..=(cy + rx + ry) as i32 {
            for x in (cx - rx - ry) as i32..=(cx + rx + ry) as i32 {
                let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
                let (u, v) = (dx * c + dy * s, -dx * s + dy * c);
                if (u / rx).powi(2) + (v / ry).powi(2) <= 1.0 {
                    self.put(x, y);
                }
            }
        }
    }
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        for yy in y.floor() as i32..(y + h).ceil() as i32 {
            for xx in x.floor() as i32..(x + w).ceil() as i32 {
                self.put(xx, yy);
            }
        }
    }
    /// Filled trapezoid between vertical edges at `x0` (`y0a..y0b`) and `x1` (`y1a..y1b`).
    fn trapezoid(&mut self, x0: f32, y0a: f32, y0b: f32, x1: f32, y1a: f32, y1b: f32) {
        let span = x1 - x0;
        if span <= 0.0 {
            return;
        }
        for xx in x0.floor() as i32..x1.ceil() as i32 {
            let t = ((xx as f32 + 0.5 - x0) / span).clamp(0.0, 1.0);
            let ya = y0a + (y1a - y0a) * t;
            let yb = y0b + (y1b - y0b) * t;
            for yy in ya.floor() as i32..yb.ceil() as i32 {
                self.put(xx, yy);
            }
        }
    }
    fn seg(&mut self, (x0, y0): (f32, f32), (x1, y1): (f32, f32), w: f32) {
        let steps = ((x1 - x0).abs().max((y1 - y0).abs()) * 2.0).ceil().max(1.0) as i32;
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            self.disc(x0 + (x1 - x0) * t, y0 + (y1 - y0) * t, w / 2.0);
        }
    }
    /// An arc of a circle from angle `a0` to `a1` (radians, 0 = right, counter-clockwise on screen y-down).
    fn arc(&mut self, cx: f32, cy: f32, r: f32, a0: f32, a1: f32, w: f32) {
        let steps = ((a1 - a0).abs() * r * 2.0).ceil().max(2.0) as i32;
        for i in 0..=steps {
            let a = a0 + (a1 - a0) * i as f32 / steps as f32;
            self.disc(cx + r * a.cos(), cy - r * a.sin(), w / 2.0);
        }
    }
}

/// A `size` x `size` RGBA picture for `key` (an unknown key draws the music note).
pub fn glyph(key: &str, size: u32) -> RgbaImage {
    glyph_muted(key, size, false)
}

/// Render the 256x256 master canvas once so callers needing multiple sizes can scale it without re-rasterising.
fn render_master(key: &str, muted: bool) -> RgbaImage {
    const S: u32 = 256; // drawn large, then reduced for smooth edges
    let k = S as f32 / 64.0;
    let mut bg = Canvas { img: RgbaImage::new(S, S), ink: Rgba([28, 31, 36, 255]) };
    bg.disc(32.0 * k, 32.0 * k, 31.0 * k);
    let mut c = Canvas { img: bg.img, ink: Rgba([80, 230, 150, 255]) };
    let p = |x: f32, y: f32| (x * k, y * k);
    match key {
        "notes" => {
            c.ellipse(22.0 * k, 44.0 * k, 6.5 * k, 5.0 * k, 0.45);
            c.ellipse(42.0 * k, 40.0 * k, 6.5 * k, 5.0 * k, 0.45);
            c.seg(p(27.5, 42.0), p(27.5, 16.0), 3.0 * k);
            c.seg(p(47.5, 38.0), p(47.5, 12.0), 3.0 * k);
            c.seg(p(27.5, 16.0), p(47.5, 12.0), 5.0 * k);
        }
        "speaker" => {
            c.rect(14.0 * k, 25.0 * k, 9.0 * k, 14.0 * k);
            c.trapezoid(23.0 * k, 25.0 * k, 39.0 * k, 35.0 * k, 14.0 * k, 50.0 * k);
            c.arc(37.0 * k, 32.0 * k, 9.0 * k, -0.9, 0.9, 3.0 * k);
            c.arc(37.0 * k, 32.0 * k, 15.0 * k, -0.9, 0.9, 3.0 * k);
        }
        "radio" => {
            c.seg(p(22.0, 22.0), p(42.0, 10.0), 2.5 * k);
            c.rect(12.0 * k, 22.0 * k, 40.0 * k, 28.0 * k);
            c.ink = Rgba([28, 31, 36, 255]);
            c.disc(24.0 * k, 36.0 * k, 7.0 * k);
            c.rect(36.0 * k, 28.0 * k, 11.0 * k, 3.0 * k);
            c.rect(36.0 * k, 34.0 * k, 11.0 * k, 3.0 * k);
            c.rect(36.0 * k, 40.0 * k, 11.0 * k, 3.0 * k);
        }
        "headphones" => {
            c.arc(32.0 * k, 36.0 * k, 17.0 * k, 0.0, std::f32::consts::PI, 4.0 * k);
            c.rect(11.0 * k, 34.0 * k, 9.0 * k, 17.0 * k);
            c.rect(44.0 * k, 34.0 * k, 9.0 * k, 17.0 * k);
        }
        "antenna" => {
            c.seg(p(32.0, 24.0), p(32.0, 52.0), 3.0 * k);
            c.seg(p(32.0, 36.0), p(22.0, 52.0), 3.0 * k);
            c.seg(p(32.0, 36.0), p(42.0, 52.0), 3.0 * k);
            c.disc(32.0 * k, 22.0 * k, 4.0 * k);
            for r in [10.0, 17.0] {
                c.arc(32.0 * k, 22.0 * k, r * k, 0.6, 2.54, 2.5 * k);
            }
        }
        _ => {
            c.ellipse(24.0 * k, 46.0 * k, 8.0 * k, 6.0 * k, 0.45);
            c.seg(p(31.0, 44.0), p(31.0, 14.0), 3.5 * k);
            c.seg(p(31.0, 14.0), p(46.0, 22.0), 4.0 * k);
            c.seg(p(46.0, 22.0), p(40.0, 30.0), 3.0 * k);
        }
    }
    if muted {
        c.ink = Rgba([239, 119, 113, 255]);
        c.seg(p(14.0, 14.0), p(50.0, 50.0), 4.0 * k);
    }
    c.img
}

/// The same picture with a slash across it while the sound is muted.
pub fn glyph_muted(key: &str, size: u32, muted: bool) -> RgbaImage {
    let master = render_master(key, muted);
    resize(&master, size, size, FilterType::Triangle)
}

/// Render the master once and scale it to every requested size in order.
pub fn glyph_muted_sizes(key: &str, sizes: &[u32], muted: bool) -> Vec<RgbaImage> {
    let master = render_master(key, muted);
    sizes.iter().map(|&size| resize(&master, size, size, FilterType::Triangle)).collect()
}

#[cfg(test)]
include!("trayicon.tests.rs");
