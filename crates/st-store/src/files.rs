//! The JSON persistence engine (plan 6.10): load rules, atomic writes, quarantine,
//! protected files and the asynchronous writer with coalescing.

use crate::error::{Result, StoreError};
use indexmap::IndexMap;
use serde_json::{Map, Value};
use st_core::security::{valid_id, MAX_ROWS, MAX_STORE_BYTES};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

/// The schema this build writes and understands.
pub const SCHEMA: i64 = 1;

/// Keys that only the original application writes; a file without `schema` that has one is PROTECTED.
pub const ORIGINAL_ONLY_KEYS: [&str; 5] =
    ["window_geometry", "column_state", "station_favicons", "collapsed_groups", "audioaddict_allow_http"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Settings,
    Bookmarks,
    Local,
    Secrets,
}

impl Kind {
    fn lists(self) -> &'static [&'static str] {
        match self {
            Kind::Bookmarks => &["favorites", "history"],
            Kind::Local => &["stations"],
            _ => &[],
        }
    }
}

/// What a store file can give to someone who wants its contents, for example a backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// The file (or a queued write of it) is what the program holds.
    Held,
    /// There is no file yet.
    Absent,
    /// A file is there but was not loaded: what the program holds is not what it contains.
    Unreadable,
    /// The file could not be loaded at start and has been written since: it holds only what was added after that.
    Replaced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// indent 2, raw UTF-8, no trailing newline
    Pretty,
    /// one line with `", "` and `": "` separators
    Spaced,
}

/// A value that is built on first use, once: the writer thread builds it, so the caller that queued it
/// does not pay for a big document it may never need to see (a newer snapshot replaces it while queued).
struct Deferred {
    make: Box<dyn Fn() -> Value + Send + Sync>,
    cell: OnceLock<Arc<Value>>,
}

/// A document streamed directly to disk without building a `Value` DOM unless `Files::load` reads it while queued/failed.
struct Streamed {
    make_value: Box<dyn Fn() -> Value + Send + Sync>,
    write: Box<dyn Fn(&mut dyn Write, Layout) -> serde_json::Result<()> + Send + Sync>,
    cell: OnceLock<Arc<Value>>,
}

#[derive(Clone)]
enum Body {
    Ready(Arc<Value>),
    Deferred(Arc<Deferred>),
    Streamed(Arc<Streamed>),
}

impl Body {
    /// The finished value; a deferred or streamed body is built here and then remembered.
    fn value(&self) -> Arc<Value> {
        match self {
            Body::Ready(v) => v.clone(),
            Body::Deferred(d) => d.cell.get_or_init(|| Arc::new((d.make)())).clone(),
            Body::Streamed(s) => s.cell.get_or_init(|| Arc::new((s.make_value)())).clone(),
        }
    }
}

struct Snapshot {
    seq: u64,
    body: Body,
    layout: Layout,
    limit: u64,
}

#[derive(Default)]
struct Inner {
    pending: IndexMap<String, Snapshot>,
    inflight: HashMap<String, (u64, Body)>,
    failed: HashMap<String, Snapshot>,
    errors: Vec<String>,
    protected: HashSet<String>,
    invalid: HashSet<String>,
    /// Files that are on disk but could not be loaded, until a write replaces them.
    unread: HashSet<String>,
    /// Every file that could not be loaded in this run, written again or not.
    damaged: HashSet<String>,
    seq: u64,
    async_on: bool,
    started: bool,
    active: bool,
    stop: bool,
}

struct Shared {
    root: PathBuf,
    inner: Mutex<Inner>,
    cv: Condvar,
}

/// The file engine for one data folder.
#[derive(Clone)]
pub struct Files {
    shared: Arc<Shared>,
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Half-written temps older than this are removed at start. A file still being written is younger.
const STALE_TEMP_SECONDS: u64 = 600;

fn tmp_name() -> String {
    let ns = SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("tmp{}_{}_{}.tmp", std::process::id(), TMP_COUNTER.fetch_add(1, Ordering::Relaxed), ns)
}

/// `tmp{pid}_{n}_{ns}.tmp`: the only name `tmp_name` writes. Anything else is left alone.
fn is_own_temp_name(name: &str) -> bool {
    let Some(body) = name.strip_prefix("tmp").and_then(|s| s.strip_suffix(".tmp")) else { return false };
    let mut parts = body.split('_');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(a), Some(b), Some(c), None) => [a, b, c].iter().all(|s| !s.is_empty() && s.bytes().all(|d| d.is_ascii_digit())),
        _ => false,
    }
}

