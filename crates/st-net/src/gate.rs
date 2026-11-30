//! The public-address gate and the resolver that enforces it (plan 9.6, S7).

use crate::dns::{current_context, Failure, LOOKUPS};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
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
        || (o[0] == 192 && o[1] == 0 && (o[2] == 0 || o[2] == 2))
        || (o[0] == 198 && (18..=19).contains(&o[1]))
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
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
    if s[0] & 0xfe00 == 0xfc00 || s[0] & 0xffc0 == 0xfe80 || s[0] & 0xffc0 == 0xfec0 {
        return false; // fc00::/7 unique local, fe80::/10 link local, fec0::/10 deprecated site local
    }
    if (s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0) || (s[0] == 0x2001 && s[1] == 0x0db8) {
        return false; // 100::/64 discard-only, 2001:db8::/32 documentation
    }
    if s[0..6] == [0, 0, 0, 0, 0, 0] {
        return false; // ::/96 deprecated IPv4-compatible
    }
    if s[0..6] == [0, 0, 0, 0, 0xffff, 0] {
        // ::ffff:0:0:0/96 SIIT IPv4-translated carries an IPv4 address in the last 32 bits
        return public_v4(Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8));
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

/// The system resolver's answer, through the shared bounded lookups.
fn resolve_bounded(key: &str, uri: &ureq::http::Uri, config: &ureq::config::Config, timeout: NextTimeout) -> Result<Vec<SocketAddr>, ureq::Error> {
    use ureq::unversioned::transport::time::Duration as RequestDuration;
    let wait = match timeout.after {
        RequestDuration::Exact(wait) => Some(wait),
        RequestDuration::NotHappening => None,
    };
    let ctx = current_context();
    let (uri, config) = (uri.clone(), config.clone());
    let lookup = move || match DefaultResolver::default().resolve(&uri, &config, NextTimeout::default()) {
        Ok(found) => Ok(found.iter().copied().collect()),
        Err(ureq::Error::HostNotFound) => Err(Failure::HostNotFound),
        Err(e) => Err(Failure::Other(e.to_string())),
    };
    LOOKUPS.resolve_with(key, wait, ctx.background, ctx.cancel.as_ref(), lookup).map_err(|failure| match failure {
        Failure::TimedOut => ureq::Error::Timeout(timeout.reason),
        Failure::Cancelled => ureq::Error::Io(std::io::Error::new(std::io::ErrorKind::Interrupted, "request cancelled")),
        Failure::HostNotFound => ureq::Error::HostNotFound,
        Failure::Other(text) => ureq::Error::Io(std::io::Error::other(text)),
    })
}

impl GateResolver {
    pub fn new(allow_all: bool) -> GateResolver {
        GateResolver { inner: DefaultResolver::default(), allow_all, cache: Mutex::new(HashMap::new()) }
    }

    #[cfg(test)]
    pub(crate) fn cache_len(&self) -> usize {
        self.cache.lock().unwrap().len()
    }
}

/// Lightweight cloneable adapter so every agent of an `HttpService` shares one `GateResolver` and DNS cache.
#[derive(Debug, Clone)]
pub(crate) struct SharedGateResolver(pub(crate) Arc<GateResolver>);

impl Resolver for SharedGateResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        self.0.resolve(uri, config, timeout)
    }

    fn empty(&self) -> ResolvedSocketAddrs {
        self.0.empty()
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
        let all = resolve_bounded(&key, uri, config, timeout)?;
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
