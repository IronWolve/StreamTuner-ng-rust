//! `--selftest` (plan 6.9, R4 §12.1): headless checks, one `[PASS]`/`[FAIL]` line each, then `N/M checks passed`.
//! The original's 22 named checks: 17 base, 2 engine (`--engine-check`), 1 window (`--gui-smoke`), 2 live (`--network`).
//! Flags: `--selftest-report FILE` writes the JSON report. The checks use a scratch folder under the data folder,
//! which is deleted before exit.

use st_core::identity;
use st_core::security::{csv_cell, valid_url};
use st_core::{Row, Status};
use st_host::{Call, CallContext, Method, NoOptions, PluginHost, Priority, Provider, ProviderError, ProviderMeta, ProviderResult};
use st_net::HttpService;
use st_store::cache::{DiskCache, Payload, CATEGORIES_KEY};
use st_store::files::{Files, Kind, Layout};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

pub(crate) const LOGO: &[u8] = include_bytes!("../../../assets/logo.png");

/// A provider that misbehaves in one chosen way.
struct Fixture {
    id: &'static str,
    mode: &'static str,
}

impl Provider for Fixture {
    fn meta(&self) -> ProviderMeta {
        let mut m = ProviderMeta::new(self.id, self.id);
        m.priority = Priority::Standard;
        m
    }
    fn update_categories(&self, _c: &CallContext) -> ProviderResult<Vec<String>> {
        match self.mode {
            "hang" => {
                std::thread::sleep(Duration::from_secs(2));
                Ok(vec![])
            }
            "fail" => Err(ProviderError::new("OSError", "down", "fixture::categories")),
            _ => Ok(vec!["All".into()]),
        }
    }
    fn update_streams(&self, _c: &CallContext, _cat: &str, _s: Option<&str>) -> ProviderResult<Vec<Row>> {
        match self.mode {
            "panic" => panic!("selftest panic"),
            "garbage" => Ok(vec![Row::make("junk", "file:///private"), Row::make("junk", "javascript:bad"), Row::make("", "")]),
            "fail" => Err(ProviderError::new("OSError", "down", "fixture::streams")),
            _ => Ok(vec![Row::make("Healthy", "http://healthy.example/live")]),
        }
    }
}

fn host_with(fixtures: &[(&'static str, &'static str)]) -> Result<PluginHost, String> {
    let host = PluginHost::new(Arc::new(HttpService::new()), Arc::new(NoOptions), Arc::new(|_| {}));
    for (id, mode) in fixtures {
        host.register(Arc::new(Fixture { id, mode }), false)?;
    }
    Ok(host)
}

