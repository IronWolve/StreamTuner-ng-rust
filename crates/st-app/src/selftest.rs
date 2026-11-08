//! `--selftest` (plan 6.9, R4 §12.1): headless checks of the security and storage rules, one line each.

use st_core::security::{csv_cell, redact_url, tokenized_url, valid_url};
use std::process::ExitCode;

pub fn run(args: &[String], _root: &std::path::Path) -> ExitCode {
    let mut results: Vec<(&str, Result<(), String>)> = Vec::new();
    let mut check = |name: &'static str, f: &dyn Fn() -> Result<(), String>| results.push((name, f()));
    check("url policy", &|| {
        if valid_url("http://example.com/a", false, false, false) && !valid_url("ftp://x/y", false, false, false) && !valid_url("http://u@h/", false, false, false) { Ok(()) } else { Err("unexpected URL verdicts".into()) }
    });
    check("csv formula neutralisation", &|| if csv_cell("=1+1", &[]) == "'=1+1" { Ok(()) } else { Err("formula not neutralised".into()) });
    check("url redaction", &|| if redact_url("http://u:p@h.example/p?x=1#f") == "http://h.example/p?REDACTED" { Ok(()) } else { Err("query not redacted".into()) });
    check("legacy audioaddict token", &|| if tokenized_url("http://prem1.di.fm/trance_hi?listen_key=ZZ") == "audioaddict://di.fm/trance" { Ok(()) } else { Err("legacy URL kept".into()) });
    let passed = results.iter().filter(|(_, r)| r.is_ok()).count();
    for (name, r) in &results {
        match r {
            Ok(()) => println!("[PASS] {name}"),
            Err(e) => println!("[FAIL] {name}: {e}"),
        }
    }
    println!("{passed}/{} checks passed", results.len());
    let _ = args;
    if passed == results.len() { ExitCode::SUCCESS } else { ExitCode::from(1) }
}
