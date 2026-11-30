//! The application entry point (plan 6.9): CLI, data folder, instance lock, then the window.
// a Windows window application has no console of its own; a command line that started it still gets the output
#![cfg_attr(windows, windows_subsystem = "windows")]

use st_app::cli::{self, Command};
use st_core::identity;
use st_store::paths::{self, Env, Platform};
use std::process::ExitCode;

/// A startup failure: to the console when there is one, and in a message box when the app was started from Explorer.
fn fail(text: &str, code: u8) -> ExitCode {
    eprintln!("{text}");
    #[cfg(windows)]
    winio::message(text);
    ExitCode::from(code)
}

/// A failure to start once the command line is understood. Outside Windows, where the message box does it, a start
/// without a terminal also shows a pop-up.
fn fail_start(text: &str, code: u8) -> ExitCode {
    #[cfg(not(windows))]
    st_app::desktop::show_failed_start(text, std::io::IsTerminal::is_terminal(&std::io::stderr()));
    fail(text, code)
}

#[cfg(windows)]
mod winio {
    use std::os::windows::io::AsRawHandle as _;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};

    static CONSOLE: AtomicBool = AtomicBool::new(false);

    /// Share the console of the program that started us (cmd, PowerShell) so `--version` and `--selftest` can print;
    /// output that is already redirected to a file or pipe is left alone.
    pub fn attach_parent_console() {
        // SAFETY: plain console calls with valid constants; the opened console file is kept for the life of the process
        unsafe {
            let err_h = GetStdHandle(STD_ERROR_HANDLE);
            let has_stderr = !err_h.is_null() && err_h != INVALID_HANDLE_VALUE;
            if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
                if has_stderr {
                    CONSOLE.store(true, Ordering::SeqCst);
                }
                return;
            }
            CONSOLE.store(true, Ordering::SeqCst);
            for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
                let h = GetStdHandle(which);
                if h.is_null() || h == INVALID_HANDLE_VALUE {
                    if let Ok(f) = std::fs::OpenOptions::new().write(true).open("CONOUT$") {
                        SetStdHandle(which, f.as_raw_handle() as _);
                        std::mem::forget(f);
                    }
                }
            }
        }
    }

    pub fn message(text: &str) {
        if CONSOLE.load(Ordering::SeqCst) {
            return;
        }
        let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
        // SAFETY: both strings are NUL-terminated and outlive the call
        unsafe {
            MessageBoxW(std::ptr::null_mut(), wide(text).as_ptr(), wide(st_core::identity::APP_NAME).as_ptr(), MB_OK | MB_ICONERROR);
        }
    }
}

fn main() -> ExitCode {
    #[cfg(windows)]
    winio::attach_parent_console();
    let options = match cli::parse(std::env::args_os().skip(1)) {
        Ok(Command::Run(o)) => o,
        Ok(Command::Version) => {
            println!("{}", identity::version_line());
            return ExitCode::SUCCESS;
        }
        Ok(Command::Help) => {
            println!("{}", cli::help(identity::APP_ID));
            return ExitCode::SUCCESS;
        }
        Err(e) => return fail(&format!("{e} (see --help)"), 2),
    };
    st_app::bootstrap::set_null_audio(options.null_audio);
    st_app::desktop::set_tray_menu_demo(options.tray_menu_demo);
    let exe = std::env::current_exe().and_then(|p| p.canonicalize()).map(paths::plain_path).unwrap_or_default();
    let loc = match paths::resolve(options.data.as_deref(), &exe, &Env::from_process(), Platform::current()) {
        Ok(l) => l,
        Err(e) => return fail_start(&e.to_string(), e.exit_code() as u8),
    };
    // the self-check only borrows a scratch folder there: it takes no instance lock and writes no panic log, so it
    // runs beside an open program and leaves that program's files alone
    if options.selftest {
        return st_app::desktop::selftest(&options, &loc.dir);
    }
    let data = match paths::open(&loc) {
        Ok(d) => d,
        Err(e) => return fail_start(&e.to_string(), e.exit_code() as u8),
    };
    install_panic_hook(&data.root);
    st_app::desktop::run(data)
}

/// A bounded, best-effort panic line in `logs/panic.log` (always on, 256 KiB with one rotation); never aborts or blocks.
fn install_panic_hook(root: &std::path::Path) {
    use std::io::Write;
    let dir = root.join("logs");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("panic.log");
    std::panic::set_hook(Box::new(move |info| {
        let line = format!("{} panic: {info}\n", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()));
        let redacted = redact(&line);
        if std::fs::metadata(&path).map(|m| m.len() > 256 * 1024).unwrap_or(false) {
            let _ = std::fs::rename(&path, dir.join("panic.1.log"));
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = f.write_all(redacted.as_bytes());
        }
        let _ = std::io::stderr().write_all(redacted.as_bytes());
    }));
}

fn redact(s: &str) -> String {
    st_core::security::redact_text(s, &[])
}
