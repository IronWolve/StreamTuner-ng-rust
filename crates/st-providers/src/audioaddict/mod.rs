//! AudioAddict (the DI.FM family): one keyless API, six networks as the categories of a single provider.
//!
//! Subscriber playback needs a **listen key**. Channel lists and premium playlists come from `api.audioaddict.com`
//! without sending the key. Rows carry a tokenised `audioaddict://<domain>/<channel>` URL so the key is **never** written to
//! disk caches, favourites, history, CSV exports or the status bar; it is appended in memory at resolve time, and only to a
//! validated premium host of the row's own network. Endpoints: `https://api.audioaddict.com/v1/{net}/channels` (20 s) and
//! `.../v1/{net}/listen/{quality}/{channel}.pls` (8 s, 64 KiB). Off by default (`optional`).
//! Resolve rules (security relevant, all must hold): the row URL passes `valid_url(token)`; the key is non-empty after trim;
//! the first `File<N>=` line whose URL is `http(s)://prem<N>.<domain>/<one segment>` with the default port and no query or
//! fragment becomes `<stream>?<percent-encoded key>`.

use indexmap::IndexMap;
use serde_json::Value;
use st_core::compat::{is_truthy, strip};
use st_core::security::valid_url;
use st_core::urlparse::{quote, urlsplit};
use st_core::{ExtraColumn, ExtraKind, Row};
use st_host::{fan_out, CallContext, OptionSource, OptionSpec, Priority, Provider, ProviderError, ProviderMeta, ProviderResult};
use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;

pub const ID: &str = "audioaddict";
const SCHEME: &str = "audioaddict://";

/// (category label, network slug, stream domain)
const NETWORKS: [(&str, &str, &str); 6] = [
    ("DI.FM", "di", "di.fm"),
    ("RadioTunes", "radiotunes", "radiotunes.com"),
    ("JazzRadio", "jazzradio", "jazzradio.com"),
    ("RockRadio", "rockradio", "rockradio.com"),
    ("ClassicalRadio", "classicalradio", "classicalradio.com"),
    ("ZenRadio", "zenradio", "zenradio.com"),
];

/// How many mirrors resolved this session are remembered.
const KEPT_ADDRESSES: usize = 512;

/// `(?i)^File[1-9][0-9]*$` without regex overhead.
fn is_file_field(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 5
        && b[..4].eq_ignore_ascii_case(b"file")
        && matches!(b[4], b'1'..=b'9')
        && b[5..].iter().all(u8::is_ascii_digit)
}

/// `^prem[1-9][0-9]*\.<domain>$` without per-play regex compilation.
fn is_premium_host(host: &str, domain: &str) -> bool {
    let Some(rest) = host.strip_prefix("prem") else { return false };
    let Some(num) = rest.strip_suffix(domain).and_then(|s| s.strip_suffix('.')) else { return false };
    let b = num.as_bytes();
    !b.is_empty() && matches!(b[0], b'1'..=b'9') && b[1..].iter().all(u8::is_ascii_digit)
}

/// `^/[A-Za-z0-9_-]+$` without regex compilation.
fn is_valid_stream_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix('/') else { return false };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The saved quality choice, with anything unknown read as the default.
fn quality_of(options: &dyn OptionSource) -> String {
    options.get("audioaddict_quality").filter(|q| matches!(q.as_str(), "_hi" | "" | "_aac")).unwrap_or_else(|| "_hi".into())
}

/// option value -> (playlist quality, MIME type, bitrate)
fn quality_set(q: &str) -> (&'static str, &'static str, u32) {
    match q {
        "" => ("premium", "audio/aac", 128),
        "_aac" => ("premium_medium", "audio/aac", 64),
        _ => ("premium_high", "audio/mpeg", 320),
    }
}

pub struct AudioAddict {
    api: String,
    playlist_api: String,
    /// (token, quality) -> the stream address, without the key, that the playlist gave; oldest first.
    addresses: Mutex<IndexMap<(String, String), String>>,
}

impl AudioAddict {
    pub fn new() -> AudioAddict {
        AudioAddict::at("https://api.audioaddict.com/v1".into())
    }

    /// Tests: a local stub base replacing `https://api.audioaddict.com/v1`.
    pub fn with_base(base: &str) -> AudioAddict {
        AudioAddict::at(base.trim_end_matches('/').to_string())
    }

    fn at(api: String) -> AudioAddict {
        AudioAddict { playlist_api: api.clone(), api, addresses: Mutex::default() }
    }

