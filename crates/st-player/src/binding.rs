#![allow(unsafe_op_in_unsafe_fn)]
//! A thin wrapper of our own over the few C entry points of the engine library the player needs, bound at run time
//! (plan 9.5): the app starts without the library and reports why.

use libloading::Library;
use std::ffi::{c_char, c_double, c_int, c_ulong, c_void, CStr, CString};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[allow(dead_code)]
pub const FORMAT_STRING: c_int = 1;
pub const FORMAT_NODE: c_int = 6;
pub const EV_NONE: c_int = 0;
pub const EV_SHUTDOWN: c_int = 1;
pub const EV_START_FILE: c_int = 6;
pub const EV_END_FILE: c_int = 7;
pub const EV_FILE_LOADED: c_int = 8;
pub const END_ERROR: c_int = 4;

#[repr(C)]
pub struct Event {
    pub id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct EndFile {
    pub reason: c_int,
    pub error: c_int,
    pub playlist_entry_id: i64,
    pub playlist_insert_id: i64,
    pub playlist_insert_num_entries: c_int,
}

#[repr(C)]
union NodeU {
    string: *mut c_char,
    flag: c_int,
    int64: i64,
    double_: c_double,
    list: *mut NodeList,
    ba: *mut c_void,
}

#[repr(C)]
pub struct Node {
    u: NodeU,
    format: c_int,
}

#[repr(C)]
struct NodeList {
    num: c_int,
    values: *mut Node,
    keys: *mut *mut c_char,
}

/// A copied node value (never holds borrowed memory).
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    None,
    Str(String),
    Flag(bool),
    Int(i64),
    Double(f64),
    Array(Vec<Value>),
    Map(Vec<(String, Value)>),
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Map(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

type Handle = *mut c_void;

/// Thread-safe handle to wake a blocked event wait; cleared under its mutex before the engine handle is destroyed.
pub struct Wakeup {
    handle: Handle,
    wakeup: unsafe extern "C" fn(Handle),
}

// Invoked only while holding the mutex that the adapter clears before destroying the handle.
unsafe impl Send for Wakeup {}

impl Wakeup {
    pub fn wake(&self) {
        if !self.handle.is_null() {
            unsafe { (self.wakeup)(self.handle) };
        }
    }
}

pub struct EngineLib {
    _lib: Library,
    handle: Handle,
    wakeup_slot: Option<Arc<Mutex<Option<Wakeup>>>>,
    create: unsafe extern "C" fn() -> Handle,
    initialize: unsafe extern "C" fn(Handle) -> c_int,
    terminate_destroy: unsafe extern "C" fn(Handle),
    set_option_string: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    set_property_string: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int,
    get_property_string: unsafe extern "C" fn(Handle, *const c_char) -> *mut c_char,
    get_property: unsafe extern "C" fn(Handle, *const c_char, c_int, *mut c_void) -> c_int,
    command: unsafe extern "C" fn(Handle, *const *const c_char) -> c_int,
    command_ret: unsafe extern "C" fn(Handle, *const *const c_char, *mut Node) -> c_int,
    wait_event: unsafe extern "C" fn(Handle, c_double) -> *mut Event,
    wakeup: unsafe extern "C" fn(Handle),
    free: unsafe extern "C" fn(*mut c_void),
    free_node_contents: unsafe extern "C" fn(*mut Node),
    error_string: unsafe extern "C" fn(c_int) -> *const c_char,
}

// The handle is only ever used from the adapter thread that owns it.
unsafe impl Send for EngineLib {}

fn candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    let names: &[&str] = if cfg!(windows) {
        &["libmpv-2.dll", "mpv-2.dll", "mpv-1.dll"]
    } else if cfg!(target_os = "macos") {
        &["libmpv.2.dylib", "libmpv.dylib"]
    } else {
        &["libmpv.so.2", "libmpv.so"]
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for n in names {
                v.push(dir.join(n)); // the bundled library next to the executable comes first
            }
        }
    }
    for n in names {
        v.push(PathBuf::from(n)); // then the system search
    }
    v
}

impl EngineLib {
    /// Load the library from `explicit` or the usual places, check its API version, create (not initialise) a handle.
    pub fn load(explicit: Option<PathBuf>) -> Result<EngineLib, String> {
        Self::load_from(match explicit {
            Some(p) => vec![p],
            None => candidates(),
        })
    }