/// Remove this program's abandoned temp files in `dir`. A missing folder, a symlink and a young file are left as they are.
fn sweep_stale_temps(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let Some(cutoff) = SystemTime::now().checked_sub(Duration::from_secs(STALE_TEMP_SECONDS)) else { return };
    for ent in rd.flatten() {
        let fname = ent.file_name();
        let Some(name) = fname.to_str() else { continue };
        if !is_own_temp_name(name) {
            continue;
        }
        let path = ent.path();
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if !meta.file_type().is_file() {
            continue;
        }
        if meta.modified().is_ok_and(|t| t < cutoff) {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Encode a value in the given layout. `serde_json` cannot hold NaN or infinity.
pub fn encode(value: &Value, layout: Layout) -> String {
    match layout {
        Layout::Pretty => serde_json::to_string_pretty(value).unwrap_or_default(),
        Layout::Spaced => {
            let mut out = Vec::new();
            if write_spaced(&mut out, value).is_err() {
                return String::new();
            }
            String::from_utf8(out).unwrap_or_default()
        }
    }
}

pub(crate) fn write_json(w: impl Write, value: &impl serde::Serialize, layout: Layout) -> serde_json::Result<()> {
    match layout {
        Layout::Pretty => serde_json::to_writer_pretty(w, value),
        Layout::Spaced => write_spaced(w, value),
    }
}

pub(crate) fn write_spaced(w: impl Write, value: &impl serde::Serialize) -> serde_json::Result<()> {
    use serde_json::ser::{Formatter, Serializer};
    struct Spaced;
    impl Formatter for Spaced {
        fn begin_array_value<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> std::io::Result<()> {
            if first { Ok(()) } else { w.write_all(b", ") }
        }
        fn begin_object_key<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> std::io::Result<()> {
            if first { Ok(()) } else { w.write_all(b", ") }
        }
        fn begin_object_value<W: ?Sized + Write>(&mut self, w: &mut W) -> std::io::Result<()> {
            w.write_all(b": ")
        }
    }
    value.serialize(&mut Serializer::with_formatter(w, Spaced))
}

/// `path` with `.ext` added to its name, whatever bytes the name holds (a round trip through text would change a
/// name that is not valid Unicode, and with it the folder or file that is written).
pub fn append_extension(path: PathBuf, ext: &str) -> PathBuf {
    let mut name = path.into_os_string();
    name.push(".");
    name.push(ext);
    name.into()
}

fn open_private(path: &Path) -> std::io::Result<fs::File> {
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

/// Write `bytes` next to `target` and rename it over the target. `sync` waits until the bytes are on disk.
/// A list that can be fetched again passes false. `gate` runs just before the rename (the caller's
/// lock-protected checks). A leftover temp file is always removed.
pub fn atomic_write(target: &Path, bytes: &[u8], sync: bool, gate: &mut dyn FnMut() -> Result<()>) -> Result<()> {
    atomic_write_with(target, sync, |f| Ok(f.write_all(bytes)?), gate)
}

pub fn atomic_write_with(
    target: &Path,
    sync: bool,
    write: impl FnOnce(&mut fs::File) -> Result<()>,
    gate: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    replace_file(target, open_private, sync, write, gate)
}

/// Atomic like `atomic_write`, for a file the user saves to hand to others (a theme): it is not made private. A file
/// that is replaced keeps its permissions; a new one gets the usual ones.
pub fn atomic_export(target: &Path, bytes: &[u8]) -> Result<()> {
    let write = |f: &mut fs::File| -> Result<()> {
        #[cfg(unix)]
        if let Ok(old) = fs::metadata(target) {
            f.set_permissions(old.permissions())?;
        }
        Ok(f.write_all(bytes)?)
    };
    replace_file(target, |p| OpenOptions::new().write(true).create_new(true).open(p), true, write, &mut || Ok(()))
}

#[cfg(windows)]
const WIN_RETRY_MS: [u64; 5] = [10, 20, 40, 80, 120];

#[cfg(windows)]
fn is_transient_win_err(e: &std::io::Error) -> bool {
    // ERROR_ACCESS_DENIED (5), ERROR_SHARING_VIOLATION (32), ERROR_LOCK_VIOLATION (33)
    matches!(e.raw_os_error(), Some(5 | 32 | 33))
}

#[cfg(windows)]
fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    for delay in WIN_RETRY_MS {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if is_transient_win_err(&e) => std::thread::sleep(Duration::from_millis(delay)),
            Err(e) => return Err(e),
        }
    }
    fs::rename(from, to)
}

fn read_file_bytes(path: &Path) -> std::io::Result<Vec<u8>> {
    #[cfg(windows)]
    {
        for delay in WIN_RETRY_MS {
            match fs::read(path) {
                Ok(bytes) => return Ok(bytes),
                Err(e) if is_transient_win_err(&e) => std::thread::sleep(Duration::from_millis(delay)),
                Err(e) => return Err(e),
            }
        }
        fs::read(path)
    }
    #[cfg(not(windows))]
    {
        fs::read(path)
    }
}

struct LimitedWriter<W> {
    inner: W,
    remaining: u64,
    exceeded: bool,
}

impl<W: Write> Write for LimitedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() as u64 > self.remaining {
            self.exceeded = true;
            return Err(std::io::Error::other("JSON file exceeds the supported size limit"));
        }
        let n = self.inner.write(bytes)?;
        self.remaining -= n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn replace_file(
    target: &Path,
    open: impl FnOnce(&Path) -> std::io::Result<fs::File>,
    sync: bool,
    write: impl FnOnce(&mut fs::File) -> Result<()>,
    gate: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let dir = target.parent().ok_or_else(|| StoreError::msg("Invalid data file name"))?;
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    fs::create_dir_all(dir)?;
    let tmp = dir.join(tmp_name());
    let mut f = open(&tmp)?;
    let result = (|| -> Result<()> {
        let written = write(&mut f).and_then(|()| {
            f.flush()?;
            if sync {
                f.sync_all()?;
            }
            Ok(())
        });
        drop(f);
        written?;
        gate()?;
        #[cfg(windows)]
        rename_with_retry(&tmp, target)?;
        #[cfg(not(windows))]
        fs::rename(&tmp, target)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

const PROTECTED_REFUSAL: &str = "Refusing to overwrite an unreadable preserved data file";

fn file_name(name: &str) -> String {
    format!("{name}.json")
}

impl Files {
    pub fn new(root: &Path) -> Files {
        sweep_stale_temps(root);
        sweep_stale_temps(&root.join("cache"));
        Files { shared: Arc::new(Shared { root: root.to_path_buf(), inner: Mutex::new(Inner::default()), cv: Condvar::new() }) }
    }

    pub fn root(&self) -> &Path {
        &self.shared.root
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.shared.root.join(file_name(name))
    }

    /// Switch to asynchronous writes (app start, and when the Options dialog opens).
    pub fn enable_async(&self) {
        self.shared.inner.lock().unwrap().async_on = true;
    }

    pub fn is_protected(&self, name: &str) -> bool {
        self.shared.inner.lock().unwrap().protected.contains(name)
    }

    pub fn protect(&self, name: &str) {
        self.shared.inner.lock().unwrap().protected.insert(name.to_string());
    }

    pub fn standing(&self, name: &str) -> Standing {
        let g = self.shared.inner.lock().unwrap();
        if g.protected.contains(name) || g.unread.contains(name) {
            return Standing::Unreadable;
        }
        if g.damaged.contains(name) {
            return Standing::Replaced;
        }
        let queued = g.pending.contains_key(name) || g.inflight.contains_key(name) || g.failed.contains_key(name);
        drop(g);
        if queued || fs::symlink_metadata(self.path(name)).is_ok() { Standing::Held } else { Standing::Absent }
    }

    fn mark_unread(&self, name: &str) {
        let mut g = self.shared.inner.lock().unwrap();
        g.unread.insert(name.to_string());
        g.damaged.insert(name.to_string());
    }

    /// Load per plan 6.10. Returns the root object, or `None` (and the reason in `errors`).
    pub fn load(&self, name: &str, kind: Kind, errors: &mut Vec<String>) -> Option<Map<String, Value>> {
        let queued = {
            let g = self.shared.inner.lock().unwrap();
            if g.protected.contains(name) {
                return None;
            }
            g.pending
                .get(name)
                .map(|s| s.body.clone())
                .or_else(|| g.inflight.get(name).map(|(_, b)| b.clone()))
                .or_else(|| g.failed.get(name).map(|s| s.body.clone()))
        };
        if let Some(body) = queued {
            // built outside the lock: a deferred snapshot may still have to be turned into a value (once)
            return body.value().as_object().cloned();
        }
        let path = self.path(name);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    self.mark_unread(name);
                    self.protect(name);
                    errors.push(format!(
                        "{name}.json could not be inspected ({e}); the original file was preserved and not loaded."
                    ));
                }
                return None;
            }
        };
        if meta.file_type().is_symlink() {
            self.mark_unread(name);
            self.protect(name);
            errors.push(format!("{name}.json is a symbolic link; it was preserved and not loaded."));
            return None;
        }
        if meta.len() > MAX_STORE_BYTES {
            self.protect(name);
            errors.push(format!(
                "{name}.json exceeds the supported {MAX_STORE_BYTES}-byte store limit; the original file was preserved and not loaded."
            ));
            return None;
        }
        let bytes = match read_file_bytes(&path) {
            Ok(bytes) => bytes,
            Err(e) => {
                self.mark_unread(name);
                if meta.file_type().is_file() {
                    self.protect(name);
                    errors.push(format!(
                        "{name}.json could not be read ({e}); the original file was preserved and not loaded."
                    ));
                }
                return None;
            }
        };
        let parsed: std::result::Result<Value, _> = serde_json::from_slice(&bytes);
        let obj = match parsed {
            Ok(Value::Object(m)) => m,
            _ => {
                self.mark_invalid(name);
                return None;
            }
        };
        match obj.get("schema") {
            None => {
                if original_file(kind, &obj) {
                    self.protect(name);
                    errors.push(format!("{name}.json is an original-app file; it was preserved and not loaded. {}", migration_steps(kind)));
                    return None;
                }
            }
            Some(Value::Number(n)) if n.is_i64() && n.as_i64().unwrap() >= 1 => {
                let s = n.as_i64().unwrap();
                if s > SCHEMA {
                    self.protect(name);
                    errors.push(format!(
                        "{name}.json uses schema {s}, which is newer than this version understands ({SCHEMA}); the original file was preserved and not loaded."
                    ));
                    return None;
                }
            }
            Some(_) => {
                self.mark_invalid(name);
                return None;
            }
        }
        for key in kind.lists() {
            match obj.get(*key) {
                None => {}
                Some(Value::Array(a)) => {
                    if a.len() > MAX_ROWS {
                        self.protect(name);
                        errors.push(format!(
                            "{name}.json contains more than 100,000 rows in a saved list; the original file was preserved and not loaded."
                        ));
                        return None;
                    }
                }
                Some(_) => {
                    self.protect(name);
                    errors.push(format!(
                        "{name}.json has an invalid saved-list format; the original file was preserved and not loaded."
                    ));
                    return None;
                }
            }
        }
        Some(obj)
    }

    fn mark_invalid(&self, name: &str) {
        self.shared.inner.lock().unwrap().invalid.insert(name.to_string());
        self.mark_unread(name);
    }

    /// Queue (async mode) or write (sync mode) a value. Always errors on a bad name.
    pub fn save(&self, name: &str, value: Value, layout: Layout, limit: u64) -> Result<()> {
        self.save_body(name, Body::Ready(Arc::new(value)), layout, limit)
    }

    /// Like `save`, but the value is built by `make` where it is written (the writer thread in async mode,
    /// here in sync mode), not by the caller. `make` must be a pure function of data it owns.
    pub fn save_deferred(&self, name: &str, make: impl Fn() -> Value + Send + Sync + 'static, layout: Layout, limit: u64) -> Result<()> {
        let body = Body::Deferred(Arc::new(Deferred { make: Box::new(make), cell: OnceLock::new() }));
        self.save_body(name, body, layout, limit)
    }

    /// Like `save_deferred`, but writes directly to the output stream without materialising a `Value` DOM.
    /// `make_value` is called only if `load` reads a queued or failed snapshot before it lands on disk.
    pub(crate) fn save_streamed(
        &self,
        name: &str,
        make_value: impl Fn() -> Value + Send + Sync + 'static,
        write: impl Fn(&mut dyn Write, Layout) -> serde_json::Result<()> + Send + Sync + 'static,
        layout: Layout,
        limit: u64,
    ) -> Result<()> {
        let body = Body::Streamed(Arc::new(Streamed {
            make_value: Box::new(make_value),
            write: Box::new(write),
            cell: OnceLock::new(),
        }));
        self.save_body(name, body, layout, limit)
    }

    fn save_body(&self, name: &str, body: Body, layout: Layout, limit: u64) -> Result<()> {
        if !valid_id(name) {
            return Err(StoreError::msg("Invalid data file name"));
        }
        let mut g = self.shared.inner.lock().unwrap();
        if g.stop {
            return Err(StoreError::msg("The profile writer has closed"));
        }
        if g.async_on && g.protected.contains(name) {
            // never queued: a preserved file can never be written, so a retry would hold up Quit for ever
            let e = StoreError::msg(PROTECTED_REFUSAL);
            g.errors.push(format!("{name}.json save failed: {e}"));
            return Err(e);
        }
        g.seq += 1;
        let snap = Snapshot { seq: g.seq, body, layout, limit };
        if g.async_on {
            if !g.started {
                let me = self.clone();
                std::thread::Builder::new()
                    .name("store-writer".into())
                    .spawn(move || me.writer_loop())
                    .map_err(|e| StoreError::msg(format!("OSError: {e}")))?;
                // only once the thread exists: after a failed start the next save tries again instead of queueing for nobody
                g.started = true;
            }
            // Every save is a complete snapshot. A newer admitted save supersedes a failed one.
            g.failed.remove(name);
            g.pending.shift_remove(name);
            g.pending.insert(name.to_string(), snap);
            self.shared.cv.notify_all();
            return Ok(());
        }
        drop(g);
        match self.write_one(name, &snap) {
            Ok(()) => Ok(()),
            Err(e) => {
                self.shared.inner.lock().unwrap().errors.push(format!("{name}.json save failed: {e}"));
                Err(e)
            }
        }
    }

    fn write_one(&self, name: &str, snap: &Snapshot) -> Result<()> {
        if self.is_protected(name) {
            return Err(StoreError::msg(PROTECTED_REFUSAL));
        }
        // Build Ready/Deferred bodies before opening a temp file so a deferred closure cannot hold one open.
        let ready = match &snap.body {
            Body::Ready(v) => Some(v.clone()),
            Body::Deferred(d) => Some(d.cell.get_or_init(|| Arc::new((d.make)())).clone()),
            Body::Streamed(_) => None,
        };
        let target = self.path(name);
        let shared = self.shared.clone();
        let nm = name.to_string();
        let limit = snap.limit;
        let layout = snap.layout;
        atomic_write_with(
            &target,
            true,
            |file| {
                let mut out = LimitedWriter { inner: BufWriter::new(file), remaining: limit, exceeded: false };
                let res = match (&ready, &snap.body) {
                    (Some(v), _) => write_json(&mut out, v.as_ref(), layout),
                    (None, Body::Streamed(s)) => (s.write)(&mut out, layout),
                    _ => unreachable!(),
                };
                if out.exceeded {
                    return Err(StoreError::msg(format!("JSON file exceeds the supported {limit}-byte limit")));
                }
                res.map_err(|e| StoreError::msg(e.to_string()))?;
                out.flush()?;
                Ok(())
            },
            &mut || {
                let mut g = shared.inner.lock().unwrap();
                if let Ok(m) = fs::symlink_metadata(&target) {
                    if m.file_type().is_symlink() {
                        return Err(StoreError::msg("Refusing to overwrite a symlinked data file"));
                    }
                }
                if g.protected.contains(&nm) {
                    return Err(StoreError::msg(PROTECTED_REFUSAL));
                }
                if g.invalid.contains(&nm) && target.exists() {
                    let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
                    let q = target.with_file_name(format!("{nm}.invalid-{ns}.json"));
                    fs::rename(&target, &q)?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = fs::set_permissions(&q, fs::Permissions::from_mode(0o600));
                    }
                    g.invalid.remove(&nm);
                }
                Ok(())
            },
        )?;
        // the file now holds what the program holds
        self.shared.inner.lock().unwrap().unread.remove(name);
        Ok(())
    }

    fn writer_loop(&self) {
        loop {
            let (name, snap) = {
                let mut g = self.shared.inner.lock().unwrap();
                while g.pending.is_empty() && !g.stop {
                    g = self.shared.cv.wait(g).unwrap();
                }
                if g.pending.is_empty() && g.stop {
                    return;
                }
                let (name, snap) = g.pending.shift_remove_index(0).unwrap();
                g.active = true;
                g.inflight.insert(name.clone(), (snap.seq, snap.body.clone()));
                (name, snap)
            };
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.write_one(&name, &snap)))
                .unwrap_or_else(|_| Err(StoreError::msg("panic: writer")));
            let mut g = self.shared.inner.lock().unwrap();
            g.active = false;
            if g.inflight.get(&name).is_some_and(|(s, _)| *s == snap.seq) {
                g.inflight.remove(&name);
            }
            match res {
                Ok(()) => {
                    g.failed.remove(&name);
                }
                Err(e) => {
                    let mut msg = format!("{name}.json save failed: {e}");
                    msg.truncate(msg.char_indices().nth(2048).map_or(msg.len(), |(i, _)| i));
                    g.errors.push(msg);
                    // a file that became protected after this was queued can never be written: no retry
                    if !g.pending.contains_key(&name) && !g.protected.contains(&name) {
                        g.failed.insert(name, snap);
                    }
                }
            }
            self.shared.cv.notify_all();
        }
    }

    /// Add to the save errors a failure of a write this engine did not make itself (a station list cache).
    pub fn record_error(&self, message: String) {
        self.shared.inner.lock().unwrap().errors.push(message);
    }

    /// Take the accumulated save errors (the 1 s status poll shows them).
    pub fn drain_errors(&self) -> Vec<String> {
        std::mem::take(&mut self.shared.inner.lock().unwrap().errors)
    }

    /// A retained failed snapshot, even after a status observer has read its diagnostic.
    pub fn has_failed_write(&self, name: &str) -> bool {
        self.shared.inner.lock().unwrap().failed.contains_key(name)
    }

    /// Re-queue failed snapshots (never protected files); the first close attempt calls this.
    pub fn retry_failed(&self) {
        let mut g = self.shared.inner.lock().unwrap();
        let names: Vec<String> = g.failed.keys().filter(|n| !g.protected.contains(*n)).cloned().collect();
        for n in names {
            if let Some(s) = g.failed.remove(&n) {
                if !g.pending.contains_key(&n) && !g.inflight.contains_key(&n) {
                    g.pending.insert(n, s);
                }
            }
        }
        self.shared.cv.notify_all();
    }

    /// Whether the last save of `name` is on disk: nothing queued, nothing being written, nothing failed.
    pub fn is_written(&self, name: &str) -> bool {
        let g = self.shared.inner.lock().unwrap();
        !g.protected.contains(name) && !g.pending.contains_key(name) && !g.inflight.contains_key(name) && !g.failed.contains_key(name)
    }

    /// True when writes are pending, active or a failed snapshot remains.
    pub fn unsaved(&self) -> bool {
        let g = self.shared.inner.lock().unwrap();
        !g.pending.is_empty() || g.active || !g.failed.is_empty()
    }

    /// Wait up to `timeout` for the writer to drain; false if work remains or a snapshot failed.
    pub fn flush(&self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        let mut g = self.shared.inner.lock().unwrap();
        loop {
            if g.pending.is_empty() && !g.active {
                return g.failed.is_empty();
            }
            let now = Instant::now();
            if now >= end {
                return false;
            }
            g = self.shared.cv.wait_timeout(g, end - now).unwrap().0;
        }
    }

    /// Stop the writer thread after it drains (idempotent).
    pub fn shutdown(&self) {
        let mut g = self.shared.inner.lock().unwrap();
        g.stop = true;
        self.shared.cv.notify_all();
    }
}

