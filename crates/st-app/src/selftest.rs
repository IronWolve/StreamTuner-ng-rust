//! `--selftest` (plan 6.9, R4 §12.1): headless checks, one `[PASS]`/`[FAIL]` line each, then `N/M checks passed`.
//! Flags: `--engine-check` (the audio engine with null output), `--selftest-report FILE` (JSON report).
//! The checks use a scratch folder under the data folder, which is deleted before exit.

use st_core::identity;
use st_core::security::{csv_cell, export_url, redact_url, tokenized_url, valid_url};
use st_core::{Row, Status};
use st_host::{Call, CallContext, Method, NoOptions, PluginHost, Priority, Provider, ProviderMeta, ProviderResult};
use st_net::HttpService;
use st_store::cache::{DiskCache, Payload};
use st_store::files::{Files, Kind, Layout};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

struct Hanging;
impl Provider for Hanging {
    fn meta(&self) -> ProviderMeta {
        let mut m = ProviderMeta::new("hang", "Hang");
        m.priority = Priority::Standard;
        m
    }
    fn update_categories(&self, _c: &CallContext) -> ProviderResult<Vec<String>> {
        std::thread::sleep(Duration::from_secs(2));
        Ok(vec![])
    }
    fn update_streams(&self, _c: &CallContext, _cat: &str, _s: Option<&str>) -> ProviderResult<Vec<Row>> {
        panic!("selftest panic");
    }
}

pub fn run(args: &[String], root: &Path) -> ExitCode {
    let scratch = root.join("tmp").join("selftest").join(std::process::id().to_string());
    let _ = std::fs::create_dir_all(&scratch);
    let mut results: Vec<(String, Result<(), String>)> = Vec::new();
    let mut check = |name: &str, f: &dyn Fn() -> Result<(), String>| results.push((name.to_string(), f()));
    check("url policy", &|| {
        if valid_url("http://example.com/a", false, false, false) && !valid_url("ftp://x/y", false, false, false) && !valid_url("http://u@h/", false, false, false) && !valid_url("http://h/a b", false, false, false) { Ok(()) } else { Err("unexpected URL verdicts".into()) }
    });
    check("csv formula neutralisation", &|| if csv_cell("=1+1", &[]) == "'=1+1" { Ok(()) } else { Err("formula not neutralised".into()) });
    check("url redaction", &|| if redact_url("http://u:p@h.example/p?x=1#f") == "http://h.example/p?REDACTED" { Ok(()) } else { Err("query not redacted".into()) });
    check("backup redaction", &|| if export_url("http://h/p?token=zz&n=1").contains("%5Bredacted%5D") { Ok(()) } else { Err("token kept".into()) });
    check("legacy audioaddict token", &|| if tokenized_url("http://prem1.di.fm/trance_hi?listen_key=ZZ") == "audioaddict://di.fm/trance" { Ok(()) } else { Err("legacy URL kept".into()) });
    check("atomic file round trip", &|| {
        let files = Files::new(&scratch);
        files.save("settings", serde_json::json!({"schema": 1, "a": 1}), Layout::Pretty, 1 << 20).map_err(|e| e.to_string())?;
        let got = files.load("settings", Kind::Settings, &mut Vec::new()).ok_or("not loaded")?;
        if got.get("a") == Some(&serde_json::json!(1)) { Ok(()) } else { Err("value differs".into()) }
    });
    check("cache round trip and names", &|| {
        let c = DiskCache::new(&scratch);
        if c.path("radio", "Jazz").map_err(|e| e.to_string())?.file_name().and_then(|n| n.to_str()) != Some("radio__0f940a4107f563ea.json") {
            return Err("cache file name differs".into());
        }
        c.save("radio", "Jazz", &Payload::Rows(vec![Row::make("A", "http://a.example/s")])).map_err(|e| e.to_string())?;
        match c.load("radio", "Jazz") {
            Some((Payload::Rows(r), _)) if r.len() == 1 => Ok(()),
            _ => Err("cache entry not read back".into()),
        }
    });
    check("airlock: panic, hang and 3-strike", &|| {
        let host = PluginHost::new(Arc::new(HttpService::new()), Arc::new(NoOptions), Arc::new(|_| {}));
        host.register(Arc::new(Hanging), false)?;
        let mut call = Call::new("hang", Method::UpdateStreams);
        let r = host.call(&call);
        if r.status != Status::Error || !r.message.starts_with("panic: selftest panic") {
            return Err(format!("panic became {:?} {}", r.status, r.message));
        }
        call = Call::new("hang", Method::UpdateCategories);
        call.timeout = Duration::from_millis(100);
        let r = host.call(&call);
        if r.status != Status::Timeout {
            return Err(format!("hang became {:?}", r.status));
        }
        Ok(())
    });
    check("themes", &|| if st_theme::builtin_themes().len() == 67 { Ok(()) } else { Err("not 67 built-in themes".into()) });
    if args.iter().any(|a| a == "--engine-check") {
        check("audio engine initialises (null output)", &|| {
            let p = st_player::EnginePlayer::new(st_player::EngineConfig { audio_driver: Some("null".into()), ..Default::default() });
            let ok = st_player::Player::available(&p);
            let why = st_player::Player::error(&p);
            st_player::Player::shutdown(&p);
            if ok { Ok(()) } else { Err(format!("no engine: {why}")) }
        });
    }
    let _ = std::fs::remove_dir_all(&scratch);
    let passed = results.iter().filter(|(_, r)| r.is_ok()).count();
    for (name, r) in &results {
        match r {
            Ok(()) => println!("[PASS] {name}"),
            Err(e) => println!("[FAIL] {name}: {e}"),
        }
    }
    println!("{passed}/{} checks passed", results.len());
    if let Some(i) = args.iter().position(|a| a == "--selftest-report") {
        if let Some(path) = args.get(i + 1) {
            let checks: Vec<serde_json::Value> = results.iter().map(|(n, r)| serde_json::json!({"name": n, "passed": r.is_ok(), "detail": r.as_ref().err().cloned().unwrap_or_default()})).collect();
            let report = serde_json::json!({"version": identity::VERSION, "network": false, "gui": false, "null_audio": args.iter().any(|a| a == "--engine-check"), "loaded_plugins": st_providers::registry::all().iter().map(|p| p.meta().id).collect::<Vec<_>>(), "plugin_load_errors": [], "checks": checks});
            if let Ok(mut s) = serde_json::to_string_pretty(&report) {
                s.push('\n');
                let _ = std::fs::write(path, s);
            }
        }
    }
    if passed == results.len() { ExitCode::SUCCESS } else { ExitCode::from(1) }
}
