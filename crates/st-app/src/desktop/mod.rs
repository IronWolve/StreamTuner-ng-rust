//! The desktop shell (feature `desktop`): the main window, its panes and the timers that drive the controller.
//! Sizes are the measured ones of plan 4.18, in logical pixels.

use gpui_kit::prelude::*;
use gpui_kit::*;
use st_core::Status;
use st_ui::color;

mod actions;
mod dialogs;
mod dialogwin;
mod fields;
mod files;
mod icons_ui;
mod integration;
mod keys;
mod menus;
mod options;
mod panes;
mod playerbar;
mod prefs;
mod root;
mod run;
mod search;
mod shell;
mod shutdown;
mod sidebar;
mod sidepanes;
mod smoke;
mod songs_select;
mod songs_ui;
mod station_menu;
mod stations;
mod tick;
mod toolbar;
mod traymenu;
mod viz_ui;
mod wallpaper;

#[cfg(not(windows))]
pub use integration::show_failed_start;
pub use root::RootView;
pub use run::{run, selftest, set_tray_menu_demo};
pub(crate) use search::MatchReport;

actions!(streamtuner, [OpenLocation, AddStation, Quit, ReloadCurrent, ReloadAll, OpenOptions, FocusSearch, SearchAllSources, ToggleFavorite, StopPlayback, TogglePlay, SpacePlay, ToggleMute, ClearSearch, VolumeUp, VolumeDown, NavBack, NavForward, MenuFile, MenuView, MenuServices, MenuPlayback, MenuTools, MenuHelp, NextPane, PrevPane]);

const MENU_H: f32 = 22.0;
const MARGIN: f32 = 6.0;
const HANDLE: f32 = 4.0;
const PANE_HEADER_H: f32 = 28.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    Loaded,
    ThisSource,
    AllSources,
}

pub(crate) fn dot(status: Option<Status>) -> Hsla {
    let c = status.map_or([120, 120, 120], |s| {
        let (r, g, b) = s.dot_color();
        [r, g, b]
    });
    color(c)
}