    /// Try each place in turn. When none works the reason is, in this order: a library that loaded but is not usable,
    /// the first file that is there but would not load (a missing dependency, the wrong architecture), the last name
    /// that was not found.
    fn load_from(list: Vec<PathBuf>) -> Result<EngineLib, String> {
        let mut last = String::from("libmpv not found");
        let mut binding_error = None;
        let mut present_error = None;
        for path in list {
            match unsafe { Library::new(&path) } {
                Ok(lib) => match unsafe { Self::bind(lib) } {
                    Ok(engine) => return Ok(engine),
                    Err(e) => {
                        binding_error.get_or_insert(e);
                    }
                },
                Err(e) => {
                    // the system's own words (which file, and why) when it gave any
                    let why = std::error::Error::source(&e).map(|system| system.to_string()).filter(|text| !text.trim().is_empty()).unwrap_or_else(|| e.to_string());
                    last = why.lines().next().unwrap_or("libmpv not found").to_string();
                    if present_error.is_none() && path.is_file() {
                        present_error = Some(last.clone());
                    }
                }
            }
        }
        Err(binding_error.or(present_error).unwrap_or(last))
    }

    unsafe fn bind(lib: Library) -> Result<EngineLib, String> {
        macro_rules! sym {
            ($name:literal, $t:ty) => {
                *lib.get::<$t>(concat!($name, "\0").as_bytes()).map_err(|e| format!("libmpv is missing {}: {e}", $name))?
            };
        }
        let api_version: unsafe extern "C" fn() -> c_ulong = sym!("mpv_client_api_version", unsafe extern "C" fn() -> c_ulong);
        let v = api_version();
        if v >> 16 != 2 {
            return Err(format!("unsupported libmpv API version {}.{}", v >> 16, v & 0xffff));
        }
        let m = EngineLib {
            create: sym!("mpv_create", unsafe extern "C" fn() -> Handle),
            initialize: sym!("mpv_initialize", unsafe extern "C" fn(Handle) -> c_int),
            terminate_destroy: sym!("mpv_terminate_destroy", unsafe extern "C" fn(Handle)),
            set_option_string: sym!("mpv_set_option_string", unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int),
            set_property_string: sym!("mpv_set_property_string", unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> c_int),
            get_property_string: sym!("mpv_get_property_string", unsafe extern "C" fn(Handle, *const c_char) -> *mut c_char),
            get_property: sym!("mpv_get_property", unsafe extern "C" fn(Handle, *const c_char, c_int, *mut c_void) -> c_int),
            command: sym!("mpv_command", unsafe extern "C" fn(Handle, *const *const c_char) -> c_int),
            command_ret: sym!("mpv_command_ret", unsafe extern "C" fn(Handle, *const *const c_char, *mut Node) -> c_int),
            wait_event: sym!("mpv_wait_event", unsafe extern "C" fn(Handle, c_double) -> *mut Event),
            wakeup: sym!("mpv_wakeup", unsafe extern "C" fn(Handle)),
            free: sym!("mpv_free", unsafe extern "C" fn(*mut c_void)),
            free_node_contents: sym!("mpv_free_node_contents", unsafe extern "C" fn(*mut Node)),
            error_string: sym!("mpv_error_string", unsafe extern "C" fn(c_int) -> *const c_char),
            handle: std::ptr::null_mut(),
            wakeup_slot: None,
            _lib: lib,
        };
        let mut m = m;
        m.handle = (m.create)();
        if m.handle.is_null() {
            return Err("mpv_create failed".into());
        }
        Ok(m)
    }

    pub fn error_string(&self, code: c_int) -> String {
        unsafe {
            let p = (self.error_string)(code);
            if p.is_null() { format!("error {code}") } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
        }
    }

    fn check(&self, code: c_int) -> Result<(), String> {
        if code >= 0 { Ok(()) } else { Err(self.error_string(code)) }
    }

    /// Before `initialize`: false (not an error) when the build does not know the option.
    pub fn set_option(&self, name: &str, value: &str) -> Result<bool, String> {
        let (n, v) = (CString::new(name).map_err(|e| e.to_string())?, CString::new(value).map_err(|e| e.to_string())?);
        let code = unsafe { (self.set_option_string)(self.handle, n.as_ptr(), v.as_ptr()) };
        if code == -5 { Ok(false) } else { self.check(code).map(|_| true) }
    }

    pub fn initialize(&self) -> Result<(), String> {
        self.check(unsafe { (self.initialize)(self.handle) })
    }

    pub fn set_property(&self, name: &str, value: &str) -> Result<(), String> {
        let (n, v) = (CString::new(name).map_err(|e| e.to_string())?, CString::new(value).map_err(|e| e.to_string())?);
        self.check(unsafe { (self.set_property_string)(self.handle, n.as_ptr(), v.as_ptr()) })
    }

