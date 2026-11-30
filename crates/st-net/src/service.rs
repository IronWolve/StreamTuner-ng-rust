//! `HttpService`: blocking HTTP with manual redirects, size caps and cancellation.

use crate::gate::{GateResolver, GATE_MESSAGE};
use serde_json::Value;
use st_core::security::{redact_url, valid_url};
use st_core::urlparse::{quote_plus, urlsplit};
use std::collections::VecDeque;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ureq::unversioned::transport::DefaultConnector;

/// The browser-style user agent some directories insist on.
/// The `User-Agent` of everything that opens a live stream: the audio engine and the probes of a stream's ICY headers. A
/// stream server of one common kind answers a browser agent on its root address with a web page, so streams use a player agent.
pub const STREAM_UA: &str = "libmpv";

/// The `User-Agent` of every basic list pull (directory and API requests, icon downloads) and of the audio engine: a generic desktop browser, the same on every platform (owner decision, 2026-11-08).
pub const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:140.0) Gecko/20100101 Firefox/140.0";
pub const MAX_REDIRECTS: usize = 5;
pub const MAX_TEXT: u64 = 4 << 20;
pub const MAX_BYTES: u64 = 32 << 20;
const MAX_SESSIONS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}

/// Cooperative cancellation shared with the caller (checked between hops and body chunks).
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> CancelToken {
        CancelToken::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Errors, with the original's wording in `Display`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    /// `RequestException: <Kind> fetching <redacted url>`
    Request(String),
    /// `ValueError: ...` (URL, redirect and size policy)
    Value(String),
    /// `OSError: ...` (the public-address gate)
    Os(String),
    TooManyRedirects,
    Cancelled,
    Deadline,
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetError::Request(m) => write!(f, "RequestException: {m}"),
            NetError::Value(m) => write!(f, "ValueError: {m}"),
            NetError::Os(m) => write!(f, "OSError: {m}"),
            NetError::TooManyRedirects => f.write_str("TooManyRedirects: Too many redirects"),
            NetError::Cancelled => f.write_str("request cancelled"),
            NetError::Deadline => f.write_str("timed out"),
        }
    }
}

impl std::error::Error for NetError {}

/// Decides, as the body arrives, that enough of it has been read: given the response headers and the body so far, true
/// ends the read quietly (a live stream never ends by itself).
#[derive(Clone)]
pub struct StopWhen(pub Arc<dyn Fn(&[(String, String)], &[u8]) -> bool + Send + Sync>);

impl std::fmt::Debug for StopWhen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StopWhen")
    }
}

#[derive(Debug, Clone)]
pub struct RequestOptions {
    pub method: Method,
    pub headers: Vec<(String, String)>,
    pub params: Vec<(String, String)>,
    pub form: Option<Vec<(String, String)>>,
    pub json: Option<Value>,
    pub timeout: Duration,
    pub max_bytes: u64,
    pub follow_redirects: bool,
    /// Read only the status and headers and close (stream probes); a 4xx/5xx is not an error here.
    pub header_only: bool,
    /// Read the body only until this says there is enough (stream metadata); the result is not an error.
    pub stop_when: Option<StopWhen>,
    /// Return a 4xx/5xx response (with its body) instead of an error; used by the fixture capture tool.
    pub allow_error_status: bool,
    pub provider: Option<String>,
    pub cancel: Option<CancelToken>,
    pub deadline: Option<Instant>,
}

impl Default for RequestOptions {
    fn default() -> Self {
        RequestOptions {
            method: Method::Get,
            headers: Vec::new(),
            params: Vec::new(),
            form: None,
            json: None,
            timeout: Duration::from_secs(8),
            max_bytes: MAX_BYTES,
            follow_redirects: true,
            header_only: false,
            stop_when: None,
            allow_error_status: false,
            provider: None,
            cancel: None,
            deadline: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub url: String,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    /// Decode like the original: a declared `charset=` (errors replaced), else strict UTF-8, else a
    /// detector, else UTF-8 with replacement.
    pub fn text(&self) -> String {
        decode_text(&self.body, self.header("content-type"))
    }
    pub fn json(&self) -> Result<Value, NetError> {
        // a byte-order mark in front of the document is not part of it
        let body = self.body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&self.body);
        serde_json::from_slice(body).map_err(|e| NetError::Value(format!("JSONDecodeError: {e}")))
    }
}

struct Sessions {
    order: VecDeque<String>,
    agents: Vec<(String, ureq::Agent)>,
}

pub struct HttpService {
    allow_all: bool,
    sessions: Mutex<Sessions>,
    /// Requests under way now, and the most at once since `reset_peak`.
    active: AtomicUsize,
    peak: AtomicUsize,
}

/// Counts one request while it is under way.
struct Busy<'a>(&'a HttpService);

