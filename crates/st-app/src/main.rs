//! The application entry point (plan 6.9): CLI, data folder, instance lock, then the window.

use st_core::identity;
use st_store::paths::{self, Env, Platform};
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version") {
        println!("{}", identity::version_line());
        return ExitCode::SUCCESS;
    }
    let mut data_override: Option<PathBuf> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--data" {
            match it.next() {
                Some(d) => data_override = Some(PathBuf::from(d)),
                None => {
                    eprintln!("--data needs a folder");
                    return ExitCode::from(2);
                }
            }
        }
    }
    let selftest = args.iter().any(|a| a == "--selftest");
    for m in ["--network", "--gui-smoke", "--engine-check", "--selftest-report"] {
        if args.iter().any(|a| a == m) && !selftest {
            eprintln!("verification options require --selftest");
            return ExitCode::from(2);
        }
    }
    let exe = std::env::current_exe().and_then(|p| p.canonicalize()).unwrap_or_else(|_| PathBuf::from("."));
    let loc = match paths::resolve(data_override.as_deref(), &exe, &Env::from_process(), Platform::current()) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(e.exit_code() as u8);
        }
    };
    let data = match paths::open(&loc) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(e.exit_code() as u8);
        }
    };
    if selftest {
        return st_app::desktop::selftest(&args, data);
    }
    st_app::desktop::run(data)
}
