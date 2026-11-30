//! The two visualisers' arithmetic (plan 4.16): the VU meter's eased bars and falling peaks, and the level history's
//! scrolling heat map. No drawing here; the window paints what these hold.

use std::collections::VecDeque;

/// Tick length the constants below are written for.
pub const TICK_MS: f32 = 33.0;
pub const HISTORY_COLS: usize = 256;
pub const HISTORY_ROWS: usize = 40;

/// `clamp((db + 48) / 48, 0, 1)`; a missing or non-finite level counts as -100 dB.
pub fn norm(db: f32) -> f32 {
    let db = if db.is_finite() { db } else { -100.0 };
    ((db + 48.0) / 48.0).clamp(0.0, 1.0)
}

/// Round half to even, for pixel widths.
pub fn round_half_even(x: f32) -> i32 {
    let f = x.floor();
    let d = x - f;
    let r = if d > 0.5 || (d == 0.5 && (f as i32) % 2 != 0) { f + 1.0 } else { f };
    r as i32
}

/// A bar easing down towards silence is snapped to zero below this: under half a pixel on a meter up to 1,000 px wide
/// (it is 150), so the picture does not change, but the float no longer creeps for another 1,100 ticks (40 s) in which
/// the window would draw the same picture.
const BAR_REST: f32 = 0.0005;

/// Eased bars (left, right) and peaks, all 0..1.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct VuState {
    pub bar: [f32; 2],
    pub peak: [f32; 2],
}

impl VuState {
    /// One update from the four engine levels in dB. `scale` is the elapsed time in ticks (1.0 = 33 ms). True when a bar
    /// or a peak moved, which is when the meter needs drawing again: the steps of a fall are all true, the step that
    /// reaches rest is true too (it is the last picture), and a meter that stays where it is gives false.
    pub fn update(&mut self, rms_db: [f32; 2], peak_db: [f32; 2], scale: f32) -> bool {
        let before = *self;
        let scale = scale.clamp(0.1, 8.0);
        for c in 0..2 {
            let target = norm(rms_db[c]);
            let k = if target > self.bar[c] { 0.25 } else { 0.08 };
            let k_eff = 1.0 - (1.0 - k as f32).powf(scale);
            self.bar[c] += (target - self.bar[c]) * k_eff;
            if target == 0.0 && self.bar[c] < BAR_REST {
                self.bar[c] = 0.0;
            }
            self.peak[c] = norm(peak_db[c]).max(self.peak[c] - 0.015 * scale);
        }
        *self != before
    }

    /// Playing but no levels: settle to zero. True when a bar or a peak moved (as for `update`); false once at rest.
    pub fn idle(&mut self, scale: f32) -> bool {
        let scale = scale.clamp(0.1, 8.0);
        if self.bar.iter().chain(self.peak.iter()).all(|v| *v < 0.004) {
            let changed = self.bar != [0.0; 2] || self.peak != [0.0; 2];
            *self = VuState::default();
            return changed;
        }
        for c in 0..2 {
            self.bar[c] *= 0.75f32.powf(scale);
            self.peak[c] = (self.peak[c] - 0.03 * scale).max(0.0);
        }
        true
    }

    pub fn reset(&mut self) {
        *self = VuState::default();
    }

    /// Filled width in pixels of a bar of `width` px.
    pub fn bar_px(&self, ch: usize, width: f32) -> i32 {
        round_half_even(width * self.bar[ch])
    }

    /// Peak tick position, or `None` when the peak is not above 0.01.
    pub fn peak_px(&self, ch: usize, width: f32) -> Option<i32> {
        (self.peak[ch] > 0.01).then(|| round_half_even(width * self.peak[ch]).min(width as i32 - 2))
    }
}

/// The meter's colour at horizontal position `x` (0..1) of the full width: green, amber at 0.65, red from 0.88.
pub fn vu_colour(x: f32) -> [u8; 3] {
    const STOPS: [(f32, [f32; 3]); 3] = [(0.0, [80.0, 230.0, 150.0]), (0.65, [225.0, 205.0, 90.0]), (0.88, [230.0, 90.0, 60.0])];
    let x = x.clamp(0.0, 1.0);
    if x >= 0.88 {
        return [230, 90, 60];
    }
    let (a, b) = if x < 0.65 { (STOPS[0], STOPS[1]) } else { (STOPS[1], STOPS[2]) };
    let f = (x - a.0) / (b.0 - a.0);
    [0, 1, 2].map(|i| (a.1[i] + (b.1[i] - a.1[i]) * f).round() as u8)
}

/// The 256-entry heat-map colour table; channels truncate.
pub fn heat_table() -> [[u8; 3]; 256] {
    const STOPS: [(f32, [f32; 3]); 5] = [(0.0, [0.0, 0.0, 0.0]), (0.22, [24.0, 28.0, 120.0]), (0.5, [24.0, 160.0, 96.0]), (0.76, [232.0, 200.0, 48.0]), (1.0, [236.0, 60.0, 45.0])];
    let mut t = [[0u8; 3]; 256];
    for (i, px) in t.iter_mut().enumerate() {
        let x = i as f32 / 255.0;
        // a boundary index belongs to the lower segment
        let seg = STOPS.windows(2).position(|w| x <= w[1].0).unwrap_or(3);
        let (a, b) = (STOPS[seg], STOPS[seg + 1]);
        let f = (x - a.0) / (b.0 - a.0);
        *px = [0, 1, 2].map(|c| (a.1[c] + (b.1[c] - a.1[c]) * f) as u8);
    }
    t
}

