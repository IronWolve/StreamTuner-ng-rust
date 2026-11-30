//! Now-playing presence on the user's chat profile (plan 4.17, R8 §6): a worker thread that speaks the local IPC protocol, a capacity-one queue
//! where the newest item wins, and the 30 s throttle the window applies between writes.

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The public application id (not a credential).
pub const APP_ID: &str = "1511972697310105722";
pub const MIN_INTERVAL: Duration = Duration::from_secs(30);
#[cfg_attr(not(any(unix, windows)), allow(dead_code))]
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// A connected IPC channel.
pub trait Channel: Read + Write + Send {}
impl<T: Read + Write + Send> Channel for T {}

pub type Connector = Box<dyn Fn() -> std::io::Result<Box<dyn Channel>> + Send + Sync>;

/// The service accepts 2 to 128 characters; anything shorter is left out of the payload.
pub fn fit(value: &str) -> Option<String> {
    let t = value.trim();
    (t.chars().count() >= 2).then(|| t.chars().take(128).collect())
}

fn frame(op: u32, body: &Value) -> Vec<u8> {
    let text = body.to_string();
    let mut out = Vec::with_capacity(8 + text.len());
    out.extend_from_slice(&op.to_le_bytes());
    out.extend_from_slice(&(text.len() as u32).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
    out
}

fn read_frame(ch: &mut dyn Channel) -> std::io::Result<(u32, Value)> {
    let mut head = [0u8; 8];
    ch.read_exact(&mut head)?;
    let (op, len) = (u32::from_le_bytes([head[0], head[1], head[2], head[3]]), u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize);
    if len > 1 << 20 {
        return Err(std::io::Error::other("oversized reply"));
    }
    let mut body = vec![0u8; len];
    ch.read_exact(&mut body)?;
    Ok((op, serde_json::from_slice(&body).unwrap_or(Value::Null)))
}

fn nonce() -> String {
    format!("{:.20}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()))
}

#[derive(Debug, Clone, PartialEq)]
enum Item {
    Update { details: Option<String>, state: Option<String>, reset: bool },
    Clear,
    Close,
}

struct QueueState {
    item: Option<Item>,
    closed: bool,
}

struct Queue {
    state: Mutex<QueueState>,
    cv: Condvar,
}

/// The connection side. `update`, `clear` and `close` never block the caller.
pub struct Presence {
    client_id: String,
    connector: Arc<Connector>,
    queue: Arc<Queue>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Presence {
    pub fn new(client_id: &str, connector: Connector) -> Presence {
        Presence {
            client_id: client_id.trim().to_string(),
            connector: Arc::new(connector),
            queue: Arc::new(Queue { state: Mutex::new(QueueState { item: None, closed: false }), cv: Condvar::new() }),
            thread: Mutex::new(None),
        }
    }

    fn submit(&self, item: Item) {
        if self.client_id.is_empty() {
            return;
        }
        let mut t = self.thread.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut q = self.queue.state.lock().unwrap_or_else(|e| e.into_inner());
            if q.closed {
                return;
            }
            q.item = Some(item);
            self.queue.cv.notify_one();
        }
        if t.is_none() {
            let (q, c, id) = (self.queue.clone(), self.connector.clone(), self.client_id.clone());
            *t = std::thread::Builder::new().name("presence".into()).spawn(move || run(q, c, id)).ok();
        }
    }

    pub fn update(&self, details: &str, state: &str, reset_elapsed: bool) {
        self.submit(Item::Update { details: fit(details), state: fit(state), reset: reset_elapsed });
    }

    pub fn clear(&self) {
        self.submit(Item::Clear);
    }

    pub fn close(&self) {
        let t = self.thread.lock().unwrap_or_else(|e| e.into_inner());
        let mut q = self.queue.state.lock().unwrap_or_else(|e| e.into_inner());
        if q.closed {
            return;
        }
        q.closed = true;
        if t.is_some() {
            q.item = Some(Item::Close);
            self.queue.cv.notify_one();
        }
    }
}

impl Drop for Presence {
    fn drop(&mut self) {
        self.close();
    }
}

struct Live {
    ch: Box<dyn Channel>,
}

fn connect(connector: &Connector, client_id: &str) -> std::io::Result<Live> {
    let mut ch = connector()?;
    ch.write_all(&frame(0, &json!({"v": 1, "client_id": client_id})))?;
    let (op, reply) = read_frame(&mut *ch)?;
    if op == 2 || reply.get("code").is_some() {
        return Err(std::io::Error::other("Invalid Client ID"));
    }
    Ok(Live { ch })
}

fn send(live: &mut Live, args: Value) -> std::io::Result<()> {
    live.ch.write_all(&frame(1, &json!({"cmd": "SET_ACTIVITY", "args": args, "nonce": nonce()})))?;
    for _ in 0..8 {
        let (op, reply) = read_frame(&mut *live.ch)?;
        match op {
            1 => {
                if reply.get("evt").and_then(Value::as_str) == Some("ERROR") {
                    return Err(std::io::Error::other("presence rejected"));
                }
                return Ok(());
            }
            2 => return Err(std::io::Error::new(std::io::ErrorKind::ConnectionReset, "presence closed by peer")),
            3 => live.ch.write_all(&frame(4, &reply))?,
            _ => return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "unexpected presence opcode")),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "too many presence control frames"))
}

