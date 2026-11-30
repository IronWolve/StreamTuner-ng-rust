//! The window check of `--selftest --gui-smoke` (plan 6.9): the real window and Options on a scratch folder, with a
//! silent player and a fixture list. It loads that list, changes category and reloads, and each step has to reach a
//! drawn frame. It shows no tray icon, takes no media keys and makes no request.

use super::RootView;
use crate::bootstrap::{self, App};
use gpui_kit::prelude::*;
use gpui_kit::*;
use st_core::Row;
use st_host::{CallContext, Provider, ProviderMeta, ProviderResult};
use st_theme::Theme;
use st_ui::apply_theme;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SERVICE: &str = "verification";
const CATEGORIES: [&str; 2] = ["First", "Second"];
/// How long each step may take, in steps of `PAUSE`.
const TRIES: u32 = 250;
const PAUSE: Duration = Duration::from_millis(20);

/// One station per category, named after the category and the fetch that made it.
struct Fixture {
    revision: AtomicU32,
}

impl Provider for Fixture {
    fn meta(&self) -> ProviderMeta {
        let mut meta = ProviderMeta::new(SERVICE, "Verification");
        meta.priority = st_host::Priority::Standard;
        meta
    }
    fn update_categories(&self, _c: &CallContext) -> ProviderResult<Vec<String>> {
        Ok(CATEGORIES.map(String::from).to_vec())
    }
    fn update_streams(&self, _c: &CallContext, category: &str, _s: Option<&str>) -> ProviderResult<Vec<Row>> {
        let revision = self.revision.load(Ordering::SeqCst);
        Ok(vec![Row::make(&format!("{category} {revision}"), &format!("https://example.com/{category}/{revision}"))])
    }
    fn invalidate_cache(&self) {
        self.revision.fetch_add(1, Ordering::SeqCst);
    }
}

/// The fetch behind the list on screen, when it is the one expected: exactly one station of `category`, made by a later
/// fetch than `after`, in the table's list as well (`table`: how many rows it holds, and where it has that station).
fn shown_revision(rows: &[Row], table: (usize, Option<usize>), category: &str, after: u32) -> Option<u32> {
    let [row] = rows else { return None };
    let revision: u32 = row.title.strip_prefix(category)?.trim().parse().ok()?;
    (revision > after && table == (1, Some(0))).then_some(revision)
}

/// Ask until there is an answer.
async fn until<T>(cx: &mut AsyncApp, what: &str, mut ask: impl FnMut(&mut gpui_kit::App) -> Option<T>) -> Result<T, String> {
    for _ in 0..TRIES {
        if let Some(answer) = cx.update(|cx| ask(cx)) {
            return Ok(answer);
        }
        cx.background_executor().timer(PAUSE).await;
    }
    Err(format!("{what}: not within {} s", (PAUSE * TRIES).as_secs()))
}

/// The category's station is in the list and the table, and a frame has been drawn with that list.
async fn listed(cx: &mut AsyncApp, view: &Entity<RootView>, category: &str, after: u32) -> Result<u32, String> {
    let view = view.clone();
    until(cx, &format!("the {category} list on screen"), move |cx| {
        let root = view.read(cx);
        let rows = &root.app.controller.view.rows;
        let table = root.table.read(cx);
        let place = rows.first().and_then(|r| table.displayed_index(&r.url));
        let drawn = root.drawn == Some(root.app.controller.view.rows_rev);
        shown_revision(rows, (table.total(), place), category, after).filter(|_| drawn)
    })
    .await
}