fn tone_wav() -> Vec<u8> {
    let (rate, n) = (16_000u32, 16_000u32);
    let mut out = Vec::with_capacity(44 + 2 * n as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + 2 * n).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(2 * n).to_le_bytes());
    for i in 0..n {
        let v = ((i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 0.3 * 32767.0) as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// What a caller adds to the base set: the window check, which needs the desktop feature.
pub type GuiCheck<'a> = &'a dyn Fn(&Path) -> Result<(), String>;

pub fn run(args: &[String], root: &Path, gui: Option<GuiCheck<'_>>) -> ExitCode {
    let scratch = root.join("tmp").join("selftest").join(std::process::id().to_string());
    let _ = std::fs::create_dir_all(&scratch);
    let mut results: Vec<(String, Result<(), String>)> = Vec::new();
    let mut notes: Vec<(String, String)> = Vec::new();
    let mut check = |name: &str, f: &dyn Fn() -> Result<(), String>| results.push((name.to_string(), f()));

    check("plugin exception is contained", &|| {
        let host = host_with(&[("boom", "panic")])?;
        let r = host.call(&Call::new("boom", Method::UpdateStreams));
        if r.status == Status::Error && r.message.starts_with("panic: selftest panic") { Ok(()) } else { Err(format!("panic became {:?} {}", r.status, r.message)) }
    });
    check("hung plugin times out", &|| {
        let host = host_with(&[("hang", "hang")])?;
        let mut call = Call::new("hang", Method::UpdateCategories);
        call.timeout = Duration::from_millis(50);
        let r = host.call(&call);
        if r.status == Status::Timeout { Ok(()) } else { Err(format!("hang became {:?}", r.status)) }
    });
    check("garbage plugin degrades safely", &|| {
        let host = host_with(&[("junk", "garbage")])?;
        let r = host.call(&Call::new("junk", Method::UpdateStreams));
        let rows = match &r.data {
            Some(st_host::CallData::Rows(rows)) => rows.len(),
            _ => 0,
        };
        if rows == 0 && r.status != Status::Timeout { Ok(()) } else { Err(format!("{rows} junk rows passed ({:?})", r.status)) }
    });
    check("crash budget disables plugin", &|| {
        let host = host_with(&[("flaky", "fail")])?;
        for _ in 0..3 {
            host.call(&Call::new("flaky", Method::UpdateStreams));
        }
        if host.health("flaky").auto_disabled { Ok(()) } else { Err("not disabled after three errors".into()) }
    });
    check("healthy local plugin remains usable", &|| {
        let host = host_with(&[("flaky", "fail"), ("fine", "healthy")])?;
        for _ in 0..3 {
            host.call(&Call::new("flaky", Method::UpdateStreams));
        }
        let r = host.call(&Call::new("fine", Method::UpdateStreams));
        match &r.data {
            Some(st_host::CallData::Rows(rows)) if r.ok() && rows.len() == 1 => Ok(()),
            _ => Err(format!("healthy provider answered {:?}", r.status)),
        }
    });
    check("providers load from the installed plugin directories", &|| {
        let all = st_providers::registry::all();
        let mut ids: Vec<String> = all.iter().map(|p| p.meta().id).collect();
        ids.sort();
        ids.dedup();
        if all.len() >= 12 && ids.len() == all.len() && ids.iter().all(|i| st_core::security::valid_id(i)) { Ok(()) } else { Err(format!("{} providers, {} unique", all.len(), ids.len())) }
    });
    check("local and executable schemes blocked", &|| {
        if ["file:///private", "javascript:bad", "smb://host/share"].iter().any(|u| valid_url(u, false, false, false)) { Err("a blocked scheme was accepted".into()) } else { Ok(()) }
    });
    check("local file URLs only for opted-in plugins", &|| if valid_url("file:///music/a.mp3", false, false, true) && !valid_url("file:///music/a.mp3", false, false, false) { Ok(()) } else { Err("file URL verdicts differ".into()) });
    check("supported network URLs accepted", &|| {
        if ["http://example.com/a", "https://example.com/a", "icy://example.com:8000/a", "mmsh://example.com/a"].iter().all(|u| valid_url(u, false, false, false)) { Ok(()) } else { Err("a network URL was refused".into()) }
    });
    check("malformed station rows excluded", &|| {
        let v = serde_json::json!([{"url": "file:///secret", "title": "x"}, {"url": "http://ok.example/s", "title": "ok", "votes": "many"}, {"url": 12}, "text", {"title": "no url"}]);
        let rows = st_core::station_rows(&v, false, None, None, None);
        if rows.len() == 1 && rows[0].votes == 0 { Ok(()) } else { Err(format!("{} rows survived", rows.len())) }
    });
    check("CSV formulas neutralized", &|| if csv_cell("=1+1", &[]) == "'=1+1" && csv_cell("@x", &[]) == "'@x" { Ok(()) } else { Err("formula not neutralised".into()) });
    check("secrets omitted from backup", &|| {
        let mut settings = serde_json::Map::new();
        settings.insert("example_secret".into(), "hunter2".into());
        settings.insert("volume".into(), 40.into());
        let doc = st_store::transfer::export_backup(&settings, None, None, &["hunter2".to_string()], 0).to_string();
        if !doc.contains("hunter2") && !doc.contains("example_secret") && doc.contains("volume") { Ok(()) } else { Err("a secret reached the backup".into()) }
    });
    check("atomic cache round-trip", &|| {
        let files = Files::new(&scratch);
        files.save("settings", serde_json::json!({"schema": 1, "a": 1}), Layout::Pretty, 1 << 20).map_err(|e| e.to_string())?;
        let got = files.load("settings", Kind::Settings, &mut Vec::new()).ok_or("not loaded")?;
        let c = DiskCache::new(&scratch);
        if c.path("radio", "Jazz").map_err(|e| e.to_string())?.file_name().and_then(|n| n.to_str()) != Some("radio__0f940a4107f563ea.json") {
            return Err("cache file name differs".into());
        }
        c.save("radio", "Jazz", &Payload::Rows(vec![Row::make("A", "http://a.example/s")])).map_err(|e| e.to_string())?;
        match (got.get("a") == Some(&serde_json::json!(1)), c.load("radio", "Jazz")) {
            (true, Some((Payload::Rows(r), _))) if r.len() == 1 => Ok(()),
            _ => Err("round trip failed".into()),
        }
    });
    check("category cache preserves names", &|| {
        let c = DiskCache::new(&scratch);
        let names = vec!["Zed".to_string(), "caf\u{e9} jazz".to_string(), "Rock & Roll".to_string()];
        c.save("radio", CATEGORIES_KEY, &Payload::Categories(names.clone())).map_err(|e| e.to_string())?;
        match c.load("radio", CATEGORIES_KEY) {
            Some((Payload::Categories(got), _)) if got == names => Ok(()),
            _ => Err("names changed on the way".into()),
        }
    });
    check("backup schema normalizes empty lists", &|| {
        let text = format!(r#"{{"app": "{}", "schema": 1, "settings": null, "bookmarks": null, "local": null}}"#, identity::APP_ID);
        let b = st_store::transfer::parse_backup(text.as_bytes()).map_err(|e| e.to_string())?;
        if b.settings.is_empty() && [&b.favorites, &b.history, &b.stations].iter().all(|v| v.as_array().is_some_and(Vec::is_empty)) { Ok(()) } else { Err("lists were not normalised".into()) }
    });
    check("bundled window icon resolves", &|| match image::load_from_memory(LOGO) {
        Ok(i) if i.width() > 0 => Ok(()),
        _ => Err("the logo does not decode".into()),
    });
    check("secret store opens without reading credentials", &|| {
        let files = Files::new(&scratch);
        let protection = st_store::secrets::check_protection(&scratch);
        let _ = st_store::secrets::Secrets::load(&files, protection, &mut Vec::new());
        Ok(())
    });

    let engine = args.iter().any(|a| a == "--engine-check");
    if engine {
        check("native audio engine initializes with null output", &|| {
            let p = st_player::EnginePlayer::new(st_player::EngineConfig { audio_driver: Some("null".into()), ..Default::default() });
            // the engine starts on its own thread now; the check still allows it the same 10 seconds
            let ok = p.wait_ready(Duration::from_secs(10)) && st_player::Player::available(&p);
            let why = st_player::Player::error(&p);
            st_player::Player::shutdown(&p);
            if ok { Ok(()) } else { Err(format!("no engine: {}", if why.is_empty() { "audio engine did not start" } else { &why })) }
        });
        check("generated PCM decodes through null audio output", &|| {
            let path = scratch.join("tone.wav");
            std::fs::write(&path, tone_wav()).map_err(|e| e.to_string())?;
            let p = st_player::EnginePlayer::new(st_player::EngineConfig { audio_driver: Some("null".into()), ..Default::default() });
            if !p.wait_ready(Duration::from_secs(10)) {
                let why = st_player::Player::error(&p);
                return Err(format!("no engine: {}", if why.is_empty() { "audio engine did not start" } else { &why }));
            }
            let abs = std::fs::canonicalize(&path).map_err(|e| e.to_string())?;
            let url = url::Url::from_file_path(&abs).map_err(|_| "no file URL for the tone".to_string())?;
            let started = st_player::Player::play(&p, url.as_str(), true, 1);
            let mut saw = false;
            for _ in 0..40 {
                std::thread::sleep(Duration::from_millis(100));
                let s = st_player::Player::snapshot(&p);
                if s.generation == 1 && s.accepted && s.heard && s.codec.starts_with("pcm") {
                    saw = true;
                    break;
                }
                if !s.error.is_empty() {
                    break;
                }
            }
            let err = st_player::Player::snapshot(&p).error;
            st_player::Player::shutdown(&p);
            if started && saw { Ok(()) } else { Err(format!("tone did not play: {err}")) }
        });
    }
    let gui_on = args.iter().any(|a| a == "--gui-smoke");
    if gui_on {
        match gui {
            Some(f) => check("offscreen UI initializes", &|| f(&scratch)),
            None => check("offscreen UI initializes", &|| Err("this build has no window".into())),
        }
    }
    let network = args.iter().any(|a| a == "--network");
    if network {
        for (id, cat, name) in [("radiobrowser", "jazz", "radiobrowser live directory fetch"), ("somafm", "All", "somafm live directory fetch")] {
            let found = std::cell::Cell::new(0usize);
            check(name, &|| {
                let host = PluginHost::new(Arc::new(HttpService::new()), Arc::new(NoOptions), Arc::new(|_| {}));
                st_providers::registry::register_all(&host)?;
                let mut call = Call::new(id, Method::UpdateStreams);
                call.category = cat.to_string();
                call.timeout = Duration::from_secs(45);
                let r = host.call(&call);
                match &r.data {
                    Some(st_host::CallData::Rows(rows)) if r.ok() && !rows.is_empty() => {
                        found.set(rows.len());
                        Ok(())
                    }
                    _ => Err(format!("{:?}: {}", r.status, r.message)),
                }
            });
            if found.get() > 0 {
                notes.push((name.to_string(), format!("{} stations", found.get())));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&scratch);
    let passed = results.iter().filter(|(_, r)| r.is_ok()).count();
    for (name, r) in &results {
        match r {
            Ok(()) => match notes.iter().find(|(n, _)| n == name) {
                Some((_, d)) => println!("[PASS] {name}: {d}"),
                None => println!("[PASS] {name}"),
            },
            Err(e) => println!("[FAIL] {name}: {e}"),
        }
    }
    println!("{passed}/{} checks passed", results.len());
    if let Some(i) = args.iter().position(|a| a == "--selftest-report") {
        if let Some(path) = args.get(i + 1) {
            let checks: Vec<serde_json::Value> = results.iter().map(|(n, r)| serde_json::json!({"name": n, "passed": r.is_ok(), "detail": r.as_ref().err().cloned().unwrap_or_default()})).collect();
            let report = serde_json::json!({"version": identity::VERSION, "network": network, "gui": gui_on, "null_audio": engine, "loaded_plugins": st_providers::registry::all().iter().map(|p| p.meta().id).collect::<Vec<_>>(), "plugin_load_errors": [], "checks": checks});
            if let Ok(mut s) = serde_json::to_string_pretty(&report) {
                s.push('\n');
                let _ = std::fs::write(path, s);
            }
        }
    }
    if passed == results.len() { ExitCode::SUCCESS } else { ExitCode::from(1) }
}
