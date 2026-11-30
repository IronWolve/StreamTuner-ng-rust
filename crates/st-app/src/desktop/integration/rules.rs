//! The decisions of the desktop integration that need no desktop to be made, so that they can be checked anywhere:
//! which tray clicks count, how a hidden window is shown again, what fits into a pop-up and what the tooltip says.
// each rule has its users on one platform only
#![allow(dead_code)]

use super::clip60;
use st_core::identity::APP_NAME;
use std::time::{Duration, Instant};

/// A double-click reports its button release twice. A second toggle within the double-click time of the last one that
/// counted is dropped, so one double-click shows or hides the window once.
#[derive(Debug, Default)]
pub(crate) struct ClickGate {
    last: Option<Instant>,
}

impl ClickGate {
    pub fn allow(&mut self, now: Instant, interval: Duration) -> bool {
        if self.last.is_some_and(|last| now.saturating_duration_since(last) < interval) {
            return false;
        }
        self.last = Some(now);
        true
    }
}

/// How the window is shown or hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShowStep {
    Hide,
    /// Out of the minimised state, back to what it was (maximised stays maximised).
    Restore,
    /// Shown as it is: restoring a maximised window that was only hidden would shrink it.
    Show,
}

pub(crate) fn show_step(visible: bool, minimised: bool) -> ShowStep {
    match (visible, minimised) {
        (false, _) => ShowStep::Hide,
        (true, true) => ShowStep::Restore,
        (true, false) => ShowStep::Show,
    }
}

/// Where a pop-up of the tray platform comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PopUpFrom {
    TrayIcon,
    /// The system's notification service.
    System,
}

/// The tray icon when there is one on screen, so the pop-up carries the program's own name; otherwise the system's
/// service, since switching the icon off must not switch the pop-ups off.
pub(crate) fn pop_up_from(icon_made: bool, icon_shown: bool) -> PopUpFrom {
    if icon_made && icon_shown { PopUpFrom::TrayIcon } else { PopUpFrom::System }
}

/// Text for a fixed field of `N` UTF-16 units: ended by a zero, cut with an ellipsis, never through a pair of units.
pub(crate) fn wide_field<const N: usize>(text: &str) -> [u16; N] {
    let mut field = [0u16; N];
    let room = N - 1;
    let mut units: Vec<u16> = text.replace('\0', "").encode_utf16().collect();
    if units.len() > room {
        units.truncate(room - 1);
        if units.last().is_some_and(|u| (0xd800..0xdc00).contains(u)) {
            units.pop();
        }
        units.push(0x2026);
    }
    field[..units.len()].copy_from_slice(&units);
    field
}

/// The title and the text of a pop-up. The system drops a pop-up without a text, so a missing one is a space.
pub(crate) fn pop_up_fields(title: &str, body: &str) -> ([u16; 64], [u16; 256]) {
    (wide_field(title), wide_field(if body.trim().is_empty() { " " } else { body }))
}

/// A pop-up's text where the desktop reads markup in it: station text must stay text.
pub(crate) fn markup_safe(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The tray tooltip: the application's name, then the announced track while one is known, then the mute mark.
pub(crate) fn tooltip(track: &str, muted: bool) -> String {
    let track = track.trim();
    let mut tip = APP_NAME.to_string();
    if !track.is_empty() {
        tip.push_str(" \u{2014} ");
        tip.push_str(&clip60(track));
    }
    if muted {
        tip.push_str(" (muted)");
    }
    tip
}

/// A volume handed in by a media controller (0.0 to 1.0) as the app's percent; out of range is clamped, no number is
/// ignored.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn volume_percent(level: f64) -> Option<u8> {
    (!level.is_nan()).then(|| (level.clamp(0.0, 1.0) * 100.0).round() as u8)
}

#[cfg(test)]
include!("rules.tests.rs");
