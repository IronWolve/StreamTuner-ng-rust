//! Validation and redaction at the untrusted station/data boundaries (GUI-free).
//! A line-by-line port of the original's checks; every function keeps its
//! behaviour, including the edge cases the acceptance tests pin.

use crate::compat::{self, cut};
use crate::urlparse::{parse_qsl, quote, quote_plus, unquote, urlencode, urlsplit, urlunsplit};
use serde_json::{Map, Value};
use std::borrow::Cow;

pub const NETWORK_SCHEMES: [&str; 4] = ["http", "https", "icy", "mmsh"];
pub const AUDIOADDICT_DOMAINS: [&str; 6] =
    ["di.fm", "radiotunes.com", "jazzradio.com", "rockradio.com", "classicalradio.com", "zenradio.com"];
pub const MAX_URL: usize = 8192;
pub const MAX_ROWS: usize = 100_000;
pub const MAX_IMPORT_BYTES: u64 = 32 << 20;
pub const MAX_STORE_BYTES: u64 = 128 << 20;
pub const MAX_CACHE_BYTES: u64 = 64 << 20;
pub const MAX_CACHE_DISK_BYTES: u64 = 256 << 20;
pub const MAX_CACHE_FILES: usize = 256;
pub const MAX_EXTRA_COLUMNS: usize = 16;
pub const MAX_EXTRA_TEXT: usize = 256;
pub const RESERVED_ROW_KEYS: [&str; 16] = [
    "title", "url", "homepage", "genre", "playing", "description", "listeners", "votes", "country", "bitrate", "format",
    "favicon", "listformat", "favourite", "deleted", "extra",
];

/// `[a-zA-Z0-9_][a-zA-Z0-9_-]{0,63}` (full match).
pub fn valid_id(value: &str) -> bool {
    let n = value.chars().count();
    if value.is_empty() || n > 64 || value.len() != n {
        return false;
    }
    let mut it = value.chars();
    let first = it.next().unwrap();
    (first.is_ascii_alphanumeric() || first == '_') && it.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Case-insensitive search for `password|passwd|secret|token|authorization|credential|listen.?key|api.?key`.
pub fn is_secret_key(value: &str) -> bool {
    if value.is_ascii() {
        let b = value.as_bytes();
        for w in [&b"password"[..], b"passwd", b"secret", b"token", b"authorization", b"credential"] {
            if b.windows(w.len()).any(|win| win.eq_ignore_ascii_case(w)) {
                return true;
            }
        }
        for stem in [&b"listen"[..], b"api"] {
            let n = stem.len();
            for i in 0..b.len() {
                if b[i..].len() >= n + 3 && b[i..i + n].eq_ignore_ascii_case(stem) {
                    let rest = &b[i + n..];
                    if rest[..3].eq_ignore_ascii_case(b"key")
                        || (rest.len() >= 4 && rest[0] != b'\n' && rest[1..4].eq_ignore_ascii_case(b"key"))
                    {
                        return true;
                    }
                }
            }
        }
        return false;
    }
    let s = value.to_lowercase();
    for w in ["password", "passwd", "secret", "token", "authorization", "credential"] {
        if s.contains(w) {
            return true;
        }
    }
    let chars: Vec<char> = s.chars().collect();
    const KEY: &[char] = &['k', 'e', 'y'];
    for st in [&['l', 'i', 's', 't', 'e', 'n'][..], &['a', 'p', 'i'][..]] {
        for i in 0..chars.len() {
            if chars[i..].starts_with(st) {
                let j = i + st.len();
                if chars[j..].starts_with(KEY) {
                    return true;
                }
                // `.?` matches exactly one character that is not a newline.
                if j < chars.len() && chars[j] != '\n' && chars[j + 1..].starts_with(KEY) {
                    return true;
                }
            }
        }
    }
    false
}

/// True when the bytes contain `prem` in any letter case. Only an old premium host is rewritten.
pub fn contains_prem(bytes: &[u8]) -> bool {
    bytes.windows(4).any(|w| w.eq_ignore_ascii_case(b"prem"))
}

/// An ordinary address: `scheme://host[:port][/path...]` with a plain ASCII host, no user name and no brackets.
/// A match can only accept. Anything else, including a port outside 1–65535 or a scheme this call does not allow,
/// falls through to the full check.
fn plain_address(value: &str, web: bool) -> bool {
    let b = value.as_bytes();
    if b.first().is_none_or(|c| !c.is_ascii_alphabetic()) {
        return false;
    }
    let mut i = 1;
    while i < b.len() && i < 10 && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'+' | b'.' | b'-')) {
        i += 1;
    }
    if i + 2 >= b.len() || &b[i..i + 3] != b"://" {
        return false;
    }
    let scheme = &value[..i];
    i += 3;
    if i >= b.len() || !b[i].is_ascii_alphanumeric() {
        return false;
    }
    i += 1;
    while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'.' | b'-')) {
        i += 1;
    }
    let mut port: Option<u32> = None;
    if i < b.len() && b[i] == b':' {
        let start = i + 1;
        let mut j = start;
        while j < b.len() && j - start < 5 && b[j].is_ascii_digit() {
            j += 1;
        }
        if j == start || (j < b.len() && b[j].is_ascii_digit()) || (j < b.len() && !matches!(b[j], b'/' | b'?' | b'#')) {
            return false;
        }
        let Ok(p) = std::str::from_utf8(&b[start..j]).unwrap_or("").parse::<u32>() else { return false };
        port = Some(p);
        i = j;
    }
    if i < b.len() {
        if !matches!(b[i], b'/' | b'?' | b'#') {
            return false;
        }
        if b[i + 1..].iter().any(|c| *c <= 0x20 || *c == 0x7f || *c == b'\\') {
            return false;
        }
    }
    let scheme_ok = if web {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    } else {
        NETWORK_SCHEMES.iter().any(|s| scheme.eq_ignore_ascii_case(s))
    };
    let port_ok = port.is_none_or(|p| (1..=65535).contains(&p));
    scheme_ok && port_ok
}

