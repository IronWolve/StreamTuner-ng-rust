//! The six small icons of the tray menu (plan 4.17): drawn on a 16x16 logical-pixel space with a 1.5 pen (square caps,
//! bevel joins), antialiased by supersampling and made at the screen's pixel ratio, in the palette's inks.

use image::{Rgba, RgbaImage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuIcon {
    Note,
    Play,
    Stop,
    Favorite,
    Window,
    Quit,
    /// A speaker, for the tray's Mute row.
    Speaker,
    /// A speaker with a slash, for the tray's Unmute row.
    Muted,
    /// Three small stars, for the Favorites row of the tray card.
    Stars,
}

/// The tray's star, centred on `(cx, cy)` and scaled from the 16px star (`s` = 1).
fn star(cx: f32, cy: f32, s: f32) -> Vec<P> {
    const RAW: [P; 10] = [(8.0, 2.0), (10.0, 6.0), (14.0, 6.5), (11.0, 9.5), (12.0, 14.0), (8.0, 12.0), (4.0, 14.0), (5.0, 9.5), (2.0, 6.5), (6.0, 6.0)];
    RAW.into_iter().map(|(x, y)| ((x - 8.0) * s + cx, (y - 8.0) * s + cy)).collect()
}

type P = (f32, f32);

/// What a drawing step covers: a closed outline (filled or not), a rounded rectangle, an ellipse or an open line.
enum Shape {
    Poly(Vec<P>),
    RoundRect { x: f32, y: f32, w: f32, h: f32, r: f32 },
    Ellipse { x: f32, y: f32, w: f32, h: f32 },
    Line(P, P),
}

struct Step {
    shape: Shape,
    fill: bool,
}

const PEN: f32 = 1.5;

fn steps(icon: MenuIcon) -> Vec<Step> {
    let poly = |pts: &[P], fill| Step { shape: Shape::Poly(pts.to_vec()), fill };
    let line = |a: P, b: P| Step { shape: Shape::Line(a, b), fill: false };
    match icon {
        // Play, Stop, the star and the speaker are outlines: the tray card draws them that way.
        MenuIcon::Play => vec![poly(&[(5.0, 3.0), (13.0, 8.0), (5.0, 13.0)], false)],
        MenuIcon::Stop => vec![Step { shape: Shape::RoundRect { x: 4.0, y: 4.0, w: 8.0, h: 8.0, r: 1.5 }, fill: false }],
        MenuIcon::Favorite => vec![poly(&star(8.0, 8.0, 1.0), false)],
        MenuIcon::Stars => vec![poly(&star(8.0, 4.3, 0.40), true), poly(&star(4.7, 11.4, 0.40), true), poly(&star(11.3, 11.4, 0.40), true)],
        MenuIcon::Window => vec![Step { shape: Shape::RoundRect { x: 2.0, y: 3.0, w: 12.0, h: 10.0, r: 1.0 }, fill: false }, line((2.0, 6.0), (14.0, 6.0))],
        MenuIcon::Note => vec![line((10.0, 3.0), (10.0, 11.0)), line((10.0, 3.0), (14.0, 4.0)), Step { shape: Shape::Ellipse { x: 5.0, y: 9.0, w: 5.0, h: 4.0 }, fill: true }],
        MenuIcon::Quit => vec![line((4.0, 4.0), (12.0, 12.0)), line((12.0, 4.0), (4.0, 12.0))],
        MenuIcon::Speaker => vec![poly(&[(3.0, 6.0), (6.0, 6.0), (10.0, 3.0), (10.0, 13.0), (6.0, 10.0), (3.0, 10.0)], false), line((12.0, 6.0), (14.0, 5.0)), line((12.0, 8.0), (14.5, 8.0)), line((12.0, 10.0), (14.0, 11.0))],
        MenuIcon::Muted => vec![poly(&[(3.0, 6.0), (6.0, 6.0), (10.0, 3.0), (10.0, 13.0), (6.0, 10.0), (3.0, 10.0)], false), line((12.0, 5.0), (15.0, 11.0)), line((15.0, 5.0), (12.0, 11.0))],
    }
}

fn cross(a: P, b: P, p: P) -> f32 {
    (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0)
}

fn in_triangle(a: P, b: P, c: P, p: P) -> bool {
    let (d1, d2, d3) = (cross(a, b, p), cross(b, c, p), cross(c, a, p));
    !((d1 < 0.0 || d2 < 0.0 || d3 < 0.0) && (d1 > 0.0 || d2 > 0.0 || d3 > 0.0))
}

/// Inside a closed polygon (odd-even rule, as the original's polygon fill).
fn in_polygon(pts: &[P], p: P) -> bool {
    let mut inside = false;
    let mut j = pts.len() - 1;
    for i in 0..pts.len() {
        let (a, b) = (pts[i], pts[j]);
        if (a.1 > p.1) != (b.1 > p.1) && p.0 < (b.0 - a.0) * (p.1 - a.1) / (b.1 - a.1) + a.0 {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Precomputed segment geometry and AABB for fast subpixel hit-testing without per-subpixel `sqrt`/division.
struct CompiledSeg {
    a: P,
    ux: f32,
    uy: f32,
    len: f32,
    cap: f32,
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
}

impl CompiledSeg {
    fn new(a: P, b: P, hw: f32, caps: bool) -> CompiledSeg {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = (dx * dx + dy * dy).sqrt();
        let (ux, uy) = if len == 0.0 { (0.0, 0.0) } else { (dx / len, dy / len) };
        let cap = if caps { hw } else { 0.0 };
        let pad = hw + cap + 1e-4;
        CompiledSeg {
            a,
            ux,
            uy,
            len,
            cap,
            min_x: a.0.min(b.0) - pad,
            max_x: a.0.max(b.0) + pad,
            min_y: a.1.min(b.1) - pad,
            max_y: a.1.max(b.1) + pad,
        }
    }

    fn hit(&self, hw: f32, p: P) -> bool {
        if self.len == 0.0 || p.0 < self.min_x || p.0 > self.max_x || p.1 < self.min_y || p.1 > self.max_y {
            return false;
        }
        let (rx, ry) = (p.0 - self.a.0, p.1 - self.a.1);
        let along = rx * self.ux + ry * self.uy;
        let across = -rx * self.uy + ry * self.ux;
        along >= -self.cap && along <= self.len + self.cap && across.abs() <= hw
    }
}

/// Precomputed bevel triangle at a polygon corner with its AABB.
struct CompiledTri {
    a: P,
    b: P,
    c: P,
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
}

impl CompiledTri {
    fn new(a: P, b: P, c: P) -> CompiledTri {
        CompiledTri {
            a,
            b,
            c,
            min_x: a.0.min(b.0).min(c.0) - 1e-4,
            max_x: a.0.max(b.0).max(c.0) + 1e-4,
            min_y: a.1.min(b.1).min(c.1) - 1e-4,
            max_y: a.1.max(b.1).max(c.1) + 1e-4,
        }
    }

    fn hit(&self, p: P) -> bool {
        p.0 >= self.min_x && p.0 <= self.max_x && p.1 >= self.min_y && p.1 <= self.max_y && in_triangle(self.a, self.b, self.c, p)
    }
}

enum CompiledShape {
    Poly {
        pts: Vec<P>,
        edges: Vec<CompiledSeg>,
        corners: Vec<CompiledTri>,
        fill: bool,
    },
    RoundRect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        fill: bool,
    },
    Ellipse {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        fill: bool,
    },
    Line(CompiledSeg),
}

struct CompiledStep {
    shape: CompiledShape,
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
}

impl CompiledStep {
    fn compile(step: &Step, hw: f32) -> CompiledStep {
        match &step.shape {
            Shape::Poly(pts) => {
                let n = pts.len();
                let mut edges = Vec::with_capacity(n);
                let mut corners = Vec::with_capacity(n * 2);
                let normal = |from: P, to: P| {
                    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
                    let l = (dx * dx + dy * dy).sqrt().max(1e-6);
                    (-dy / l * hw, dx / l * hw)
                };
                for i in 0..n {
                    let (a, b, c) = (pts[i], pts[(i + 1) % n], pts[(i + 2) % n]);
                    edges.push(CompiledSeg::new(a, b, hw, false));
                    let (n1, n2) = (normal(a, b), normal(b, c));
                    for s in [1.0f32, -1.0] {
                        corners.push(CompiledTri::new(b, (b.0 + s * n1.0, b.1 + s * n1.1), (b.0 + s * n2.0, b.1 + s * n2.1)));
                    }
                }
                let pad = hw + 1e-4;
                let (min_x, max_x, min_y, max_y) = if pts.is_empty() {
                    (f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY)
                } else {
                    (
                        pts.iter().map(|p| p.0).fold(f32::INFINITY, f32::min) - pad,
                        pts.iter().map(|p| p.0).fold(f32::NEG_INFINITY, f32::max) + pad,
                        pts.iter().map(|p| p.1).fold(f32::INFINITY, f32::min) - pad,
                        pts.iter().map(|p| p.1).fold(f32::NEG_INFINITY, f32::max) + pad,
                    )
                };
                CompiledStep { shape: CompiledShape::Poly { pts: pts.clone(), edges, corners, fill: step.fill }, min_x, max_x, min_y, max_y }
            }
            Shape::RoundRect { x, y, w, h, r } => {
                let pad = hw + 1e-4;
                CompiledStep {
                    shape: CompiledShape::RoundRect { x: *x, y: *y, w: *w, h: *h, r: *r, fill: step.fill },
                    min_x: x - pad,
                    max_x: x + w + pad,
                    min_y: y - pad,
                    max_y: y + h + pad,
                }
            }
            Shape::Ellipse { x, y, w, h } => {
                let pad = hw * 1.5 + 1e-4;
                CompiledStep {
                    shape: CompiledShape::Ellipse { x: *x, y: *y, w: *w, h: *h, fill: step.fill },
                    min_x: x - pad,
                    max_x: x + w + pad,
                    min_y: y - pad,
                    max_y: y + h + pad,
                }
            }
            Shape::Line(a, b) => {
                let seg = CompiledSeg::new(*a, *b, hw, true);
                let (min_x, max_x, min_y, max_y) = (seg.min_x, seg.max_x, seg.min_y, seg.max_y);
                CompiledStep { shape: CompiledShape::Line(seg), min_x, max_x, min_y, max_y }
            }
        }
    }

    fn overlaps_box(&self, x0: f32, x1: f32, y0: f32, y1: f32) -> bool {
        x1 >= self.min_x && x0 <= self.max_x && y1 >= self.min_y && y0 <= self.max_y
    }

    fn covered(&self, hw: f32, p: P) -> bool {
        if p.0 < self.min_x || p.0 > self.max_x || p.1 < self.min_y || p.1 > self.max_y {
            return false;
        }
        match &self.shape {
            CompiledShape::Poly { pts, edges, corners, fill } => {
                (*fill && !pts.is_empty() && in_polygon(pts, p)) || edges.iter().any(|e| e.hit(hw, p)) || corners.iter().any(|t| t.hit(p))
            }
            CompiledShape::RoundRect { x, y, w, h, r, fill } => {
                let d = round_rect_distance(*x, *y, *w, *h, *r, p);
                (*fill && d <= 0.0) || d.abs() <= hw
            }
            CompiledShape::Ellipse { x, y, w, h, fill } => {
                let d = ellipse_distance(*x, *y, *w, *h, p);
                (*fill && d <= 0.0) || d.abs() <= hw
            }
            CompiledShape::Line(seg) => seg.hit(hw, p),
        }
    }
}

/// Signed distance to a rounded rectangle (negative inside).
fn round_rect_distance(x: f32, y: f32, w: f32, h: f32, r: f32, p: P) -> f32 {
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    let (qx, qy) = ((p.0 - cx).abs() - (w / 2.0 - r), (p.1 - cy).abs() - (h / 2.0 - r));
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - r
}

/// First-order distance to an ellipse outline (negative inside).
fn ellipse_distance(x: f32, y: f32, w: f32, h: f32, p: P) -> f32 {
    let (rx, ry) = (w / 2.0, h / 2.0);
    let (u, v) = ((p.0 - (x + rx)) / rx, (p.1 - (y + ry)) / ry);
    let len = (u * u + v * v).sqrt().max(1e-6);
    let grad = ((u / rx).powi(2) + (v / ry).powi(2)).sqrt() / len;
    (len - 1.0) / grad.max(1e-6)
}

/// One icon at `ratio` device pixels per logical pixel, in `ink` (straight alpha; edges antialiased 8x8).
pub fn menu_icon(icon: MenuIcon, ink: [u8; 3], ratio: f32) -> RgbaImage {
    paint(&steps(icon), ink, 255, ratio)
}

/// Gold for a lit favourite star: pale on a dark theme, deep on a light one.
pub fn favourite_gold(dark: bool) -> [u8; 3] {
    if dark { [0xed, 0xc0, 0x64] } else { [0xa0, 0x6c, 0x00] }
}

/// The Favorite button's star. An outline when the station is not a favourite, filled when it is.
/// `alpha` is 190 for the outline at rest and 80 when the button is disabled.
pub fn favourite_star(filled: bool, ink: [u8; 3], alpha: u8, ratio: f32) -> RgbaImage {
    paint(&[Step { shape: Shape::Poly(star(8.0, 8.0, 1.0)), fill: filled }], ink, alpha, ratio)
}

/// Draw `steps` into a 16px box. `alpha` scales the coverage, so a disabled star can be the same shape drawn faintly.
fn paint(steps: &[Step], ink: [u8; 3], alpha: u8, ratio: f32) -> RgbaImage {
    let size = ((16.0 * ratio).round() as u32).max(1);
    const SUB: u32 = 8;
    let hw = PEN / 2.0;
    let compiled: Vec<CompiledStep> = steps.iter().map(|s| CompiledStep::compile(s, hw)).collect();
    let scale = size as f32 / 16.0;
    let mut img = RgbaImage::new(size, size);
    for py in 0..size {
        let y0 = py as f32 / scale - 1e-4;
        let y1 = (py + 1) as f32 / scale + 1e-4;
        if !compiled.iter().any(|s| y1 >= s.min_y && y0 <= s.max_y) {
            continue;
        }
        for px in 0..size {
            let x0 = px as f32 / scale - 1e-4;
            let x1 = (px + 1) as f32 / scale + 1e-4;
            if !compiled.iter().any(|s| s.overlaps_box(x0, x1, y0, y1)) {
                continue;
            }
            let mut hit = 0u32;
            for sy in 0..SUB {
                let y = (py as f32 + (sy as f32 + 0.5) / SUB as f32) / scale;
                for sx in 0..SUB {
                    let p = ((px as f32 + (sx as f32 + 0.5) / SUB as f32) / scale, y);
                    if compiled.iter().any(|s| s.covered(hw, p)) {
                        hit += 1;
                    }
                }
            }
            if hit > 0 {
                img.put_pixel(px, py, Rgba([ink[0], ink[1], ink[2], (hit * alpha as u32 / (SUB * SUB)) as u8]));
            }
        }
    }
    img
}

/// The submenu arrow: a filled triangle in a 6x8 logical box, in `ink` (straight alpha, antialiased 8x8).
pub fn submenu_arrow(ink: [u8; 3], ratio: f32) -> RgbaImage {
    let (w, h) = (((6.0 * ratio).round() as u32).max(1), ((8.0 * ratio).round() as u32).max(1));
    let tri = [(0.5f32, 0.5f32), (5.5, 4.0), (0.5, 7.5)];
    const SUB: u32 = 8;
    let (sx, sy) = (w as f32 / 6.0, h as f32 / 8.0);
    let mut img = RgbaImage::new(w, h);
    for py in 0..h {
        for px in 0..w {
            let mut hit = 0u32;
            for j in 0..SUB {
                for i in 0..SUB {
                    let p = ((px as f32 + (i as f32 + 0.5) / SUB as f32) / sx, (py as f32 + (j as f32 + 0.5) / SUB as f32) / sy);
                    if in_polygon(&tri, p) {
                        hit += 1;
                    }
                }
            }
            if hit > 0 {
                img.put_pixel(px, py, Rgba([ink[0], ink[1], ink[2], (hit * 255 / (SUB * SUB)) as u8]));
            }
        }
    }
    img
}

/// The lightness of a colour on a 0-255 scale: the middle of the largest and smallest channel.
pub fn lightness(c: [u8; 3]) -> u8 {
    ((c.iter().copied().max().unwrap_or(0) as u16 + c.iter().copied().min().unwrap_or(0) as u16) / 2) as u8
}

/// The ink of each coloured icon for a palette: the pale set when the panel (the base colour) is dark, the deep set when
/// light. The quit cross takes the text colour.
pub fn ink(icon: MenuIcon, panel: [u8; 3], text: [u8; 3]) -> [u8; 3] {
    let dark = lightness(panel) < 128;
    let (green, red, gold, blue) = if dark { ([0x65, 0xdc, 0x9b], [0xef, 0x77, 0x71], [0xed, 0xc0, 0x64], [0x81, 0xba, 0xff]) } else { ([0x17, 0x74, 0x48], [0xb6, 0x31, 0x2c], [0x89, 0x60, 0x09], [0x21, 0x66, 0xa4]) };
    match icon {
        MenuIcon::Play => green,
        MenuIcon::Stop | MenuIcon::Muted => red,
        MenuIcon::Favorite | MenuIcon::Stars => gold,
        MenuIcon::Note | MenuIcon::Window => blue,
        // the mute speaker and the quit cross take the text colour; Unmute's speaker stays red
        MenuIcon::Speaker | MenuIcon::Quit => text,
    }
}

#[cfg(test)]
include!("menuicons.tests.rs");
