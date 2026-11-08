//! File pickers (plan 4.13.7): the platform's own open and save dialogs. The titles and type filters of the original
//! are not offered by the platform layer; the default names, the appended suffixes and cancel semantics are kept.

use super::RootView;
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::path::{Path, PathBuf};

fn home_dir(fallback: &Path) -> PathBuf {
    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(|| fallback.to_path_buf())
}

impl RootView {
    fn dialog_failed(&mut self, e: &dyn std::fmt::Display, cx: &mut Context<Self>) {
        self.app.controller.set_status(&format!("\u{26a0} The file dialog could not be opened: {e}"), true, Some(6));
        cx.notify();
    }

    /// Ask for one existing file; `then` runs with it. Cancelling does nothing.
    pub(crate) fn pick_file(&mut self, cx: &mut Context<Self>, then: impl FnOnce(&mut RootView, PathBuf, &mut Context<RootView>) + 'static) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
        cx.spawn(async move |this, cx| match rx.await {
            Ok(Ok(Some(paths))) => {
                if let Some(p) = paths.into_iter().next() {
                    let _ = this.update(cx, |t, cx| then(t, p, cx));
                }
            }
            Ok(Err(e)) => {
                let _ = this.update(cx, |t, cx| t.dialog_failed(&e, cx));
            }
            _ => {}
        })
        .detach();
    }

    /// Ask for a new file path with a suggested name; `then` runs with it. Cancelling does nothing.
    pub(crate) fn pick_save(&mut self, name: &str, cx: &mut Context<Self>, then: impl FnOnce(&mut RootView, PathBuf, &mut Context<RootView>) + 'static) {
        let dir = home_dir(&self.app.themes_dir);
        let rx = cx.prompt_for_new_path(&dir, Some(name));
        cx.spawn(async move |this, cx| match rx.await {
            Ok(Ok(Some(p))) => {
                let _ = this.update(cx, |t, cx| then(t, p, cx));
            }
            Ok(Err(e)) => {
                let _ = this.update(cx, |t, cx| t.dialog_failed(&e, cx));
            }
            _ => {}
        })
        .detach();
    }
}