    fn remember(&self, token: &str, quality: &str, address: &str) {
        let mut kept = self.addresses.lock().unwrap_or_else(|e| e.into_inner());
        let key = (token.to_string(), quality.to_string());
        kept.shift_remove(&key);
        kept.insert(key, address.to_string());
        while kept.len() > KEPT_ADDRESSES {
            kept.shift_remove_index(0);
        }
    }

    fn network_rows(&self, ctx: &CallContext, category: &str, net: &str, domain: &str, search: Option<&str>) -> ProviderResult<Vec<Row>> {
        let origin = "audioaddict::update_streams";
        let mut o = ctx.request();
        o.timeout = Duration::from_secs(20);
        let data = ctx.http.get_json(&format!("{}/{net}/channels", self.api), &o).map_err(|e| ProviderError::from_net(e, origin))?;
        let Value::Array(list) = data else {
            return Err(ProviderError::new("TypeError", "channel list is not iterable", origin));
        };
        let q = search.filter(|s| !s.is_empty()).map(str::to_lowercase);
        let mut rows = Vec::new();
        for c in &list {
            let Some(c) = c.as_object() else {
                return Err(ProviderError::new("AttributeError", "channel has no attribute 'get'", origin));
            };
            let Some(key) = c.get("key").filter(|k| is_truthy(k)) else { continue };
            let key = st_core::compat::value_text(key);
            let name = match c.get("name") {
                None => String::new(),
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) if q.is_none() => String::new(),
                Some(_) => return Err(ProviderError::new("TypeError", "can only concatenate str", origin)),
            };
            let desc = c.get("description").filter(|d| is_truthy(d)).map(st_core::compat::value_text).unwrap_or_default();
            if let Some(q) = &q {
                if !format!("{name} {desc}").to_lowercase().contains(q) {
                    continue;
                }
            }
            let mut fav = c.get("asset_url").filter(|a| is_truthy(a)).map(st_core::compat::value_text).unwrap_or_default();
            if fav.starts_with("//") {
                fav = format!("https:{fav}");
            }
            let fav = fav.replace("{?size}", "");
            let mut r = Row::make(&name, &format!("{SCHEME}{domain}/{key}"));
            r.genre = category.to_string();
            r.description = strip(&desc).to_string();
            r.favicon = fav;
            r.format = "audio/aac".into();
            r.listformat = "url".into();
            r.push_extra("director", c.get("channel_director"));
            let artists = c.get("artists").and_then(Value::as_array).into_iter().flatten().take(5);
            let names: Vec<String> = artists.filter_map(|a| a.get("name").filter(|n| is_truthy(n)).map(st_core::compat::value_text)).collect();
            r.push_extra_text("artists", names.join(", "));
            for (field, column) in [("created_at", "added"), ("updated_at", "updated")] {
                let day = c.get(field).and_then(Value::as_str).map(|t| st_core::compat::cut(t, 10)).unwrap_or_default();
                r.push_extra_text(column, day);
            }
            r.push_extra_text("channel_key", key);
            rows.push(r);
        }
        Ok(rows)
    }
}

impl Default for AudioAddict {
    fn default() -> Self {
        AudioAddict::new()
    }
}

impl Provider for AudioAddict {
    fn meta(&self) -> ProviderMeta {
        let mut m = ProviderMeta::new(ID, "AudioAddict");
        m.set_fields(&["description"]);
        m.description = "AudioAddict family \u{2014} DI.FM, RadioTunes, JazzRadio, RockRadio, ClassicalRadio, ZenRadio.".into();
        m.homepage = "https://www.audioaddict.com/".into();
        m.priority = Priority::Optional;
        m.has_search = true;
        m.needs_resolve = true;
        m.category_sort = false;
        m.icon_emoji = Some("\u{1F39A}".into());
        m.extra_columns = vec![
            ExtraColumn::new("Director", "director", ExtraKind::Text, true),
            ExtraColumn::new("Top artists", "artists", ExtraKind::Text, true),
            ExtraColumn::new("Added", "added", ExtraKind::Date, false),
            ExtraColumn::new("Updated", "updated", ExtraKind::Date, false),
            ExtraColumn::new("Channel key", "channel_key", ExtraKind::Text, false),
        ];
        m.options_spec = vec![
            OptionSpec::Choice {
                key: "audioaddict_quality".into(),
                label: "Bitrate".into(),
                default: "_hi".into(),
                choices: vec![("320 kbps MP3".into(), "_hi".into()), ("128 kbps AAC".into(), "".into()), ("64 kbps AAC".into(), "_aac".into())],
            },
            OptionSpec::Secret { key: "audioaddict_listen_key".into(), label: "Listen Key".into() },
        ];
        m
    }

    fn update_categories(&self, _ctx: &CallContext) -> ProviderResult<Vec<String>> {
        Ok(NETWORKS.iter().map(|(l, _, _)| l.to_string()).collect())
    }