    /// Release the string with `mpv_free` (never mixed with the node free).
    pub fn get_string(&self, name: &str) -> Option<String> {
        let n = CString::new(name).ok()?;
        unsafe {
            let p = (self.get_property_string)(self.handle, n.as_ptr());
            if p.is_null() {
                return None;
            }
            let s = CStr::from_ptr(p).to_string_lossy().into_owned();
            (self.free)(p as *mut c_void);
            Some(s)
        }
    }

    /// A property as a copied node tree (freed with the node-contents free).
    pub fn get_node(&self, name: &str) -> Option<Value> {
        let n = CString::new(name).ok()?;
        unsafe {
            let mut node: Node = std::mem::zeroed();
            if (self.get_property)(self.handle, n.as_ptr(), FORMAT_NODE, &mut node as *mut Node as *mut c_void) < 0 {
                return None;
            }
            let v = Self::copy_node(&node, 0);
            (self.free_node_contents)(&mut node);
            Some(v)
        }
    }

    /// Read the meter filter metadata in place with zero heap allocations.
    pub fn get_vumeter_levels(&self) -> Option<[f32; 4]> {
        unsafe {
            let mut node: Node = std::mem::zeroed();
            if (self.get_property)(
                self.handle,
                c"af-metadata/vumeter".as_ptr(),
                FORMAT_NODE,
                &mut node as *mut Node as *mut c_void,
            ) < 0
            {
                return None;
            }
            let levels = Self::vumeter_levels_from_node(&node);
            (self.free_node_contents)(&mut node);
            levels
        }
    }

    unsafe fn parse_level_node(n: &Node) -> f32 {
        let f = match n.format {
            1 | 2 => {
                if n.u.string.is_null() {
                    None
                } else {
                    CStr::from_ptr(n.u.string).to_str().ok().and_then(|s| s.trim().parse::<f64>().ok())
                }
            }
            4 => Some(n.u.int64 as f64),
            5 => Some(n.u.double_),
            _ => None,
        };
        match f {
            Some(x) if x.is_finite() => x as f32,
            _ => -100.0,
        }
    }

    pub(crate) unsafe fn vumeter_levels_from_node(n: &Node) -> Option<[f32; 4]> {
        if n.format != 8 || n.u.list.is_null() {
            return None;
        }
        let l = &*n.u.list;
        let count = l.num.max(0) as usize;
        if count > 0 && (l.values.is_null() || l.keys.is_null()) {
            return None;
        }
        let (mut ch1_rms, mut ch2_rms, mut ch1_peak, mut ch2_peak, mut ov_rms, mut ov_peak) =
            (None, None, None, None, None, None);
        for i in 0..count {
            let kp = *l.keys.add(i);
            if kp.is_null() {
                continue;
            }
            let key = CStr::from_ptr(kp).to_bytes();
            let slot = match key {
                b"lavfi.astats.1.RMS_level" => &mut ch1_rms,
                b"lavfi.astats.2.RMS_level" => &mut ch2_rms,
                b"lavfi.astats.1.Peak_level" => &mut ch1_peak,
                b"lavfi.astats.2.Peak_level" => &mut ch2_peak,
                b"lavfi.astats.Overall.RMS_level" => &mut ov_rms,
                b"lavfi.astats.Overall.Peak_level" => &mut ov_peak,
                _ => continue,
            };
            if slot.is_none() {
                *slot = Some(Self::parse_level_node(&*l.values.add(i)));
            }
        }
        let has_1 = ch1_rms.is_some();
        let has_2 = ch2_rms.is_some();
        let (mut left, mut right, mut lp, mut rp) = (
            ch1_rms.unwrap_or(-100.0),
            ch2_rms.unwrap_or(-100.0),
            ch1_peak.unwrap_or(-100.0),
            ch2_peak.unwrap_or(-100.0),
        );
        if !has_1 && !has_2 {
            left = ov_rms.unwrap_or(-100.0);
            right = left;
            lp = ov_peak.unwrap_or(-100.0);
            rp = lp;
        } else if !has_2 {
            right = left;
            rp = lp;
        }
        Some([left, right, lp, rp])
    }

