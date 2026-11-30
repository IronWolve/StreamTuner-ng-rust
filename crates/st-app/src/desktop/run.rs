//! Starting the program: the window, `--selftest` and the window check.

use super::{keys, shutdown, traymenu, RootView};
use crate::bootstrap::{self, App};
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_store::paths::DataDir;
use st_theme::Theme;
use st_ui::apply_theme;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

/// What a bad theme file, and a saved theme that is no longer there, should tell the user at start.
/// At most three file errors, then a missing saved theme. One line, cut at 600 characters.
pub(crate) fn theme_startup_notes(errs: &[(String, String)], themes: &[Theme], saved: &str) -> Vec<String> {
    let mut parts: Vec<String> = errs.iter().take(3).map(|(name, reason)| format!("Theme file {name} was not loaded: {reason}")).collect();
    if !themes.iter().any(|t| t.id == saved) {
        parts.push(format!("The saved theme \"{saved}\" was not found, so Dark is used"));
    }
    if parts.is_empty() {
        return Vec::new();
    }
    let mut text = parts.join("  \u{b7}  ");
    if text.chars().count() > 600 {
        text = text.chars().take(600).collect();
    }
    vec![text]
}

/// Start the window and run until it closes.
pub fn run(data: DataDir) -> ExitCode {
    let root = data.root.clone();
    let mut app = bootstrap::open(&root, Some(data), None);
    let mut themes = st_theme::builtin_themes();
    let (user, errs) = st_theme::load_user_themes(&root.join("themes"));
    themes.extend(user);
    let theme_id = app.controller.deps().settings.get_str("theme", "dark");
    app.load_errors.extend(theme_startup_notes(&errs, &themes, &theme_id));
    let holder: Arc<Mutex<Option<(App, Vec<Theme>, String)>>> = Arc::new(Mutex::new(Some((app, themes, theme_id))));
    // the kit's bundled icons (check marks, arrows) are served from the embedded asset source
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        keys::bind(cx);
        let Some((app, themes, theme_id)) = holder.lock().unwrap().take() else { return };
        let t = st_theme::find(&themes, &theme_id);
        apply_theme(&t, false, None, 14.0, cx);
        let bounds = shutdown::saved_bounds(&app.controller.deps().settings, cx).unwrap_or_else(|| WindowBounds::Windowed(Bounds::centered(None, size(px(1060.0), px(660.0)), cx)));
        // the application id is what a Linux desktop matches to the program's menu entry and icon
        let opts = WindowOptions { window_bounds: Some(bounds), app_id: Some(st_core::identity::APP_ID.to_string()), ..WindowOptions::default() };
        let (handle, root) = gpui_kit::open_window(opts, cx, |window, cx| {
            let view = cx.new(|cx| RootView::new(app, themes, theme_id, window, cx));
            let v = view.clone();
            window.on_window_should_close(cx, move |window, cx| v.update(cx, |this, cx| this.try_close(window, cx)));
            view
        })
        .expect("failed to open window");
        if traymenu::demo() {
            // development: both tray cards, playing and stopped-and-muted, held open for a capture
            let _ = handle.update(cx, |_, window, cx| root.update(cx, |this, cx| this.open_tray_samples(window, cx)));
        }
        let main_id = handle.window_id();
        cx.on_window_closed(move |cx, id| {
            // the app ends with its main window: dialog windows and tray popups alone do not keep it running
            if should_quit_on_close(id, main_id) {
                cx.quit();
            }
        })
        .detach();
    });
    ExitCode::SUCCESS
}

/// Whether closing `closed_id` ends the application: only the main window owns the process lifetime.
fn should_quit_on_close(closed_id: WindowId, main_id: WindowId) -> bool {
    closed_id == main_id
}

/// `--tray-menu-demo` (development): the tray menu opens once at start.
pub fn set_tray_menu_demo(on: bool) {
    traymenu::set_demo(on);
}

/// `--selftest`: headless checks; `--gui-smoke` adds one that opens the window on a fake player and closes it again.
pub fn selftest(options: &crate::cli::Options, data_dir: &std::path::Path) -> ExitCode {
    crate::selftest::run(options, data_dir, Some(&super::smoke::gui_smoke))
}

#[cfg(test)]
include!("run.tests.rs");
