//! SomaFM: curated, commercial-free radio, from the live `channels.json` feed.
//!
//! The channel list is cached in a per-provider snapshot (categories and stations share one fetch until Reload).
//! Replicated quirks: the category filter is a case-sensitive *prefix* match of the whole `genre` string (category
//! `Rock` also matches `Rock|Indie` and `Rockabilly`); a channel without a playlist gets an empty URL and the host
//! rejects it; the best playlist is the highest `quality` (highest > high > low) with `mp3` winning ties.

use serde_json::Value;
use st_core::compat::{py_str, py_truthy};
use st_core::{to_count, ExtraColumn, ExtraKind, ExtraValue, Row};
use st_host::{CallContext, Priority, Provider, ProviderError, ProviderMeta, ProviderResult, Snapshots};

pub const ID: &str = "somafm";

pub struct SomaFm {
    feed: String,
    snap: Snapshots<Vec<Value>>,
}

impl SomaFm {
    pub fn new() -> SomaFm {
        SomaFm { feed: "https://somafm.com/channels.json".into(), snap: Snapshots::new() }
    }

    pub fn with_url(url: &str) -> SomaFm {
        SomaFm { feed: url.into(), snap: Snapshots::new() }
    }

    fn fetch(&self, ctx: &CallContext) -> ProviderResult<Vec<Value>> {
        let origin = "somafm::fetch";
        let (generation, cached, current) = self.snap.read("channels");
        if current {
            if let Some(c) = cached {
                return Ok(c);
            }
        }
        let got = ctx.http.get_json(&self.feed, &ctx.request()).map_err(|e| ProviderError::from_net(e, origin));
        let channels = match got {
            Err(e) => {
                if let Some(newer) = self.snap.after_error("channels", generation) {
                    return Ok(newer);
                }
                return Err(e);
            }
            Ok(Value::Object(m)) => match m.get("channels") {
                None => Vec::new(),
                Some(Value::Array(a)) => a.clone(),
                Some(_) => return Err(ProviderError::new("TypeError", "channels is not a list", origin)),
            },
            Ok(_) => return Err(ProviderError::new("AttributeError", "feed has no attribute 'get'", origin)),
        };
        Ok(self.snap.publish("channels", generation, channels))
    }

    /// The highest-quality playlist `(url, mime)`.
    fn best_playlist(ch: &Value, origin: &str) -> ProviderResult<(String, String)> {
        let pls: Vec<&Value> = match ch.get("playlists") {
            None => Vec::new(),
            Some(Value::Array(a)) => a.iter().collect(),
            Some(_) => return Err(ProviderError::new("TypeError", "playlists is not iterable", origin)),
        };
        for p in &pls {
            if !p.is_object() {
                return Err(ProviderError::new("AttributeError", "playlist has no attribute 'get'", origin));
            }
        }
        let rank = |p: &Value| match p.get("quality").and_then(Value::as_str) {
            Some("highest") => 3,
            Some("high") => 2,
            Some("low") => 1,
            _ => 0,
        };
        let key = |p: &Value| (rank(p), (p.get("format").and_then(Value::as_str) == Some("mp3")) as u8);
        let mut sorted = pls;
        sorted.sort_by(|a, b| key(b).cmp(&key(a))); // stable, highest first
        let Some(top) = sorted.first() else { return Ok((String::new(), String::new())) };
        let url = top.get("url").map(py_str_or_empty).unwrap_or_default();
        let mime = match top.get("format").and_then(Value::as_str) {
            Some("mp3") => "audio/mpeg",
            Some("aac") | Some("aacp") => "audio/aac",
            _ => "audio/mpeg",
        };
        Ok((url, mime.into()))
    }
}

fn py_str_or_empty(v: &Value) -> String {
    if v.is_null() { String::new() } else { py_str(v) }
}

impl Default for SomaFm {
    fn default() -> Self {
        SomaFm::new()
    }
}

