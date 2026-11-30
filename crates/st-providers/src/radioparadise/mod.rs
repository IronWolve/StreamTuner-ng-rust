//! Radio Paradise: every channel at every quality (the listener picks the bitrate and format).
//!
//! `list_chan` lists the DJ-curated channels; Radio 2050 is a real channel it omits, so it is appended here.
//! Stream paths: the main mix uses `aac-32 aac-64 aac-128 mp3-192 aac-320 flacm`; other channels use
//! `<slug>-<quality>` and `<slug>-flacm`; Serenity offers only 64k AAC+ (the bare slug) and FLAC (`serenity-flac`).
//! Each channel/quality pair is its own row titled `<channel> \u{2014} <label>`.

use serde_json::Value;
use st_core::compat::{value_text, is_truthy, strip};
use st_core::{ExtraColumn, ExtraKind, ExtraValue, to_count, Row};
use st_host::{CallContext, Priority, Provider, ProviderError, ProviderMeta, ProviderResult};
use std::time::Duration;

pub const ID: &str = "radioparadise";
const STREAM: &str = "https://stream.radioparadise.com/";

/// (label, MIME type, quality key)
const QUALITIES: [(&str, &str, &str); 6] = [
    ("32k AAC+", "audio/aac", "32"),
    ("64k AAC+", "audio/aac", "64"),
    ("128k AAC", "audio/aac", "128"),
    ("192k MP3", "audio/mpeg", "192"),
    ("320k AAC", "audio/aac", "320"),
    ("FLAC", "audio/flac", "flac"),
];
const MAIN_PATH: [(&str, &str); 6] =
    [("32", "aac-32"), ("64", "aac-64"), ("128", "aac-128"), ("192", "mp3-192"), ("320", "aac-320"), ("flac", "flacm")];

pub struct RadioParadise {
    list: String,
}

impl RadioParadise {
    pub fn new() -> RadioParadise {
        RadioParadise { list: "https://api.radioparadise.com/api/list_chan?list_type=json".into() }
    }

    pub fn with_url(url: &str) -> RadioParadise {
        RadioParadise { list: url.into() }
    }
}

impl Default for RadioParadise {
    fn default() -> Self {
        RadioParadise::new()
    }
}

impl Provider for RadioParadise {
    fn meta(&self) -> ProviderMeta {
        let mut m = ProviderMeta::new(ID, "Radio Paradise");
        m.set_fields(&["bitrate", "format", "listeners"]);
        m.extra_columns = vec![
            ExtraColumn { label: "Quality".into(), key: "quality".into(), kind: ExtraKind::Text, shown: true },
            ExtraColumn { label: "Channel".into(), key: "rp_channel".into(), kind: ExtraKind::Int, shown: false },
            ExtraColumn { label: "Type".into(), key: "kind".into(), kind: ExtraKind::Text, shown: false },
        ];
        m.description = "Hand-curated, listener-supported radio \u{2014} every channel & quality.".into();
        m.homepage = "https://radioparadise.com/".into();
        m.priority = Priority::Standard;
        m.icon_emoji = Some("\u{1F3B5}".into());
        m
    }

    fn update_categories(&self, _ctx: &CallContext) -> ProviderResult<Vec<String>> {
        Ok(vec!["Channels".into()])
    }

    fn update_streams(&self, ctx: &CallContext, _category: &str, search: Option<&str>) -> ProviderResult<Vec<Row>> {
        let origin = "radioparadise::update_streams";
        let mut o = ctx.request();
        o.timeout = Duration::from_secs(15);
        let data = ctx.http.get_json(&self.list, &o).map_err(|e| ProviderError::from_net(e, origin))?;
        // a payload that is not a list leaves only the always-appended channel
        let mut chans: Vec<Value> = match data {
            Value::Array(a) => a,
            _ => Vec::new(),
        };
        chans.push(serde_json::json!({"chan": "2050", "slug": "radio2050", "title": "Radio 2050"}));
        let q = search.filter(|s| !s.is_empty()).map(str::to_lowercase);
        let mut rows = Vec::new();
        for c in &chans {
            let Some(c) = c.as_object() else {
                return Err(ProviderError::new("AttributeError", "channel has no attribute 'get'", origin));
            };
            let slug_v = c.get("slug").unwrap_or(&Value::Null);
            let slug = if is_truthy(slug_v) {
                match slug_v {
                    Value::String(s) => strip(s).to_string(),
                    _ => return Err(ProviderError::new("AttributeError", "object has no attribute 'strip'", origin)),
                }
            } else {
                String::new()
            };
            let ctitle = c.get("title").filter(|t| is_truthy(t)).map(value_text).unwrap_or_else(|| slug.clone());
            if slug.is_empty() {
                continue;
            }
            let is_main = c.get("chan").map(value_text).as_deref() == Some("0");
            let listeners = to_count(c.get("current_listeners").filter(|x| is_truthy(x)));
            for (label, mime, qk) in QUALITIES {
                if slug == "serenity" && qk != "64" && qk != "flac" {
                    continue;
                }
                let path = if is_main {
                    MAIN_PATH.iter().find(|(k, _)| *k == qk).map(|(_, p)| p.to_string()).unwrap_or_default()
                } else if slug == "serenity" {
                    if qk == "64" { "serenity".to_string() } else { "serenity-flac".to_string() }
                } else if qk == "flac" {
                    format!("{slug}-flacm")
                } else {
                    format!("{slug}-{qk}")
                };
                let title = format!("{ctitle} \u{2014} {label}");
                if q.as_ref().is_some_and(|q| !title.to_lowercase().contains(q)) {
                    continue;
                }
                let mut r = Row::make(&title, &format!("{STREAM}{path}"));
                r.listeners = listeners;
                r.bitrate = if qk.bytes().all(|b| b.is_ascii_digit()) { qk.parse().unwrap_or(0) } else { 0 };
                r.format = mime.into();
                r.favicon = c.get("image").filter(|x| is_truthy(x)).map(value_text).unwrap_or_default();
                r.listformat = "url".into();
                r.extra.push(("quality".into(), ExtraValue::Text((*label).into())));
                if let Some(n) = c.get("chan").and_then(st_core::row::lenient_int).and_then(|n| i64::try_from(n).ok()) {
                    r.extra.push(("rp_channel".into(), ExtraValue::Int(n)));
                }
                if let Some(k) = c.get("type").filter(|x| is_truthy(x)).map(value_text) {
                    if !k.is_empty() {
                        r.extra.push(("kind".into(), ExtraValue::Text(k)));
                    }
                }
                rows.push(r);
            }
        }
        rows.sort_by_cached_key(|r| r.title.to_lowercase());
        Ok(rows)
    }
}

#[cfg(test)]
mod tests;