/// Precomputed `(base_weight, crest_weight)` per vertical bin so `push_db` avoids 80 `powf` calls per column.
fn row_weights() -> &'static [(f32, f32); HISTORY_ROWS] {
    static WEIGHTS: std::sync::OnceLock<[(f32, f32); HISTORY_ROWS]> = std::sync::OnceLock::new();
    WEIGHTS.get_or_init(|| {
        std::array::from_fn(|i| {
            let f = i as f32 / (HISTORY_ROWS - 1) as f32;
            ((1.0 - f).powf(1.4), f.powf(0.8))
        })
    })
}

/// The scrolling heat map: one column per 33 ms, newest on the right.
pub struct LevelHistory {
    cols: VecDeque<[[u8; 3]; HISTORY_ROWS]>,
    table: [[u8; 3]; 256],
    t: u32,
    idle_cols: usize,
    /// Time passed that has not made a whole column yet, in ticks.
    due: f32,
}

impl Default for LevelHistory {
    fn default() -> Self {
        // an empty picture is already black: there is nothing to fade out
        LevelHistory { cols: VecDeque::new(), table: heat_table(), t: 0, idle_cols: HISTORY_COLS, due: 0.0 }
    }
}

impl LevelHistory {
    fn push_col(&mut self, col: [[u8; 3]; HISTORY_ROWS]) {
        self.cols.push_back(col);
        while self.cols.len() > HISTORY_COLS {
            self.cols.pop_front();
        }
    }

    /// One column from a mean RMS level and a crest (peak minus RMS) in dB.
    pub fn push_db(&mut self, rms_db: f32, crest_db: f32) -> f32 {
        let rms = norm(rms_db);
        if rms == 0.0 {
            self.idle();
            return 0.0;
        }
        self.t += 1;
        self.idle_cols = 0;
        let crest = (crest_db.max(0.0) / 24.0).clamp(0.0, 1.0);
        let mut col = [[0u8; 3]; HISTORY_ROWS];
        let mut first = 0.0;
        for (i, &(w_base, w_crest)) in row_weights().iter().enumerate() {
            let base = rms * w_base + crest * rms * w_crest;
            let shimmer = 0.12 * rms * (0.5 + 0.5 * (self.t as f32 * 0.3 + i as f32 * 0.7).sin());
            let v = (base + shimmer).clamp(0.0, 1.0);
            if i == 0 {
                first = v;
            }
            col[HISTORY_ROWS - 1 - i] = self.table[(v * 255.0) as usize];
        }
        self.push_col(col);
        first
    }

    /// From the four engine levels in dB.
    pub fn push_levels(&mut self, rms_db: [f32; 2], peak_db: [f32; 2]) {
        let rms = (rms_db[0] + rms_db[1]) / 2.0;
        let pk = (peak_db[0] + peak_db[1]) / 2.0;
        self.push_db(rms, pk - rms);
    }

    /// One window tick: the engine's levels as `(rms, peak)` in dB for the two channels, or none. True when the
    /// picture changed, which is when the window needs a new image; false once the fade to black is complete.
    pub fn step(&mut self, levels: Option<([f32; 2], [f32; 2])>) -> bool {
        match levels {
            Some((rms, peak)) => {
                let mean_rms = (rms[0] + rms[1]) / 2.0;
                if norm(mean_rms) == 0.0 {
                    return self.idle();
                }
                let mean_pk = (peak[0] + peak[1]) / 2.0;
                self.push_db(mean_rms, mean_pk - mean_rms);
                true
            }
            None => self.idle(),
        }
    }

    /// `ticks` of 33 ms have passed (the window may step at another rate): one column for each whole one, a few at
    /// most after a stall. True when the picture changed.
    pub fn advance(&mut self, ticks: f32, levels: Option<([f32; 2], [f32; 2])>) -> bool {
        self.due += ticks.clamp(0.0, 8.0);
        let mut changed = false;
        // the margin keeps a sum such as 0.9999999 from losing a column
        while self.due >= 0.999 {
            self.due -= 1.0;
            changed |= self.step(levels);
        }
        changed
    }

    /// Playing without levels: a black column per tick until 256 have passed; false once nothing changes any more.
    pub fn idle(&mut self) -> bool {
        self.t += 1;
        if self.idle_cols >= HISTORY_COLS {
            return false;
        }
        self.idle_cols += 1;
        self.push_col([[0; 3]; HISTORY_ROWS]);
        true
    }

    pub fn reset(&mut self) {
        self.cols.clear();
        self.idle_cols = HISTORY_COLS;
        self.due = 0.0;
    }

    /// BGRA pixels of the newest `cols` columns (missing older ones black), `cols` x 40, row-major from the top.
    pub fn bgra(&self, cols: usize) -> Vec<u8> {
        let cols = cols.clamp(1, HISTORY_COLS);
        let have = self.cols.len();
        let pad = cols.saturating_sub(have);
        let start = have.saturating_sub(cols);
        let mut out = vec![0u8; cols * HISTORY_ROWS * 4];
        for y in 0..HISTORY_ROWS {
            let row = &mut out[y * cols * 4..(y + 1) * cols * 4];
            for x in 0..pad {
                row[x * 4 + 3] = 255;
            }
            for x in pad..cols {
                let rgb = self.cols[start + (x - pad)][y];
                let o = x * 4;
                row[o] = rgb[2];
                row[o + 1] = rgb[1];
                row[o + 2] = rgb[0];
                row[o + 3] = 255;
            }
        }
        out
    }

    pub fn column_count(&self) -> usize {
        self.cols.len()
    }
}

#[cfg(test)]
include!("viz.tests.rs");