impl<'a> Busy<'a> {
    fn enter(svc: &'a HttpService) -> Busy<'a> {
        let now = svc.active.fetch_add(1, Ordering::SeqCst) + 1;
        svc.peak.fetch_max(now, Ordering::SeqCst);
        Busy(svc)
    }
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Empties a session's cookie jar when the request that used it ends, however it ends.
struct ForgetCookies(ureq::Agent);

impl Drop for ForgetCookies {
    fn drop(&mut self) {
        self.0.cookie_jar_lock().clear();
    }
}

fn build_agent(allow_all: bool) -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .proxy(None)
        .user_agent(BROWSER_UA)
        .accept("*/*")
        .build();
    ureq::Agent::with_parts(config, DefaultConnector::default(), GateResolver::new(allow_all))
}

/// The limits of one exchange: `$each` per wait, `$whole` from start to the last byte (the builder type has no public name).
macro_rules! limited {
    ($config:expr, $each:expr, $whole:expr) => {
        $config
            .timeout_global(Some($whole))
            .timeout_resolve(Some($each))
            .timeout_connect(Some($each))
            .timeout_per_read(Some($each))
            .timeout_per_write(Some($each))
    };
}

/// Header bytes as UTF-8, else one byte per letter: a station name with an accent is not a reason to lose the header.
fn header_text(value: &ureq::http::HeaderValue) -> String {
    match std::str::from_utf8(value.as_bytes()) {
        Ok(text) => text.to_string(),
        Err(_) => value.as_bytes().iter().map(|&b| char::from(b)).collect(),
    }
}

fn header_pairs(headers: &ureq::http::HeaderMap) -> Vec<(String, String)> {
    headers.iter().map(|(k, v)| (k.as_str().to_string(), header_text(v))).collect()
}

/// A body sent as `deflate`: with the usual wrapper, or the bare stream some servers send under the same name. The
/// first two bytes tell them apart; a read error here comes back from the decoder's own next read.
fn deflate_reader<'a>(mut raw: impl Read + 'a) -> Box<dyn Read + 'a> {
    let mut head = [0u8; 2];
    let mut filled = 0;
    while filled < head.len() {
        match raw.read(&mut head[filled..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => filled += n,
        }
    }
    let wrapped = filled == 2 && head[0] & 0x0f == 8 && u16::from_be_bytes(head) % 31 == 0;
    let whole = std::io::Cursor::new(head).take(filled as u64).chain(raw);
    if wrapped {
        Box::new(flate2::read::ZlibDecoder::new(whole))
    } else {
        Box::new(flate2::read::DeflateDecoder::new(whole))
    }
}

fn kind_of(e: &ureq::Error) -> (&'static str, Option<NetError>) {
    use ureq::Error as E;
    match e {
        E::Timeout(_) => ("Timeout", None),
        E::HostNotFound => ("ConnectionError", None),
        E::Io(io) if io.to_string().contains(GATE_MESSAGE) => ("", Some(NetError::Os(GATE_MESSAGE.into()))),
        E::Io(_) | E::ConnectionFailed => ("ConnectionError", None),
        E::Tls(_) | E::Rustls(_) | E::Pem(_) => ("SSLError", None),
        E::BadUri(_) | E::Http(_) => ("InvalidURL", None),
        _ => ("RequestException", None),
    }
}

impl HttpService {
    pub fn new() -> HttpService {
        HttpService { allow_all: false, sessions: Mutex::new(Sessions { order: VecDeque::new(), agents: Vec::new() }), active: AtomicUsize::new(0), peak: AtomicUsize::new(0) }
    }

    /// `(requests under way now, the most at once since the last `reset_peak`)`. The player's own stream is not counted:
    /// the audio engine opens it.
    pub fn connections(&self) -> (usize, usize) {
        (self.active.load(Ordering::SeqCst), self.peak.load(Ordering::SeqCst))
    }

    /// Start counting the peak again from what is under way now.
    pub fn reset_peak(&self) {
        self.peak.store(self.active.load(Ordering::SeqCst), Ordering::SeqCst);
    }

    /// Test hook: disable the public-address gate so a loopback test server is reachable.
    pub fn without_gate_for_tests() -> HttpService {
        HttpService { allow_all: true, ..HttpService::new() }
    }

    fn agent(&self, key: &str) -> ureq::Agent {
        let mut s = self.sessions.lock().unwrap();
        if let Some(pos) = s.order.iter().position(|k| k == key) {
            if let Some(k) = s.order.remove(pos) {
                s.order.push_back(k);
            }
        } else {
            s.order.push_back(key.to_string());
            s.agents.push((key.to_string(), build_agent(self.allow_all)));
            while s.order.len() > MAX_SESSIONS {
                if let Some(old) = s.order.pop_front() {
                    s.agents.retain(|(k, _)| *k != old);
                }
            }
        }
        s.agents.iter().find(|(k, _)| k == key).map(|(_, a)| a.clone()).expect("session exists")
    }

