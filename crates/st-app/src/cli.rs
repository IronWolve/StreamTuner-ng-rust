//! The command line (plan 6.9): `--version`, `--help`, the self-test and its options, `--data DIR`, and two
//! development switches. Anything else is refused, so a mistyped option never starts the program on the wrong folder.

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    pub data: Option<PathBuf>,
    pub selftest: bool,
    pub network: bool,
    pub gui_smoke: bool,
    pub engine_check: bool,
    /// Where the self-test writes its JSON report.
    pub report: Option<PathBuf>,
    pub null_audio: bool,
    pub tray_menu_demo: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Run(Options),
    Version,
    Help,
}

pub fn help(program: &str) -> String {
    format!(
        "Usage: {program} [options]\n\n\
         --data DIR              use DIR as the data folder (also --data=DIR)\n\
         --version               print the version and exit\n\
         --help                  show this text and exit\n\
         --selftest              run the headless self-check and exit\n\
         --network               include live directory fetches in --selftest\n\
         --gui-smoke             include the window check in --selftest\n\
         --engine-check          include the audio engine, with no sound, in --selftest\n\
         --selftest-report FILE  write the result of --selftest as JSON\n\
         --null-audio            development: play into a null output\n\
         --tray-menu-demo        development: open the tray cards at start"
    )
}

/// The text after `name=` when the argument has that form. The value need not be readable text.
fn after_equals<'a>(arg: &'a OsStr, name: &str) -> Option<&'a OsStr> {
    let rest = arg.as_encoded_bytes().strip_prefix(name.as_bytes())?.strip_prefix(b"=")?;
    // SAFETY: the bytes come from an `OsStr` and are cut right after an ASCII `=`, which the encoding allows
    Some(unsafe { OsStr::from_encoded_bytes_unchecked(rest) })
}

/// The path an option takes: the part after `=`, or the next argument. Another option is not a path.
fn path_value(name: &str, what: &str, joined: Option<&OsStr>, rest: &mut dyn Iterator<Item = OsString>) -> Result<PathBuf, String> {
    let value = match joined {
        Some(v) => v.to_os_string(),
        None => rest.next().unwrap_or_default(),
    };
    if value.is_empty() || (joined.is_none() && value.as_encoded_bytes().starts_with(b"--")) {
        return Err(format!("{name} needs {what}"));
    }
    Ok(PathBuf::from(value))
}

/// `args` without the program's own name.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    let mut o = Options::default();
    let (mut version, mut help) = (false, false);
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.to_str() {
            Some("--version") => version = true,
            Some("--help" | "-h") => help = true,
            Some("--selftest") => o.selftest = true,
            Some("--network") => o.network = true,
            Some("--gui-smoke") => o.gui_smoke = true,
            Some("--engine-check") => o.engine_check = true,
            Some("--null-audio") => o.null_audio = true,
            Some("--tray-menu-demo") => o.tray_menu_demo = true,
            Some("--data") => o.data = Some(path_value("--data", "a folder", None, &mut it)?),
            Some("--selftest-report") => o.report = Some(path_value("--selftest-report", "a file name", None, &mut it)?),
            // the process number an older desktop adds when the program is opened from it
            Some(a) if cfg!(target_os = "macos") && a.starts_with("-psn_") => {}
            _ => {
                if let Some(v) = after_equals(&arg, "--data") {
                    o.data = Some(path_value("--data", "a folder", Some(v), &mut it)?);
                } else if let Some(v) = after_equals(&arg, "--selftest-report") {
                    o.report = Some(path_value("--selftest-report", "a file name", Some(v), &mut it)?);
                } else {
                    return Err(format!("unknown argument: {}", arg.to_string_lossy()));
                }
            }
        }
    }
    if help {
        return Ok(Command::Help);
    }
    if !o.selftest && (o.network || o.gui_smoke || o.engine_check || o.report.is_some()) {
        return Err("verification options require --selftest".into());
    }
    Ok(if version { Command::Version } else { Command::Run(o) })
}

#[cfg(test)]
include!("cli.tests.rs");