impl Provider for SomaFm {
    fn meta(&self) -> ProviderMeta {
        let mut m = ProviderMeta::new(ID, "SomaFM");
        m.set_fields(&["genre", "format", "listeners", "description", "playing"]);
        m.description = "Listener-supported, commercial-free, underground/independent radio.".into();
        m.homepage = "https://somafm.com/".into();
        m.priority = Priority::Standard;
        m.category_pins = vec!["All".into()];
        m.all_category = Some("All".into());
        m.extra_columns = vec![ExtraColumn { label: "DJ".into(), key: "dj".into(), kind: ExtraKind::Text, shown: false }];
        m
    }

    fn invalidate_cache(&self) {
        self.snap.invalidate();
    }

    fn update_categories(&self, ctx: &CallContext) -> ProviderResult<Vec<String>> {
        let origin = "somafm::update_categories";
        let mut genres = Vec::new();
        for c in self.fetch(ctx)? {
            let Some(o) = c.as_object() else {
                return Err(ProviderError::new("AttributeError", "channel has no attribute 'get'", origin));
            };
            if let Some(g) = o.get("genre").filter(|g| py_truthy(g)) {
                let Value::String(g) = g else {
                    return Err(ProviderError::new("AttributeError", "genre has no attribute 'split'", origin));
                };
                genres.push(g.split('|').next().unwrap_or("").to_string());
            }
        }
        genres.sort();
        genres.dedup();
        let mut out = vec!["All".to_string()];
        out.extend(genres);
        Ok(out)
    }

    fn update_streams(&self, ctx: &CallContext, category: &str, search: Option<&str>) -> ProviderResult<Vec<Row>> {
        let origin = "somafm::update_streams";
        let q = search.filter(|s| !s.is_empty()).map(str::to_lowercase);
        let mut rows = Vec::new();
        for c in self.fetch(ctx)? {
            let Some(o) = c.as_object() else {
                return Err(ProviderError::new("AttributeError", "channel has no attribute 'get'", origin));
            };
            let genre_v = o.get("genre").cloned().unwrap_or(Value::String(String::new()));
            if !matches!(category, "All" | "") {
                match &genre_v {
                    Value::String(g) => {
                        if !g.starts_with(category) {
                            continue;
                        }
                    }
                    _ => return Err(ProviderError::new("AttributeError", "genre has no attribute 'startswith'", origin)),
                }
            }
            let genre = match &genre_v {
                Value::String(s) => s.clone(),
                other => py_str_or_empty(other),
            };
            let get_text = |k: &str| -> ProviderResult<String> {
                match o.get(k) {
                    None => Ok(String::new()),
                    Some(Value::String(s)) => Ok(s.clone()),
                    Some(_) => Err(ProviderError::new("TypeError", "can only concatenate str", origin)),
                }
            };
            let title = get_text("title")?;
            let description = get_text("description")?;
            if let Some(q) = &q {
                if !format!("{title}{description}").to_lowercase().contains(q) {
                    continue;
                }
            }
            let (url, mime) = Self::best_playlist(&c, origin)?;
            let id = match o.get("id") {
                None => String::new(),
                Some(Value::String(s)) => s.clone(),
                Some(_) => return Err(ProviderError::new("TypeError", "can only concatenate str", origin)),
            };
            let mut r = Row::make(&title, &url);
            r.homepage = format!("https://somafm.com/{id}/");
            r.favicon = o.get("image").map(py_str_or_empty).unwrap_or_default();
            r.genre = genre;
            r.description = description;
            r.listeners = to_count(o.get("listeners").filter(|x| py_truthy(x)));
            r.format = mime;
            r.listformat = "pls".into();
            if let Some(Value::String(t)) = o.get("lastPlaying") {
                r.playing = t.clone();
            }
            if let Some(Value::String(d)) = o.get("dj") {
                r.extra.push(("dj".into(), ExtraValue::Text(d.clone())));
            }
            rows.push(r);
        }
        Ok(rows)
    }
}

#[cfg(test)]
mod tests;