    fn check(opts: &RequestOptions) -> Result<(), NetError> {
        if opts.cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
            return Err(NetError::Cancelled);
        }
        if opts.deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(NetError::Deadline);
        }
        Ok(())
    }

    pub fn request(&self, url: &str, opts: &RequestOptions) -> Result<Response, NetError> {
        let _busy = Busy::enter(self);
        // Requests of no provider (icons, song lookups) use a session of their own thread and keep cookies for this one
        // request only: a redirect that expects its cookie back works, and no other lookup ever sees it.
        let agent = match opts.provider.as_deref() {
            Some(id) => self.agent(id),
            None => self.agent(&format!("\0{:?}", std::thread::current().id())),
        };
        let _forget = opts.provider.is_none().then(|| ForgetCookies(agent.clone()));
        let started = Instant::now();
        // `timeout` limits each wait (connecting, one read); the whole transfer gets twice that, ten seconds at least,
        // and never more than the caller's deadline leaves. A body that keeps arriving is not cut off at `timeout`.
        let total = Duration::from_secs(10).max(opts.timeout * 2);
        let elapsed_limit = opts.deadline.map_or(total, |d| total.min(d.saturating_duration_since(started)));
        let mut url = url.to_string();
        let mut method = opts.method;
        let mut headers = opts.headers.clone();
        if !headers.iter().any(|(key, _)| key.eq_ignore_ascii_case("accept-encoding")) {
            headers.push(("Accept-Encoding".into(), "gzip, deflate".into()));
        }
        let mut params = opts.params.clone();
        let mut form = opts.form.clone();
        let mut json = opts.json.clone();
        for attempt in 0..=MAX_REDIRECTS {
            Self::check(opts)?;
            if !valid_url(&url, false, true, false) {
                return Err(NetError::Value("Invalid HTTP URL".into()));
            }
            let mut full = url.clone();
            if !params.is_empty() {
                let q = params.iter().map(|(k, v)| format!("{}={}", quote_plus(k), quote_plus(v))).collect::<Vec<_>>().join("&");
                full.push(if full.contains('?') { '&' } else { '?' });
                full.push_str(&q);
            }
            // On the wire: accented paths percent-encoded and international host names in their ASCII form. The address
            // reported back stays as given.
            if let Ok(parsed) = url::Url::parse(&full) {
                full = parsed.into();
            }
            let remaining = elapsed_limit.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(NetError::Request(format!("Timeout fetching {}", redact_url(&url))));
            }
            let timeout = opts.timeout.min(remaining);
            let fail = |e: ureq::Error| -> NetError {
                let (kind, special) = kind_of(&e);
                special.unwrap_or_else(|| NetError::Request(format!("{kind} fetching {}", redact_url(&url))))
            };
            let result = match method {
                Method::Get => {
                    let mut r = agent.get(&full);
                    for (k, v) in &headers {
                        r = r.header(k, v);
                    }
                    limited!(r.config(), timeout, remaining).build().call()
                }
                Method::Post => {
                    let mut r = agent.post(&full);
                    for (k, v) in &headers {
                        r = r.header(k, v);
                    }
                    let r = limited!(r.config(), timeout, remaining).build();
                    if let Some(f) = &form {
                        let pairs: Vec<(&str, &str)> = f.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                        r.send_form(pairs)
                    } else if let Some(j) = &json {
                        r.header("Content-Type", "application/json").send(serde_json::to_vec(j).unwrap_or_default().as_slice())
                    } else {
                        r.send_empty()
                    }
                }
            };
            let mut resp = result.map_err(fail)?;
            {
                let mut jar = agent.cookie_jar_lock();
                if jar.iter().take(257).count() > 256 {
                    jar.clear();
                }
            }
            let status = resp.status().as_u16();
            let location = resp.headers().get("location").map(header_text);
            if opts.follow_redirects
                && matches!(status, 301 | 302 | 303 | 307 | 308)
                && let Some(loc) = location.as_deref()
            {
                if attempt == MAX_REDIRECTS {
                    return Err(NetError::TooManyRedirects);
                }
                let base = url::Url::parse(&url).map_err(|_| NetError::Value("Invalid HTTP URL".into()))?;
                let target = base.join(loc).map_err(|_| NetError::Value("Invalid HTTP URL".into()))?.to_string();
                let from = urlsplit(&url).ok();
                let to = urlsplit(&target).ok();
                if from.as_ref().is_some_and(|f| f.scheme == "https") && to.as_ref().is_none_or(|t| t.scheme != "https") {
                    return Err(NetError::Value("HTTPS redirect downgrade blocked".into()));
                }
                if from.as_ref().map(|f| f.netloc.as_str()) != to.as_ref().map(|t| t.netloc.as_str()) {
                    headers.retain(|(k, _)| {
                        !k.eq_ignore_ascii_case("authorization")
                            && !k.eq_ignore_ascii_case("cookie")
                            && !k.eq_ignore_ascii_case("proxy-authorization")
                    });
                }
                params.clear();
                if status == 303 || (matches!(status, 301 | 302) && method == Method::Post) {
                    method = Method::Get;
                    form = None;
                    json = None;
                }
                url = target;
                continue;
            }
            if opts.header_only {
                return Ok(Response { status, headers: header_pairs(resp.headers()), url, body: Vec::new() });
            }
            if status >= 400 && !opts.allow_error_status {
                return Err(NetError::Request(format!("HTTPError (HTTP {status}) fetching {}", redact_url(&url))));
            }
            let declared = resp.headers().get("content-length").and_then(|v| v.to_str().ok()).map(str::to_string);
            // A prefix read ends by itself, and the read loop still caps it, so a long announced length is not a reason to refuse.
            let declared = declared.filter(|_| opts.stop_when.is_none());
            if let Some(n) = declared.as_deref().filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())) {
                if n.parse::<u64>().map_or(true, |n| n > opts.max_bytes) {
                    return Err(NetError::Value("Response exceeds the size limit".into()));
                }
            }
            let hdrs = header_pairs(resp.headers());
            let deflate = resp.headers().get("content-encoding").and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("deflate"));
            let raw = resp.body_mut().as_reader();
            let mut reader: Box<dyn Read + '_> = if deflate { deflate_reader(raw) } else { Box::new(raw) };
            let mut body = Vec::new();
            let mut buf = [0u8; 8192];
            loop {
                Self::check(opts)?;
                let n = reader.read(&mut buf).map_err(|e| {
                    if e.to_string().contains(GATE_MESSAGE) {
                        NetError::Os(GATE_MESSAGE.into())
                    } else if started.elapsed() >= elapsed_limit {
                        NetError::Request(format!("Timeout fetching {}", redact_url(&url)))
                    } else {
                        NetError::Request(format!("ConnectionError fetching {}", redact_url(&url)))
                    }
                })?;
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&buf[..n]);
                if body.len() as u64 > opts.max_bytes {
                    return Err(NetError::Value("Response exceeds the size limit".into()));
                }
                if opts.stop_when.as_ref().is_some_and(|s| (s.0)(&hdrs, &body)) {
                    break;
                }
                if started.elapsed() > elapsed_limit {
                    return Err(NetError::Request(format!("Timeout fetching {}", redact_url(&url))));
                }
            }
            return Ok(Response { status, headers: hdrs, url, body });
        }
        Err(NetError::TooManyRedirects)
    }

    pub fn get_text(&self, url: &str, opts: &RequestOptions) -> Result<String, NetError> {
        let mut o = opts.clone();
        o.max_bytes = o.max_bytes.min(MAX_TEXT);
        Ok(self.request(url, &o)?.text())
    }

    pub fn get_json(&self, url: &str, opts: &RequestOptions) -> Result<Value, NetError> {
        self.request(url, opts)?.json()
    }

    pub fn get_bytes(&self, url: &str, opts: &RequestOptions) -> Result<Vec<u8>, NetError> {
        Ok(self.request(url, opts)?.body)
    }
}

impl Default for HttpService {
    fn default() -> Self {
        HttpService::new()
    }
}

/// Text decoding policy of the original (`get_text`).
pub fn decode_text(body: &[u8], content_type: Option<&str>) -> String {
    let declared = content_type.and_then(|ct| {
        let lower = ct.to_ascii_lowercase();
        let i = lower.find("charset=")?;
        let v = ct[i + 8..].split(';').next()?.trim().trim_matches('"').to_string();
        Some(v)
    });
    if let Some(label) = declared {
        return match encoding_rs::Encoding::for_label(label.as_bytes()) {
            Some(enc) => enc.decode_without_bom_handling(body).0.into_owned(),
            None => String::from_utf8_lossy(body).into_owned(),
        };
    }
    if let Ok(s) = std::str::from_utf8(body) {
        return s.to_string();
    }
    let mut det = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Deny);
    det.feed(body, true);
    let enc = det.guess(None, chardetng::Utf8Detection::Allow);
    enc.decode_without_bom_handling(body).0.into_owned()
}