/// The URL splitter's rules plus the checks of `valid_url`; the flags mirror the keyword arguments.
pub fn valid_url(value: &str, token: bool, web: bool, local: bool) -> bool {
    if value.is_empty() || (value.len() > MAX_URL && value.chars().count() > MAX_URL) {
        return false;
    }
    if plain_address(value, web) {
        return true;
    }
    if value.chars().any(|c| (c as u32) <= 32 || c as u32 == 127) || value.contains('\\') {
        return false;
    }
    let Ok(url) = urlsplit(value) else { return false };
    if url.scheme == "file" {
        return local
            && !web
            && (url.netloc.is_empty() || url.netloc == "localhost")
            && url.path.starts_with('/')
            && url.query.is_empty()
            && url.fragment.is_empty();
    }
    let Some(host) = url.hostname() else { return false };
    if url.has_userinfo() {
        return false;
    }
    let port = match url.port() {
        Ok(p) => p,
        Err(_) => return false,
    };
    if let Some(p) = port {
        if !(1..=65535).contains(&p) {
            return false;
        }
    }
    if token && url.scheme == "audioaddict" {
        let path_ok = url.path.len() > 1
            && url.path.starts_with('/')
            && url.path[1..].chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        return AUDIOADDICT_DOMAINS.contains(&host.as_str()) && port.is_none() && path_ok && url.query.is_empty() && url.fragment.is_empty();
    }
    if web {
        url.scheme == "http" || url.scheme == "https"
    } else {
        NETWORK_SCHEMES.contains(&url.scheme.as_str())
    }
}

/// Remove legacy premium listen keys before persistence or display.
pub fn tokenized_url(value: &str) -> String {
    // only a host named prem<digits>.<domain> is rewritten
    if !contains_prem(value.as_bytes()) {
        return value.to_string();
    }
    if let Ok(url) = urlsplit(value) {
        let host = url.hostname().unwrap_or_default();
        if let Some(rest) = host.strip_prefix("prem") {
            let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
            if digits > 0 && rest[digits..].starts_with('.') {
                let domain = &rest[digits + 1..];
                if !domain.is_empty() && !domain.contains('\n') && AUDIOADDICT_DOMAINS.contains(&domain) {
                    let channel = url.path.strip_suffix("_hi").or_else(|| url.path.strip_suffix("_aac")).unwrap_or(&url.path);
                    let result = format!("audioaddict://{domain}{channel}");
                    if valid_url(&result, true, false, false) {
                        return result;
                    }
                }
            }
        }
    }
    value.to_string()
}

