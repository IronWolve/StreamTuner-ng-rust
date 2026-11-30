//! The public-address gate and the resolver that enforces it (plan 9.6, S7).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::NextTimeout;

fn public_v4(a: Ipv4Addr) -> bool {
    let o = a.octets();
    !(a.is_loopback()
        || o[0] == 10
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 100 && (64..=127).contains(&o[1]))
        || (o[0] == 169 && o[1] == 254)
        || o[0] == 0
        || o[0] >= 240
        || a.is_multicast()
        || a.is_broadcast())
}

fn public_v6(a: Ipv6Addr) -> bool {
    let s = a.segments();
    if a.is_loopback() || a.is_unspecified() || a.is_multicast() {
        return false;
    }
    if s[0] & 0xfe00 == 0xfc00 || s[0] & 0xffc0 == 0xfe80 {
        return false; // fc00::/7 unique local, fe80::/10 link local
    }
    if let Some(v4) = a.to_ipv4_mapped() {
        return public_v4(v4);
    }
    // NAT64: 64:ff9b::/96 (well known) carries an IPv4 address in the last 32 bits; a translator would deliver the
    // request to that address. 64:ff9b:1::/48 is for an operator's own translators (the address can sit in other bit
    // positions there), never a public destination, so all of it is refused.
    if s[0] == 0x64 && s[1] == 0xff9b {
        if s[2] == 1 {
            return false;
        }
        if s[2] == 0 && s[3..6] == [0, 0, 0] {
            return public_v4(Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8));
        }
    }
    // 6to4 (2002::/16) embeds an IPv4 address in bits 16..48
    if s[0] == 0x2002 {
        return public_v4(Ipv4Addr::new((s[1] >> 8) as u8, s[1] as u8, (s[2] >> 8) as u8, s[2] as u8));
    }
    // Teredo (2001:0000::/32): the client address is the bitwise inverse of the last 32 bits
    if s[0] == 0x2001 && s[1] == 0 {
        return public_v4(Ipv4Addr::new(!(s[6] >> 8) as u8, !s[6] as u8, !(s[7] >> 8) as u8, !s[7] as u8));
    }
    true
}

/// True when the address is a public unicast address.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => public_v4(a),
        IpAddr::V6(a) => public_v6(a),
    }
}

/// Resolves with the system resolver, then keeps only public addresses (unless `allow_all`).
/// The connection goes to the vetted address while the URL host is kept for SNI and `Host`.
pub struct GateResolver {
    inner: DefaultResolver,
    pub allow_all: bool,
    cache: Mutex<HashMap<String, (Instant, Vec<SocketAddr>)>>,
}

impl std::fmt::Debug for GateResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GateResolver").field("allow_all", &self.allow_all).finish()
    }
}

pub const GATE_MESSAGE: &str = "Automatic directory/artwork requests require a public network address";

const MAX_DNS: usize = 16;
static DNS_ACTIVE: AtomicUsize = AtomicUsize::new(0);

struct DnsSlot;

impl Drop for DnsSlot {
    fn drop(&mut self) {
        DNS_ACTIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

fn resolve_bounded(uri: &ureq::http::Uri, config: &ureq::config::Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
    use ureq::unversioned::transport::time::Duration as RequestDuration;
    DNS_ACTIVE.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n < MAX_DNS).then_some(n+1))
        .map_err(|_| ureq::Error::Timeout(timeout.reason))?;
    let slot = DnsSlot;
    let resolver = DefaultResolver::default();
    let RequestDuration::Exact(wait) = timeout.after else { return resolver.resolve(uri, config, timeout) };
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    let (uri, config) = (uri.clone(), config.clone());
    std::thread::Builder::new().name("dns-lookup".into()).spawn(move || {
        let _slot = slot;
        let answer = resolver.resolve(&uri, &config, NextTimeout::default());
        let _ = send.send(answer);
    })?;
    receive.recv_timeout(wait).map_err(|e| match e {
        std::sync::mpsc::RecvTimeoutError::Timeout => ureq::Error::Timeout(timeout.reason),
        std::sync::mpsc::RecvTimeoutError::Disconnected => ureq::Error::Io(std::io::Error::other("DNS worker stopped")),
    })?
}

impl GateResolver {
    pub fn new(allow_all: bool) -> GateResolver {
        GateResolver { inner: DefaultResolver::default(), allow_all, cache: Mutex::new(HashMap::new()) }
    }
}

impl Resolver for GateResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        // The stored addresses carry the port of the first lookup, so the key needs the port the request will really use.
        let port = uri.port_u16().unwrap_or(match uri.scheme_str() {
            Some("http") => 80,
            Some("https") => 443,
            _ => 0,
        });
        let key = format!("{}:{}", uri.host().unwrap_or(""), port);
        if let Some((at, addrs)) = self.cache.lock().unwrap().get(&key) {
            if at.elapsed() < Duration::from_secs(30) {
                let mut out = self.inner.empty();
                for a in addrs.iter().take(16) {
                    out.push(*a);
                }
                if !out.is_empty() {
                    return Ok(out);
                }
            }
        }
        let all = resolve_bounded(uri, config, timeout)?;
        let vetted: Vec<SocketAddr> = all.iter().copied().filter(|a| self.allow_all || is_public_ip(a.ip())).collect();
        if vetted.is_empty() {
            return Err(ureq::Error::Io(std::io::Error::new(std::io::ErrorKind::PermissionDenied, GATE_MESSAGE)));
        }
        let mut out = self.inner.empty();
        for a in vetted.iter().take(16) {
            out.push(*a);
        }
        let mut c = self.cache.lock().unwrap();
        if c.len() >= 256 && !c.contains_key(&key) {
            c.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(30));
            if c.len() >= 256 {
                if let Some(old) = c.iter().min_by_key(|(_, (at, _))| *at).map(|(key, _)| key.clone()) {
                    c.remove(&old);
                }
            }
        }
        c.insert(key, (Instant::now(), vetted));
        Ok(out)
    }
}

#[cfg(test)]
include!("gate.tests.rs");
