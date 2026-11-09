//! Test support for provider crates: a local stub HTTP server that replays recorded fixtures, and a call context
//! whose HTTP service reaches loopback. Not used by the application.

use crate::provider::{CallContext, OptionSource};
use st_net::{CancelToken, HttpService};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One canned response. A route matches when the method, the path (query ignored) and the optional
/// `query`/`body` substrings match the request; the first match wins.
#[derive(Clone)]
pub struct Route {
    pub method: &'static str,
    pub path: String,
    pub query: Option<String>,
    pub body_contains: Option<String>,
    pub status: u16,
    pub content_type: &'static str,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Route {
    pub fn get(path: &str, body: impl Into<Vec<u8>>) -> Route {
        Route { method: "GET", path: path.into(), query: None, body_contains: None, status: 200, content_type: "application/json", headers: vec![], body: body.into() }
    }
    pub fn post(path: &str, body: impl Into<Vec<u8>>) -> Route {
        Route { method: "POST", ..Route::get(path, body) }
    }
    pub fn query(mut self, q: &str) -> Route {
        self.query = Some(q.into());
        self
    }
    pub fn when_body(mut self, b: &str) -> Route {
        self.body_contains = Some(b.into());
        self
    }
    pub fn status(mut self, s: u16) -> Route {
        self.status = s;
        self
    }
    pub fn content_type(mut self, c: &'static str) -> Route {
        self.content_type = c;
        self
    }
    pub fn header(mut self, k: &str, v: &str) -> Route {
        self.headers.push((k.into(), v.into()));
        self
    }
}

#[derive(Debug, Clone)]
pub struct Recorded {
    pub method: String,
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Recorded {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

pub struct Stub {
    pub base: String,
    pub requests: Arc<Mutex<Vec<Recorded>>>,
}

impl Stub {
    pub fn start(routes: Vec<Route>) -> Stub {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { continue };
                let routes = routes.clone();
                let log = log.clone();
                std::thread::spawn(move || {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 8192];
                    let head_end;
                    loop {
                        let n = s.read(&mut tmp).unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            head_end = i + 4;
                            break;
                        }
                    }
                    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                    let mut lines = head.lines();
                    let first = lines.next().unwrap_or("");
                    let mut it = first.split(' ');
                    let method = it.next().unwrap_or("").to_string();
                    let target = it.next().unwrap_or("/").to_string();
                    let headers: Vec<(String, String)> = lines
                        .filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim().to_string(), v.trim().to_string())))
                        .collect();
                    let clen = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.parse::<usize>().ok()).unwrap_or(0);
                    while buf.len() < head_end + clen {
                        let n = s.read(&mut tmp).unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = String::from_utf8_lossy(&buf[head_end..]).to_string();
                    let (path, query) = target.split_once('?').map_or((target.as_str(), ""), |(a, b)| (a, b));
                    log.lock().unwrap().push(Recorded { method: method.clone(), target: target.clone(), headers: headers.clone(), body: body.clone() });
                    let hit = routes.iter().find(|r| {
                        r.method == method
                            && r.path == path
                            && r.query.as_ref().is_none_or(|q| query.contains(q.as_str()))
                            && r.body_contains.as_ref().is_none_or(|b| body.contains(b.as_str()))
                    });
                    let (status, ct, hs, payload) = match hit {
                        Some(r) => (r.status, r.content_type, r.headers.clone(), r.body.clone()),
                        None => (404, "text/plain", vec![], b"not found".to_vec()),
                    };
                    let mut out = format!("HTTP/1.1 {status} X\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n", payload.len());
                    for (k, v) in hs {
                        out.push_str(&format!("{k}: {v}\r\n"));
                    }
                    out.push_str("\r\n");
                    let _ = s.write_all(out.as_bytes());
                    if method != "HEAD" {
                        let _ = s.write_all(&payload);
                    }
                });
            }
        });
        Stub { base, requests }
    }

    pub fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    pub fn log(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }
}

/// Option values from a map.
#[derive(Default, Clone)]
pub struct MapOptions(pub HashMap<String, String>);

impl OptionSource for MapOptions {
    fn get(&self, key: &str) -> Option<String> {
        self.0.get(key).cloned()
    }
}

/// A call context whose HTTP service can reach the loopback stub.
pub fn test_context(provider_id: &str) -> CallContext {
    test_context_with(provider_id, MapOptions::default())
}

pub fn test_context_with(provider_id: &str, options: MapOptions) -> CallContext {
    CallContext {
        http: Arc::new(HttpService::without_gate_for_tests()),
        cancel: CancelToken::new(),
        deadline: Instant::now() + Duration::from_secs(30),
        provider_id: provider_id.into(),
        options: Arc::new(options),
        background: false,
    }
}