    unsafe fn copy_node(n: &Node, depth: usize) -> Value {
        if depth > 8 {
            return Value::None;
        }
        match n.format {
            1 | 2 => Value::Str(if n.u.string.is_null() { String::new() } else { CStr::from_ptr(n.u.string).to_string_lossy().into_owned() }),
            3 => Value::Flag(n.u.flag != 0),
            4 => Value::Int(n.u.int64),
            5 => Value::Double(n.u.double_),
            7 | 8 => {
                let list = n.u.list;
                if list.is_null() {
                    return Value::None;
                }
                let l = &*list;
                let count = l.num.max(0) as usize;
                if count == 0 {
                    return if n.format == 7 { Value::Array(Vec::new()) } else { Value::Map(Vec::new()) };
                }
                if l.values.is_null() || (n.format == 8 && l.keys.is_null()) {
                    return Value::None;
                }
                let items: Vec<Value> = (0..count).map(|i| Self::copy_node(&*l.values.add(i), depth + 1)).collect();
                if n.format == 7 {
                    Value::Array(items)
                } else {
                    Value::Map(
                        items
                            .into_iter()
                            .enumerate()
                            .map(|(i, v)| {
                                let kp = *l.keys.add(i);
                                let k = if kp.is_null() { String::new() } else { CStr::from_ptr(kp).to_string_lossy().into_owned() };
                                (k, v)
                            })
                            .collect(),
                    )
                }
            }
            _ => Value::None,
        }
    }

    pub fn command(&self, args: &[&str]) -> Result<(), String> {
        let owned: Vec<CString> = args.iter().map(|a| CString::new(*a).map_err(|e| e.to_string())).collect::<Result<_, _>>()?;
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        self.check(unsafe { (self.command)(self.handle, ptrs.as_ptr()) })
    }

    pub fn load_file(&self, url: &str) -> Result<Option<i64>, String> {
        let url = CString::new(url).map_err(|e| e.to_string())?;
        let args = [c"loadfile".as_ptr(), url.as_ptr(), c"replace".as_ptr(), std::ptr::null()];
        let mut result: Node = unsafe { std::mem::zeroed() };
        self.check(unsafe { (self.command_ret)(self.handle, args.as_ptr(), &mut result) })?;
        let copy = unsafe { Self::copy_node(&result, 0) };
        unsafe { (self.free_node_contents)(&mut result) };
        Ok(match copy.get("playlist_entry_id") {
            Some(Value::Int(id)) => Some(*id),
            _ => self.get_string("playlist/0/id").and_then(|s| s.parse().ok()),
        })
    }

    /// Wait for one event (the one waiter of this handle). Everything needed is copied before returning.
    pub fn wait(&self, timeout: f64) -> Ev {
        unsafe {
            let e = (self.wait_event)(self.handle, timeout);
            if e.is_null() {
                return Ev::None;
            }
            let ev = &*e;
            match ev.id {
                EV_NONE => Ev::None,
                EV_SHUTDOWN => Ev::Shutdown,
                EV_START_FILE if !ev.data.is_null() => Ev::StartFile(*(ev.data as *const i64)),
                EV_END_FILE if !ev.data.is_null() => {
                    let end = &*(ev.data as *const EndFile);
                    if end.playlist_insert_num_entries > 0 {
                        Ev::Playlist { entry: end.playlist_entry_id, first: end.playlist_insert_id, count: end.playlist_insert_num_entries }
                    } else if end.reason == END_ERROR {
                        Ev::EndError { code: end.error, message: self.error_string(end.error), entry: end.playlist_entry_id }
                    } else {
                        Ev::EndOther(end.playlist_entry_id)
                    }
                }
                EV_FILE_LOADED => Ev::FileLoaded,
                _ => Ev::Other,
            }
        }
    }

    /// Publish a wakeup handle into `slot` so callers can interrupt `wait`; cleared before `destroy` runs.
    pub fn bind_wakeup(&mut self, slot: Arc<Mutex<Option<Wakeup>>>) {
        if !self.handle.is_null() {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Wakeup { handle: self.handle, wakeup: self.wakeup });
            self.wakeup_slot = Some(slot);
        }
    }

    /// Destroy the handle; idempotent (clears any wakeup handle first, then nulls the engine handle).
    pub fn destroy(&mut self) {
        if let Some(slot) = self.wakeup_slot.take() {
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        if !self.handle.is_null() {
            unsafe { (self.terminate_destroy)(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

/// The handle never outlives the adapter that owns it, also when that thread unwinds: the engine's own threads are
/// ended before the library can be unloaded (the library field is dropped after this runs).
impl Drop for EngineLib {
    fn drop(&mut self) {
        self.destroy();
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Ev {
    None,
    Shutdown,
    StartFile(i64),
    Playlist { entry: i64, first: i64, count: i32 },
    EndError { code: i32, message: String, entry: i64 },
    EndOther(i64),
    /// A file, or a playlist entry, has been opened and is about to play.
    FileLoaded,
    Other,
}

#[cfg(test)]
include!("binding.tests.rs");