pub fn redact_url(value: &str) -> String {
    let value = tokenized_url(value);
    match urlsplit(&value) {
        Err(_) => "[invalid URL]".to_string(),
        Ok(url) => {
            if url.scheme.is_empty() || url.netloc.is_empty() {
                return value;
            }
            let q = if url.query.is_empty() { "" } else { "REDACTED" };
            urlunsplit(&url.scheme, url.host_without_userinfo(), &url.path, q, "")
        }
    }
}

fn quote_lower(s: &str, plus: bool) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'~') {
            out.push(b as char);
        } else if plus && b == b' ' {
            out.push('+');
        } else {
            let _ = write!(out, "%{b:02x}");
        }
    }
    out
}

fn replace_secrets(text: &str, secrets: &[String], marker: &str) -> String {
    if secrets.iter().all(String::is_empty) {
        return text.to_string();
    }
    let mut text = text.to_string();
    for s in secrets {
        if s.is_empty() {
            continue;
        }
        text = text.replace(s.as_str(), marker);
        if s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'~')) {
            continue;
        }
        let q = quote(s);
        if q != *s {
            text = text.replace(&q, marker);
        }
        let qp = quote_plus(s);
        if qp != *s && qp != q {
            text = text.replace(&qp, marker);
        }
        let ql = quote_lower(s, false);
        if ql != *s && ql != q && ql != qp {
            text = text.replace(&ql, marker);
        }
        let qpl = quote_lower(s, true);
        if qpl != *s && qpl != q && qpl != qp && qpl != ql {
            text = text.replace(&qpl, marker);
        }
    }
    text
}

/// Transform every address matching `(?:https?|icy|mmsh|audioaddict)://[^\s<>"\x27]+` (any letter case) via `on_url`
/// and every surrounding plain-text span via `on_text`.
fn map_text_urls(text: &str, on_text: &dyn Fn(&str) -> String, on_url: &dyn Fn(&str) -> String) -> String {
    if !text.contains("://") {
        return on_text(text);
    }
    const SCHEMES: &[&[char]] = &[
        &['h', 't', 't', 'p', 's'],
        &['h', 't', 't', 'p'],
        &['i', 'c', 'y'],
        &['m', 'm', 's', 'h'],
        &['a', 'u', 'd', 'i', 'o', 'a', 'd', 'd', 'i', 'c', 't'],
    ];
    const SEP: &[char] = &[':', '/', '/'];
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let lower: Vec<char> = chars.iter().map(|&(_, c)| c.to_ascii_lowercase()).collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut plain_start = 0usize;
    let starts = |at: usize, word: &[char]| -> bool {
        lower.get(at..at + word.len()) == Some(word)
    };
    while i < chars.len() {
        let mut matched = 0usize;
        for scheme in SCHEMES {
            if starts(i, scheme) && starts(i + scheme.len(), SEP) {
                matched = scheme.len() + 3;
                break;
            }
        }
        if matched > 0 {
            let mut j = i + matched;
            while j < chars.len() && !is_url_stop(chars[j].1) {
                j += 1;
            }
            if j > i + matched {
                let start = chars[i].0;
                let end = if j < chars.len() { chars[j].0 } else { text.len() };
                if start > plain_start {
                    out.push_str(&on_text(&text[plain_start..start]));
                }
                out.push_str(&on_url(&text[start..end]));
                plain_start = end;
                i = j;
                continue;
            }
        }
        i += 1;
    }
    if plain_start < text.len() {
        out.push_str(&on_text(&text[plain_start..]));
    }
    out
}

/// Replace every address matching `(?:https?|icy|mmsh|audioaddict)://[^\s<>"\x27]+` (any letter case) by `f` of it.
fn map_urls(text: &str, f: &dyn Fn(&str) -> String) -> String {
    map_text_urls(text, &|s| s.to_string(), f)
}

