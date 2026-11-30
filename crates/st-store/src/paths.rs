//! Data-folder resolution (plan 6.1, decision D12) and the instance lock (D36).

use crate::error::{Result, StoreError};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};

/// The environment the resolution reads; tests pass their own.
#[derive(Debug, Clone, Default)]
pub struct Env {
    pub appimage: Option<PathBuf>,
    pub appdir: Option<PathBuf>,
    pub xdg_data_home: Option<PathBuf>,
    pub home: Option<PathBuf>,
}

impl Env {
    pub fn from_process() -> Env {
        let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        Env { appimage: var("APPIMAGE"), appdir: var("APPDIR"), xdg_data_home: var("XDG_DATA_HOME"), home: var("HOME") }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    MacOs,
    Linux,
}

impl Platform {
    pub fn current() -> Platform {
        if cfg!(windows) {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::MacOs
        } else {
            Platform::Linux
        }
    }
}

/// Where the data folder is and whether this app creates it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub dir: PathBuf,
    /// True when the folder is the Linux user folder or a Windows/macOS `data/` the app may create.
    pub create: bool,
    /// True when created by us with owner-only permissions (Linux user folder).
    pub private: bool,
}

/// Resolving a program's path on Windows gives the extended form (`\\?\C:\...`, `\\?\UNC\server\...`). The shell does
/// not open such a path and it is not what a person knows the folder as, so the prefix is taken off again. Any other
/// path, a volume given by its identifier included, is returned as it is.
pub fn plain_path(path: PathBuf) -> PathBuf {
    let Some(rest) = path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) else { return path };
    if let Some(share) = rest.strip_prefix(r"UNC\") {
        return PathBuf::from(format!(r"\\{share}"));
    }
    let b = rest.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
        return PathBuf::from(rest);
    }
    path
}

/// Resolve the data folder from the running executable, never from the working directory.
pub fn resolve(data_override: Option<&Path>, exe: &Path, env: &Env, platform: Platform) -> Result<Location> {
    if let Some(d) = data_override {
        return Ok(Location { dir: d.to_path_buf(), create: true, private: false });
    }
    let exe_dir = exe
        .parent()
        .filter(|p| p.is_absolute())
        .ok_or_else(|| StoreError::DataFolder("Cannot find the folder of the program.".into()))?;
    match platform {
        Platform::Windows => Ok(Location { dir: exe_dir.join("data"), create: true, private: false }),
        Platform::MacOs => {
            // .../Name.app/Contents/MacOS/exe -> the directory that contains Name.app
            let app = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app"));
            let base = app.and_then(|a| a.parent()).unwrap_or(exe_dir);
            Ok(Location { dir: base.join("data"), create: true, private: false })
        }
        Platform::Linux => {
            let mut base = exe_dir.to_path_buf();
            if let (Some(img), Some(dir)) = (&env.appimage, &env.appdir) {
                let inside = exe.starts_with(dir)
                    || fs::canonicalize(dir).is_ok_and(|canon| exe.starts_with(&canon));
                if img.is_absolute() && dir.is_absolute() && img.is_file() && inside {
                    if let Some(p) = img.parent() {
                        base = p.to_path_buf();
                    }
                }
            }
            let candidate = base.join("data");
            if candidate.is_dir() {
                return Ok(Location { dir: candidate, create: false, private: false });
            }
            let user = match &env.xdg_data_home {
                Some(x) if x.is_absolute() => x.clone(),
                _ => env
                    .home
                    .as_ref()
                    .filter(|h| h.is_absolute())
                    .ok_or_else(|| StoreError::DataFolder("Cannot find the home folder for the data folder.".into()))?
                    .join(".local/share"),
            };
            Ok(Location { dir: user.join(st_core::identity::APP_ID), create: true, private: true })
        }
    }
}

/// An opened data folder holding the instance lock until dropped.
#[derive(Debug)]
pub struct DataDir {
    pub root: PathBuf,
    _lock: File,
}

fn data_err(dir: &Path, what: &str, e: &std::io::Error) -> StoreError {
    StoreError::DataFolder(format!("The data folder {} {what}: {e}", dir.display()))
}

/// Start order steps 1-3 of plan 6.9: create, check writable, take the lock.
pub fn open(loc: &Location) -> Result<DataDir> {
    let dir = &loc.dir;
    if !dir.is_dir() {
        if !loc.create {
            return Err(StoreError::DataFolder(format!("The data folder {} does not exist.", dir.display())));
        }
        fs::create_dir_all(dir).map_err(|e| data_err(dir, "cannot be created", &e))?;
        #[cfg(unix)]
        if loc.private {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }
    // Writable check with a probe file we create and remove ourselves.
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let probe = dir.join(format!("tmp-probe-{}-{nonce}.tmp", std::process::id()));
    let mut f = OpenOptions::new().write(true).create_new(true).open(&probe)
        .map_err(|e| data_err(dir, "is not writable", &e))?;
    let r = f.write_all(b"x");
    drop(f);
    let _ = fs::remove_file(&probe);
    r.map_err(|e| data_err(dir, "is not writable", &e))?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("instance.lock"))
        .map_err(|e| data_err(dir, "cannot hold the instance lock file", &e))?;
    match lock.try_lock() {
        Ok(()) => Ok(DataDir { root: dir.clone(), _lock: lock }),
        Err(TryLockError::WouldBlock) => Err(StoreError::InUse),
        Err(TryLockError::Error(_)) => Err(StoreError::CannotLock),
    }
}

impl DataDir {
    pub fn file(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }
}

#[cfg(test)]
include!("paths.tests.rs");
