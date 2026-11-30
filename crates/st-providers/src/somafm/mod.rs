//! SomaFM: curated, commercial-free radio, from the live `channels.json` feed.
//!
//! The channel list is cached in a per-provider snapshot (categories and stations share one fetch until Reload).
//! Replicated quirks: the category filter is a case-sensitive *prefix* match of the whole `genre` string (category
//! `Rock` also matches `Rock|Indie` and `Rockabilly`); a channel without a playlist gets an empty URL and the host
//! rejects it; the best playlist is the highest `quality` (highest > high > low) with `mp3` winning ties.

use serde_json::Value;
use st_core::compat::{value_text, is_truthy};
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
        self.snap.get_or_load("channels", ctx, || {
            let payload = ctx.http.get_json(&self.feed, &ctx.request()).map_err(|e| ProviderError::from_net(e, origin))?;
            let Value::Object(mut payload) = payload else {
                return Err(ProviderError::new("AttributeError", "feed has no attribute 'get'", origin));
            };
            match payload.shift_remove("channels") {
                Some(Value::Array(channels)) => Ok(channels),
                _ => Err(ProviderError::new("TypeError", "channels is missing or not a list", origin)),
            }
        })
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
        let url = top.get("url").map(text_or_empty).unwrap_or_default();
        let mime = match top.get("format").and_then(Value::as_str) {
            Some("mp3") => "audio/mpeg",
            Some("aac") | Some("aacp") => "audio/aac",
            _ => "audio/mpeg",
        };
        Ok((url, mime.into()))
    }
}

/// The formats a channel is offered in, each named once, in the feed's order.
fn stream_labels(channel: &Value) -> String {
    let mut labels: Vec<&str> = Vec::new();
    for playlist in channel.get("playlists").and_then(Value::as_array).into_iter().flatten() {
        let label = match playlist.get("format").and_then(Value::as_str) {
            Some("mp3") => "MP3",
            Some("aac") => "AAC",
            Some("aacp") => "AAC+",
            _ => continue,
        };
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    labels.join(", ")
}

/// `YYYY-MM-DD` (UTC) of a moment in seconds since 1970; empty outside the years 1 to 9999.
fn utc_day(seconds: i64) -> String {
    // civil date from a day count, with years that start in March so the leap day comes last
    let days = seconds.div_euclid(86_400).saturating_add(719_468);
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = era.saturating_mul(400).saturating_add(year_of_era + i64::from(month <= 2));
    if (1..=9999).contains(&year) { format!("{year:04}-{month:02}-{day:02}") } else { String::new() }
}

fn text_or_empty(v: &Value) -> String {
    if v.is_null() { String::new() } else { value_text(v) }
}

impl Default for SomaFm {
    fn default() -> Self {
        SomaFm::new()
    }
}

impl Provider for SomaFm {
    fn meta(&self) -> ProviderMeta {
        let mut m = ProviderMeta::new(ID, "SomaFM");
        m.set_fields(&["genre", "format", "listeners", "description", "playing", "homepage"]);
        m.description = "Listener-supported, commercial-free, underground/independent radio.".into();
        m.homepage = "https://somafm.com/".into();
        m.priority = Priority::Standard;
        m.category_pins = vec!["All".into()];
        m.all_category = Some("All".into());
        m.extra_columns = vec![
            ExtraColumn::new("DJ", "dj", ExtraKind::Text, false),
            ExtraColumn::new("Updated", "updated", ExtraKind::Date, false),
            ExtraColumn::new("Streams", "streams", ExtraKind::Text, false),
        ];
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
            if let Some(g) = o.get("genre").filter(|g| is_truthy(g)) {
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
                other => text_or_empty(other),
            };
            let get_text = |k: &str| -> ProviderResult<String> {
                match o.get(k) {
                    None => Ok(String::new()),
                    Some(Value::String(s)) => Ok(s.clone()),
                    // a null is a missing text; only a search, which joins the texts, fails on it as it always has
                    Some(Value::Null) if q.is_none() => Ok(String::new()),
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
            r.favicon = o.get("image").map(text_or_empty).unwrap_or_default();
            r.genre = genre;
            r.description = description;
            r.listeners = to_count(o.get("listeners").filter(|x| is_truthy(x)));
            r.format = mime;
            r.listformat = "pls".into();
            if let Some(Value::String(t)) = o.get("lastPlaying") {
                r.playing = t.clone();
            }
            if let Some(Value::String(d)) = o.get("dj") {
                r.extra.push(("dj".into(), ExtraValue::Text(d.clone())));
            }
            if let Some(at) = o.get("updated").and_then(st_core::row::lenient_int).and_then(|n| i64::try_from(n).ok()) {
                r.push_extra_text("updated", utc_day(at));
            }
            r.push_extra_text("streams", stream_labels(&c));
            rows.push(r);
        }
        Ok(rows)
    }
}

#[cfg(test)]
mod tests;