    fn update_streams(&self, ctx: &CallContext, category: &str, search: Option<&str>) -> ProviderResult<Vec<Row>> {
        if let Some((label, net, domain)) = NETWORKS.iter().find(|(l, _, _)| *l == category) {
            return self.network_rows(ctx, label, net, domain, search);
        }
        // an all-sources search names no network: look through every network, side by side
        if search.filter(|s| !s.is_empty()).is_none() {
            return Ok(Vec::new());
        }
        let groups = fan_out(ctx, &NETWORKS, 6, |(label, net, domain)| self.network_rows(ctx, label, net, domain, search))?;
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        for group in groups {
            for row in group {
                if seen.insert(row.url.clone()) {
                    found.push(row);
                }
            }
        }
        Ok(found)
    }

    /// The mirror the playlist gave once the station has been resolved; until then the first premium mirror and the
    /// mount the network uses for the chosen quality.
    fn public_address(&self, url: &str, options: &dyn OptionSource) -> Option<String> {
        if !url.starts_with(SCHEME) || !valid_url(url, true, false, false) {
            return None;
        }
        let quality = quality_of(options);
        let kept = self.addresses.lock().unwrap_or_else(|e| e.into_inner()).get(&(url.to_string(), quality.clone())).cloned();
        if kept.is_some() {
            return kept;
        }
        let parsed = urlsplit(url).ok()?;
        let domain = parsed.hostname()?;
        let channel = parsed.path.trim_start_matches('/');
        let (prefix, suffix) = if matches!(domain.as_str(), "di.fm" | "radiotunes.com") {
            ("", quality.as_str())
        } else {
            let suffix = match quality.as_str() {
                "_hi" => "",
                "" => "_aac",
                _ => "_low",
            };
            (if domain == "zenradio.com" { "zr" } else { "" }, suffix)
        };
        Some(format!("http://prem1.{domain}/{prefix}{channel}{suffix}"))
    }

    fn resolve_url(&self, ctx: &CallContext, row: &Row) -> ProviderResult<Row> {
        let origin = "audioaddict::resolve_url";
        if !row.url.starts_with(SCHEME) {
            return Ok(row.clone());
        }
        if !valid_url(&row.url, true, false, false) {
            return Err(ProviderError::new("ValueError", "Invalid AudioAddict station", origin));
        }
        let parsed = urlsplit(&row.url).map_err(|_| ProviderError::new("ValueError", "Invalid AudioAddict station", origin))?;
        let domain = parsed.hostname().unwrap_or_default();
        let channel = parsed.path.trim_start_matches('/').to_string();
        let listen_key = strip(&ctx.options.get("audioaddict_listen_key").unwrap_or_default()).to_string();
        if listen_key.is_empty() {
            return Err(ProviderError::new("ValueError", "An AudioAddict subscriber listen key is required", origin));
        }
        let q = quality_of(ctx.options.as_ref());
        let (quality, mime, bitrate) = quality_set(&q);
        let net = NETWORKS.iter().find(|(_, _, d)| *d == domain).map(|(_, n, _)| *n).unwrap_or("di");
        let mut o = ctx.request();
        o.timeout = Duration::from_secs(8);
        o.max_bytes = 64 << 10;
        let url = format!("{}/{net}/listen/{quality}/{}.pls", self.playlist_api, quote(&channel));
        let playlist = ctx.http.get_text(&url, &o).map_err(|e| ProviderError::from_net(e, origin))?;
        for line in playlist.lines() {
            let Some((field, value)) = line.split_once('=') else { continue };
            if !is_file_field(strip(field)) {
                continue;
            }
            let stream = strip(value);
            if !valid_url(stream, false, false, false) {
                continue;
            }
            let Ok(p) = urlsplit(stream) else { continue };
            let default_port = if p.scheme == "http" { 80 } else { 443 };
            let port_ok = matches!(p.port(), Ok(None)) || p.port() == Ok(Some(default_port));
            if (p.scheme != "http" && p.scheme != "https")
                || !is_premium_host(&p.hostname().unwrap_or_default(), &domain)
                || !port_ok
                || !is_valid_stream_path(&p.path)
                || !p.query.is_empty()
                || !p.fragment.is_empty()
            {
                continue;
            }
            self.remember(&row.url, &q, stream);
            let mut out = row.clone();
            out.url = format!("{stream}?{}", quote(&listen_key));
            out.format = mime.into();
            out.bitrate = bitrate;
            return Ok(out);
        }
        Err(ProviderError::new("ValueError", "AudioAddict returned no valid premium stream for this station and quality", origin))
    }
}

#[cfg(test)]
mod tests;
