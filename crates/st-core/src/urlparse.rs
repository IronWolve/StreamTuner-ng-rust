//! A faithful port of the URL helpers the original uses:
//! split and join, percent quoting and unquoting, query parsing and encoding.
//! Every security decision (valid_url, redaction, export) is built on these, so the
//! behaviour follows the reference implementation, checked by the differential tests.

use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitUrl {
    pub scheme: String,
    pub netloc: String,
    pub path: String,
    pub query: String,
    pub fragment: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlError(pub &'static str);

fn is_scheme_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')
}

fn check_bracketed_host(host: &str) -> Result<(), UrlError> {
    if host.starts_with('v') {
        // \Av[a-fA-F0-9]+\..+\Z
        let rest = &host[1..];
        let hex_len = rest.chars().take_while(|c| c.is_ascii_hexdigit()).count();
        let after = &rest[hex_len..];
        if hex_len > 0 && after.starts_with('.') && after.len() > 1 {
            return Ok(());
        }
        return Err(UrlError("IPvFuture address is invalid"));
    }
    // ipaddress.ip_address: IPv6 (an optional %zone is accepted), IPv4 is refused in brackets.
    let (addr, zone) = match host.split_once('%') {
        Some((a, z)) => (a, Some(z)),
        None => (host, None),
    };
    if let Some(z) = zone {
        if z.is_empty() || z.contains('%') {
            return Err(UrlError("invalid zone"));
        }
    }
    if addr.parse::<std::net::Ipv6Addr>().is_ok() {
        Ok(())
    } else if addr.parse::<std::net::Ipv4Addr>().is_ok() {
        Err(UrlError("An IPv4 address cannot be in brackets"))
    } else {
        Err(UrlError("invalid IP address"))
    }
}

/// A bracketed address is the whole host: nothing in front of `[`, and after `]` nothing but a port. Otherwise another
/// reader of the same text may see a different host.
fn check_bracketed_netloc(netloc: &str) -> Result<(), UrlError> {
    let host_and_port = netloc.rsplit_once('@').map_or(netloc, |(_, h)| h);
    let host = match host_and_port.split_once('[') {
        Some((before, bracketed)) => {
            let (host, port) = bracketed.split_once(']').unwrap_or((bracketed, ""));
            if !before.is_empty() || !(port.is_empty() || port.starts_with(':')) {
                return Err(UrlError("Invalid IPv6 URL"));
            }
            host
        }
        // the brackets are in front of the `@`
        None => host_and_port.split_once(':').map_or(host_and_port, |(h, _)| h),
    };
    check_bracketed_host(host)
}

fn check_netloc(netloc: &str) -> Result<(), UrlError> {
    if netloc.is_empty() || netloc.is_ascii() {
        return Ok(());
    }
    let n: String = netloc.chars().filter(|c| !matches!(c, '@' | ':' | '#' | '?')).collect();
    let n2: String = n.nfkc().collect();
    if n == n2 {
        return Ok(());
    }
    if n2.chars().any(|c| matches!(c, '/' | '?' | '#' | '@' | ':')) {
        return Err(UrlError("netloc contains invalid characters under NFKC normalization"));
    }
    Ok(())
}

/// Split a URL into scheme, network location, path, query and fragment.
pub fn urlsplit(input: &str) -> Result<SplitUrl, UrlError> {
    // lstrip of C0 controls and space, then drop tab, CR and LF everywhere.
    let trimmed = input.trim_start_matches(|c: char| (c as u32) <= 0x20);
    let mut url: String = if trimmed.bytes().any(|b| matches!(b, b'\t' | b'\r' | b'\n')) {
        trimmed.chars().filter(|c| !matches!(c, '\t' | '\r' | '\n')).collect()
    } else {
        trimmed.to_string()
    };
    let mut scheme = String::new();
    if let Some(i) = url.find(':') {
        let first = url.chars().next();
        if i > 0 && first.is_some_and(|c| c.is_ascii_alphabetic()) && url[..i].chars().all(is_scheme_char) {
            scheme = url[..i].to_ascii_lowercase();
            url = url[i + 1..].to_string();
        }
    }
    let mut netloc = String::new();
    if url.starts_with("//") {
        let rest = &url[2..];
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        netloc = rest[..end].to_string();
        url = rest[end..].to_string();
        if (netloc.contains('[') && !netloc.contains(']')) || (netloc.contains(']') && !netloc.contains('[')) {
            return Err(UrlError("Invalid IPv6 URL"));
        }
        if netloc.contains('[') && netloc.contains(']') {
            check_bracketed_netloc(&netloc)?;
        }
    }
    let mut fragment = String::new();
    if let Some((a, b)) = url.split_once('#') {
        fragment = b.to_string();
        url = a.to_string();
    }
    let mut query = String::new();
    if let Some((a, b)) = url.split_once('?') {
        query = b.to_string();
        url = a.to_string();
    }
    check_netloc(&netloc)?;
    Ok(SplitUrl { scheme, netloc, path: url, query, fragment })
}

const USES_NETLOC: &[&str] = &[
    "", "ftp", "http", "gopher", "nntp", "imap", "wais", "file", "https", "shttp", "mms", "prospero", "rtsp", "rtspu",
    "sftp", "svn", "svn+ssh", "ws", "wss",
];

/// Join the five parts of a split URL again.
pub fn urlunsplit(scheme: &str, netloc: &str, path: &str, query: &str, fragment: &str) -> String {
    let mut url = path.to_string();
    if !netloc.is_empty() {
        if !url.is_empty() && !url.starts_with('/') {
            url.insert(0, '/');
        }
        url = format!("//{netloc}{url}");
    } else if url.starts_with("//") {
        url = format!("//{url}");
    } else if !scheme.is_empty() && USES_NETLOC.contains(&scheme) && (url.is_empty() || url.starts_with('/')) {
        url = format!("//{url}");
    }
    if !scheme.is_empty() {
        url = format!("{scheme}:{url}");
    }
    if !query.is_empty() {
        url = format!("{url}?{query}");
    }
    if !fragment.is_empty() {
        url = format!("{url}#{fragment}");
    }
    url
}

impl SplitUrl {
    /// `(hostname-as-written, port-string)` from `_hostinfo`.
    fn hostinfo(&self) -> (&str, Option<&str>) {
        let hostinfo = self.netloc.rsplit_once('@').map_or(self.netloc.as_str(), |(_, h)| h);
        let (host, port) = if let Some((_, bracketed)) = hostinfo.split_once('[') {
            let (h, after) = bracketed.split_once(']').unwrap_or((bracketed, ""));
            let p = after.split_once(':').map_or("", |(_, p)| p);
            (h, p)
        } else {
            hostinfo.split_once(':').unwrap_or((hostinfo, ""))
        };
        (host, (!port.is_empty()).then_some(port))
    }

    /// `.hostname`: lower-cased host, `None` when empty (a `%zone` keeps its case).
    pub fn hostname(&self) -> Option<String> {
        let (host, _) = self.hostinfo();
        if host.is_empty() {
            return None;
        }
        Some(match host.split_once('%') {
            Some((h, z)) => format!("{}%{z}", h.to_lowercase()),
            None => host.to_lowercase(),
        })
    }

    /// `.port`: `Ok(None)` when absent, an error where the reference implementation rejects the value.
    pub fn port(&self) -> Result<Option<u32>, UrlError> {
        match self.hostinfo().1 {
            None => Ok(None),
            Some(p) => {
                if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) {
                    let n: u64 = p.parse().unwrap_or(u64::MAX);
                    if n > 65535 {
                        Err(UrlError("Port out of range 0-65535"))
                    } else {
                        Ok(Some(n as u32))
                    }
                } else {
                    Err(UrlError("Port could not be cast to integer value"))
                }
            }
        }
    }

    /// True when `.username` is not `None`, i.e. the netloc contains `@`.
    pub fn has_userinfo(&self) -> bool {
        self.netloc.contains('@')
    }

    /// `netloc.rsplit('@', 1)[-1]`.
    pub fn host_without_userinfo(&self) -> &str {
        self.netloc.rsplit_once('@').map_or(self.netloc.as_str(), |(_, h)| h)
    }
}

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'~')
}