fn run(queue: Arc<Queue>, connector: Arc<Connector>, client_id: String) {
    let pid = std::process::id();
    let (mut live, mut started, mut last): (Option<Live>, Option<u64>, Option<(Option<String>, Option<String>, u64)>) = (None, None, None);
    loop {
        let item = {
            let mut g = queue.state.lock().unwrap_or_else(|e| e.into_inner());
            while g.item.is_none() {
                g = queue.cv.wait(g).unwrap_or_else(|e| e.into_inner());
            }
            g.item.take().unwrap()
        };
        let closing = item == Item::Close;
        let result: std::io::Result<bool> = (|| {
            match item {
                Item::Clear | Item::Close => {
                    (started, last) = (None, None);
                    if let Some(l) = live.as_mut() {
                        send(l, json!({"pid": pid}))?;
                    }
                    Ok(item == Item::Close)
                }
                Item::Update { details, state, reset } => {
                    if live.is_none() {
                        live = Some(connect(&connector, &client_id)?);
                    }
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                    if reset || started.is_none() {
                        started = Some(now);
                    }
                    let payload = (details.clone(), state.clone(), started.unwrap_or(now));
                    if last.as_ref() != Some(&payload) {
                        let mut activity = serde_json::Map::new();
                        activity.insert("type".into(), json!(0));
                        activity.insert("status_display_type".into(), json!(0));
                        if let Some(d) = &details {
                            activity.insert("details".into(), json!(d));
                        }
                        if let Some(s) = &state {
                            activity.insert("state".into(), json!(s));
                        }
                        activity.insert("timestamps".into(), json!({"start": payload.2}));
                        activity.insert("instance".into(), json!(true));
                        if let Some(l) = live.as_mut() {
                            send(l, json!({"pid": pid, "activity": Value::Object(activity)}))?;
                        }
                        last = Some(payload);
                    }
                    Ok(false)
                }
            }
        })();
        match result {
            Ok(true) => {
                if let Some(mut l) = live.take() {
                    let _ = l.ch.write_all(&frame(2, &json!({"v": 1, "client_id": client_id})));
                }
                return;
            }
            Ok(false) => {}
            // any failure tears the connection down; the next item reconnects (no retry of the failed one)
            Err(_) => {
                (live, last) = (None, None);
                // the clear before a Close is best effort: nobody sends another item after it, so the worker ends anyway
                if closing {
                    return;
                }
            }
        }
    }
}

/// What the window asks of the presence.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Update { details: String, state: String, reset: bool },
    Clear,
}

/// The window side: the latest action waits for the 30 s window; a clear goes out at once.
pub struct Throttle {
    pending: Option<Action>,
    last_write: Option<Instant>,
}

impl Throttle {
    pub fn new() -> Throttle {
        Throttle { pending: None, last_write: None }
    }

    /// Queue an action; returns what to write now (a clear, or an update when the window has passed).
    pub fn queue(&mut self, mut action: Action, now: Instant) -> Option<Action> {
        if action == Action::Clear {
            self.pending = None;
            return Some(Action::Clear);
        }
        if let (Some(Action::Update { reset: true, .. }), Action::Update { reset, .. }) = (&self.pending, &mut action) {
            *reset = true;
        }
        self.pending = Some(action);
        self.due(now)
    }

    /// The pending update, if the window since the last write has passed.
    pub fn due(&mut self, now: Instant) -> Option<Action> {
        let ok = self.last_write.is_none_or(|t| now.duration_since(t) >= MIN_INTERVAL);
        if ok && self.pending.is_some() {
            self.last_write = Some(now);
            return self.pending.take();
        }
        None
    }

    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn drop_pending(&mut self) {
        self.pending = None;
    }
}

impl Default for Throttle {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
mod pipe;
#[cfg(any(windows, test))]
mod timed;

#[cfg(any(unix, test))]
fn unix_ipc_base(xdg_runtime_dir: Option<std::ffi::OsString>, tmpdir: Option<std::ffi::OsString>) -> std::path::PathBuf {
    xdg_runtime_dir
        .filter(|v| !v.is_empty())
        .or_else(|| tmpdir.filter(|v| !v.is_empty()))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"))
}

/// The platform's IPC: a Unix socket in the runtime folder, or a named pipe on Windows.
pub fn system_connector() -> Connector {
    Box::new(|| {
        #[cfg(unix)]
        {
            use std::os::unix::net::UnixStream;
            let base = unix_ipc_base(std::env::var_os("XDG_RUNTIME_DIR"), std::env::var_os("TMPDIR"));
            for sub in [".", "snap.discord", "app/com.discordapp.Discord", "app/com.discordapp.DiscordCanary"] {
                for i in 0..10 {
                    let path = base.join(sub).join(format!("discord-ipc-{i}"));
                    if let Ok(s) = UnixStream::connect(&path) {
                        let _ = s.set_read_timeout(Some(REPLY_TIMEOUT));
                        let _ = s.set_write_timeout(Some(REPLY_TIMEOUT));
                        return Ok(Box::new(s) as Box<dyn Channel>);
                    }
                }
            }
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, "Discord is not running"))
        }
        #[cfg(windows)]
        {
            for i in 0..10 {
                if let Ok(f) = pipe::open(&format!(r"\\.\pipe\discord-ipc-{i}"), REPLY_TIMEOUT) {
                    return Ok(Box::new(f) as Box<dyn Channel>);
                }
            }
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, "Discord is not running"))
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "no IPC on this platform"))
        }
    })
}

#[cfg(test)]
include!("presence.tests.rs");
