//! Start-up wiring (plan 6.9): data folder, stores, secrets, settings, provider host, player.

use crate::controller::{Controller, Deps};
use st_net::HttpService;
use st_player::{EngineConfig, EnginePlayer, Player};
use st_store::cache::DiskCache;
use st_store::files::Files;
use st_store::lists::{Bookmarks, LocalStations};
use st_store::paths::DataDir;
use st_store::secrets::{check_protection, Secrets};
use st_store::settings::Settings;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

// The audio engine sends the streaming agent, not the browser one: some stream servers answer a browser agent on their root
// address with a web page (a redirect to index.html), and the stream then fails as an unrecognised file format.
static NULL_AUDIO: AtomicBool = AtomicBool::new(false);

/// `--null-audio`: the engine plays into a null output (headless checks; nothing is heard).
pub fn set_null_audio(on: bool) {
    NULL_AUDIO.store(on, Ordering::SeqCst);
}

/// Everything created at start; the data folder keeps its instance lock for as long as this lives.
pub struct App {
    pub controller: Controller,
    pub data: Option<DataDir>,
    pub load_errors: Vec<String>,
    pub themes_dir: std::path::PathBuf,
    /// The one HTTP service (shared with the provider host); icon fetches use it too.
    pub http: Arc<HttpService>,
    /// The window check: no tray icon, no media keys and no picture fetched for a service.
    pub isolated: bool,
}

/// Build the application on an opened data folder.
pub fn open(root: &Path, data: Option<DataDir>, player: Option<Arc<dyn Player>>) -> App {
    assemble(root, data, player, |host, bookmarks, local| {
        let _ = Controller::register_builtin(host, bookmarks, local);
    })
}

/// The application of the window check: Favorites, Local and the one given list, no directory of the outside world, no
/// station pictures, and `isolated` set. `root` is a scratch folder.
pub fn open_isolated(root: &Path, player: Arc<dyn Player>, list: Arc<dyn st_host::Provider>) -> App {
    let mut app = assemble(root, None, Some(player), |host, bookmarks, local| {
        let _ = Controller::register_builtin_lists(host, bookmarks, local);
        let _ = host.register(list, false);
    });
    let settings = &app.controller.deps().settings;
    let _ = settings.set("station_icon_mode", "off".into());
    let _ = settings.set("show_album_art", false.into());
    app.isolated = true;
    app
}

fn assemble(root: &Path, data: Option<DataDir>, player: Option<Arc<dyn Player>>, register: impl FnOnce(&st_host::PluginHost, &Bookmarks, &LocalStations)) -> App {
    st_theme::write_example_theme(&root.join("themes"));
    let files = Files::new(root);
    let mut errs: Vec<String> = Vec::new();
    let protection = check_protection(root);
    let secrets = Secrets::load(&files, protection, &mut errs);
    let settings = Settings::load(&files, &secrets, &mut errs);
    let bookmarks = Bookmarks::load(&files, &mut errs);
    let local = LocalStations::load(&files, &mut errs);
    files.enable_async();
    let http = Arc::new(HttpService::new());
    let host = Arc::new(Controller::make_host(&settings, &secrets, http.clone()));
    register(&host, &bookmarks, &local);
    let player: Arc<dyn Player> = player.unwrap_or_else(|| Arc::new(EnginePlayer::new(EngineConfig { audio_driver: NULL_AUDIO.load(Ordering::SeqCst).then(|| "null".to_string()), user_agent: Some(st_net::STREAM_UA.to_string()), buffer_secs: settings.get_int("stream_preroll_secs", st_player::DEFAULT_BUFFER_SECS as i64).clamp(0, st_player::MAX_BUFFER_SECS as i64) as u32, ..EngineConfig::default() })));
    let disk = DiskCache::new(root);
    let deferred_history = data.is_some();
    let mut controller = Controller::with_history(Deps { host, player, settings, bookmarks, local, disk, files }, deferred_history);
    controller.set_http(http.clone());
    App { controller, data, load_errors: errs, themes_dir: root.join("themes"), http, isolated: false }
}