/// `quote(s, safe='')`.
pub fn quote(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if is_unreserved(b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// `quote(s, safe=...)` with an explicit safe set (the original's default safe set is `/`).
pub fn quote_safe(s: &str, safe: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if is_unreserved(b) || (b < 128 && safe.contains(b as char)) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// `quote_plus(s)` (safe = '').
pub fn quote_plus(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if is_unreserved(b) {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// `unquote(s)` with UTF-8 and `errors='replace'`.
pub fn unquote(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let h = |c: u8| (c as char).to_digit(16);
            if let (Some(a), Some(c)) = (h(b[i + 1]), h(b[i + 2])) {
                out.push((a * 16 + c) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `parse_qsl(qs, keep_blank_values=True)`.
pub fn parse_qsl(qs: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for part in qs.split('&') {
        if part.is_empty() {
            continue;
        }
        let (name, value) = part.split_once('=').unwrap_or((part, ""));
        out.push((unquote(&name.replace('+', " ")), unquote(&value.replace('+', " "))));
    }
    out
}

/// `urlencode(pairs)` for str keys and values.
pub fn urlencode(pairs: &[(String, String)]) -> String {
    pairs.iter().map(|(k, v)| format!("{}={}", quote_plus(k), quote_plus(v))).collect::<Vec<_>>().join("&")
}