/// What gets the user past a preserved original-app file. Nothing can be saved or imported into it while it is in the
/// data folder, so moving it out comes first.
fn migration_steps(kind: Kind) -> &'static str {
    match kind {
        Kind::Bookmarks | Kind::Local => "To migrate: close the program, move or rename that file in the data folder, start again, then use Import (backup or CSV).",
        Kind::Settings => "No setting can be saved while it is there: close the program, move or rename that file in the data folder and start again; Import of a backup brings settings over.",
        Kind::Secrets => "Close the program, move or rename that file in the data folder, start again and type the listen key in Options.",
    }
}

fn original_file(kind: Kind, obj: &Map<String, Value>) -> bool {
    match kind {
        Kind::Bookmarks => obj.contains_key("favourite"),
        Kind::Secrets => {
            obj.contains_key("keyring_keys") || obj.get("id").and_then(Value::as_str).is_some_and(|s| s.chars().count() == 32)
        }
        Kind::Settings | Kind::Local => ORIGINAL_ONLY_KEYS.iter().any(|k| obj.contains_key(*k)),
    }
}

/// An object with `schema` first, then the given entries.
pub fn with_schema(entries: Vec<(&str, Value)>) -> Value {
    let mut m = Map::new();
    m.insert("schema".into(), Value::Number(SCHEMA.into()));
    for (k, v) in entries {
        m.insert(k.to_string(), v);
    }
    Value::Object(m)
}

#[cfg(test)]
include!("files.tests.rs");