fn is_url_stop(c: char) -> bool {
    compat::is_space(c) || matches!(c, '<' | '>' | '"' | '\'')
}

pub fn redact_text(value: &str, secrets: &[String]) -> String {
    replace_secrets(&map_urls(value, &redact_url), secrets, "[redacted]")
}

/// The address as drawn in the table, Station Info and the click status line. The path and query stay.
/// A `user:password` is dropped. The value of a credential-looking parameter is replaced, and the key is kept.
/// A query that has a part with no `=` is hidden whole. Copying the address does not use this (see `copy_url`).
fn private_parameter(key: &str) -> bool {
    is_secret_key(key)
        || ["key", "auth", "sig", "signature", "jwt", "session", "ticket"].iter().any(|p| key.eq_ignore_ascii_case(p))
}

/// The working stream address for Copy URL: nothing is masked, but a premium address of the subscriber networks
/// keeps only its server and mount, without the listen key.
pub fn copy_url(value: &str) -> String {
    if !contains_prem(value.as_bytes()) {
        return value.to_string();
    }
    if let Ok(url) = urlsplit(value) {
        let host = url.hostname().unwrap_or_default();
        if let Some(rest) = host.strip_prefix("prem") {
            let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
            if digits > 0 && rest[digits..].strip_prefix('.').is_some_and(|domain| AUDIOADDICT_DOMAINS.contains(&domain)) {
                return urlunsplit(&url.scheme, url.host_without_userinfo(), &url.path, "", "");
            }
        }
    }
    value.to_string()
}

fn is_clean_display_url(value: &str) -> bool {
    let rest = if let Some(r) = value.strip_prefix("https://") {
        r
    } else if let Some(r) = value.strip_prefix("http://") {
        r
    } else {
        return false;
    };
    if rest.is_empty() || rest.starts_with('/') {
        return false;
    }
    if contains_prem(value.as_bytes()) {
        return false;
    }
    value.bytes().all(|b| {
        b > 0x20 && b < 0x7f && !matches!(b, b'@' | b'?' | b'#' | b'\\' | b'[' | b']')
    })
}

pub fn display_url_cow<'a>(value: &'a str) -> Cow<'a, str> {
    if value.is_empty() || is_clean_display_url(value) {
        return Cow::Borrowed(value);
    }
    let value = copy_url(value);
    let out = match urlsplit(&value) {
        Err(_) => "[invalid URL]".to_string(),
        Ok(url) => {
            if url.scheme.is_empty() || url.netloc.is_empty() {
                value
            } else {
                let host = url.host_without_userinfo();
                if url.query.is_empty() {
                    urlunsplit(&url.scheme, host, &url.path, "", &url.fragment)
                } else {
                    let mut parts = Vec::new();
                    let mut bare = false;
                    for part in url.query.split('&') {
                        let Some((key, val)) = part.split_once('=') else {
                            bare = true;
                            break;
                        };
                        let decoded = unquote(&key.replace('+', " "));
                        let private = private_parameter(&decoded);
                        if private && !val.is_empty() {
                            parts.push(format!("{key}=[redacted]"));
                        } else {
                            parts.push(part.to_string());
                        }
                    }
                    if bare {
                        urlunsplit(&url.scheme, host, &url.path, "REDACTED", "")
                    } else {
                        urlunsplit(&url.scheme, host, &url.path, &parts.join("&"), &url.fragment)
                    }
                }
            }
        }
    };
    Cow::Owned(out)
}

pub fn display_url(value: &str) -> String {
    display_url_cow(value).into_owned()
}

pub fn export_url(value: &str) -> String {
    let value = tokenized_url(value);
    match urlsplit(&value) {
        Err(_) => "[invalid URL]".to_string(),
        Ok(url) => {
            if url.scheme.is_empty() || url.netloc.is_empty() {
                return value;
            }
            let host = url.host_without_userinfo();
            if !url.query.is_empty() && url.query.split('&').any(|p| !p.contains('=')) {
                return urlunsplit(&url.scheme, host, &url.path, "REDACTED", "");
            }
            let mut pairs = Vec::new();
            for (k, v) in parse_qsl(&url.query) {
                let private = private_parameter(&k);
                let nv = if private || v.is_empty() { "[redacted]".to_string() } else { v };
                pairs.push((k, nv));
            }
            urlunsplit(&url.scheme, host, &url.path, &urlencode(&pairs), "")
        }
    }
}