async fn drive(cx: &mut AsyncApp, window: AnyWindowHandle, view: Entity<RootView>) -> Result<(), String> {
    let v = view.clone();
    until(cx, "a first frame", move |cx| v.read(cx).drawn.map(|_| ())).await?;
    if !cx.update(|cx| view.read(cx).app.controller.view.services.iter().any(|s| s.id == SERVICE)) {
        return Err("the fixture is not in the sidebar".into());
    }
    cx.update(|cx| view.update(cx, |this, cx| {
        this.app.controller.select_service(SERVICE);
        cx.notify();
    }));
    let first = listed(cx, &view, CATEGORIES[0], 0).await?;
    if cx.update(|cx| view.read(cx).app.controller.view.categories != CATEGORIES) {
        return Err("the categories of the fixture are not listed".into());
    }
    cx.update(|cx| view.update(cx, |this, cx| {
        this.app.controller.select_category(CATEGORIES[1]);
        cx.notify();
    }));
    let second = listed(cx, &view, CATEGORIES[1], 0).await?;
    cx.update(|cx| view.update(cx, |this, cx| {
        this.app.controller.reload();
        cx.notify();
    }));
    listed(cx, &view, CATEGORIES[1], second.max(first)).await?;
    cx.update(|cx| window.update(cx, |_, window, cx| view.update(cx, |this, cx| this.options_dialog(window, cx))))
        .map_err(|e| format!("Options could not be opened: {e}"))?;
    let v = view.clone();
    until(cx, "a frame of the Options window", move |cx| v.read(cx).options_drawn.get().then_some(())).await?;
    // Close Options and confirm the main window's 40 ms poll loop keeps running afterward.
    cx.update(|cx| {
        for w in cx.windows() {
            if w != window {
                let _ = w.update(cx, |_, w, _| w.remove_window());
            }
        }
    });
    let after_close = cx.update(|cx| view.read(cx).ticks);
    let v = view.clone();
    until(cx, "the poll loop to keep ticking after Options closes", move |cx| {
        (v.read(cx).ticks >= after_close.saturating_add(3)).then_some(())
    })
    .await
}

/// Build the application on the scratch folder, run the steps above and quit.
pub(super) fn gui_smoke(scratch: &std::path::Path) -> Result<(), String> {
    let result: Arc<Mutex<Result<(), String>>> = Arc::new(Mutex::new(Err("the window never opened".into())));
    let fixture = Arc::new(Fixture { revision: AtomicU32::new(1) });
    let app = bootstrap::open_isolated(&scratch.join("ui"), Arc::new(st_player::FakePlayer::new()), fixture);
    let http = app.http.clone();
    http.reset_peak();
    let files = app.controller.deps().files.clone();
    let holder: Arc<Mutex<Option<App>>> = Arc::new(Mutex::new(Some(app)));
    let out = result.clone();
    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        let Some(app) = holder.lock().unwrap().take() else { return };
        let themes: Vec<Theme> = st_theme::builtin_themes();
        apply_theme(&st_theme::find(&themes, "dark"), false, None, 14.0, cx);
        // not mapped: outside a headless server nothing appears in front of whoever runs the check
        let hidden = WindowOptions { show: false, focus: false, ..WindowOptions::default() };
        let opened = gpui_kit::open_window(hidden, cx, |window, cx| cx.new(|cx| RootView::new(app, themes, "dark".into(), window, cx)));
        let Ok((handle, view)) = opened else {
            *out.lock().unwrap() = Err("the window could not be created".into());
            cx.quit();
            return;
        };
        *out.lock().unwrap() = Err("the window closed before the check ended".into());
        let out = out.clone();
        cx.spawn(async move |cx| {
            let done = drive(cx, handle.into(), view.clone()).await;
            *out.lock().unwrap() = done;
            cx.update(|cx| {
                view.update(cx, |this, _| {
                    this.shut = true;
                    this.icons.shutdown();
                    this.app.controller.shutdown();
                });
                cx.quit();
            });
        })
        .detach();
    });
    // pending writes end before the scratch folder is removed
    files.shutdown();
    let requests = http.connections().1;
    let done = result.lock().unwrap().clone();
    done.and_then(|()| if requests == 0 { Ok(()) } else { Err(format!("the check made requests ({requests} at once)")) })
}

#[cfg(test)]
include!("smoke.tests.rs");