fn export_url_with_secrets(value: &str, secrets: &[String]) -> String {
    let value = tokenized_url(value);
    match urlsplit(&value) {
        Err(_) => "[invalid URL]".to_string(),
        Ok(url) => {
            if url.scheme.is_empty() || url.netloc.is_empty() {
                return replace_secrets(&value, secrets, "[redacted]");
            }
            let host = replace_secrets(url.host_without_userinfo(), secrets, "[redacted]");
            let path = replace_secrets(&url.path, secrets, "[redacted]");
            if !url.query.is_empty() && url.query.split('&').any(|p| !p.contains('=')) {
                return urlunsplit(&url.scheme, &host, &path, "REDACTED", "");
            }
            let mut pairs = Vec::new();
            for (k, v) in parse_qsl(&url.query) {
                let private = private_parameter(&k);
                let nk = replace_secrets(&k, secrets, "[redacted]");
                let nv = if private || v.is_empty() {
                    "[redacted]".to_string()
                } else {
                    replace_secrets(&v, secrets, "[redacted]")
                };
                pairs.push((nk, nv));
            }
            urlunsplit(&url.scheme, &host, &path, &urlencode(&pairs), "")
        }
    }
}

pub fn export_text(value: &str, secrets: &[String]) -> String {
    if secrets.iter().all(String::is_empty) {
        return map_urls(value, &export_url);
    }
    map_text_urls(
        value,
        &|plain| replace_secrets(plain, secrets, "[redacted]"),
        &|url| export_url_with_secrets(url, secrets),
    )
}

pub fn csv_cell(value: &str, secrets: &[String]) -> String {
    let text = export_text(value, secrets);
    let probe = compat::lstrip_chars(&text, " \t\r\n\u{feff}\u{0b}\u{0c}\0");
    let suspicious = probe.starts_with(['=', '+', '-', '@']);
    if suspicious || text.starts_with(['\t', '\r', '\n']) { format!("'{text}") } else { text }
}

/// Scrub a JSON value for backups: depth limit, secret keys removed, strings exported.
pub fn scrub_data(value: &Value, depth: usize, secrets: &[String]) -> Value {
    if depth > 20 {
        return Value::Null;
    }
    match value {
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, v) in m {
                if !is_secret_key(k) {
                    out.insert(k.clone(), scrub_data(v, depth + 1, secrets));
                }
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().take(MAX_ROWS).map(|v| scrub_data(v, depth + 1, secrets)).collect()),
        Value::String(s) => Value::String(export_text(s, secrets)),
        other => other.clone(),
    }
}

/// `[a-z][a-z0-9_]{0,23}` (full match).
pub fn valid_extra_key(key: &str) -> bool {
    let n = key.len();
    if n == 0 || n > 24 || !key.is_ascii() {
        return false;
    }
    let b = key.as_bytes();
    b[0].is_ascii_lowercase() && b[1..].iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// `reject_reason` for a known URL string (short, credential-free).
pub fn reject_reason_url(url: &str) -> String {
    let stripped = compat::strip(url);
    if stripped.is_empty() {
        return "missing url".into();
    }
    let scheme = urlsplit(stripped).map(|u| u.scheme).unwrap_or_default();
    if !scheme.is_empty() && !NETWORK_SCHEMES.contains(&scheme.as_str()) {
        let mut m = format!("unsupported URL scheme '{}'", cut(&scheme, 20));
        if scheme == "file" {
            m.push_str(" (set local_files = True on the plugin to allow file://)");
        }
        return m;
    }
    "invalid url".into()
}

/// `reject_reason` for a row refused by the host (short, credential-free).
pub fn reject_reason(candidate: &Value) -> String {
    let Some(obj) = candidate.as_object() else { return "row is not a dict".into() };
    match obj.get("url") {
        Some(Value::String(s)) => reject_reason_url(s),
        _ => "missing url".into(),
    }
}
