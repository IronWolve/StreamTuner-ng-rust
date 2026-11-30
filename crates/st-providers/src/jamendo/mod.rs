//! Jamendo: Creative-Commons music radios through the public Jamendo API.
//!
//! `radios/` lists about fifteen genre radios; each radio's continuous stream URL comes from
//! `radios/stream/?id=<id>` (one request per radio, eight in parallel). A radio whose stream request fails is
//! dropped silently and does not make the result partial; only a cancel or the deadline stops the whole call.
//! The API accepts a long-standing public client id (no sign-up); the literal below was read from the original
//! provider file and is not a credential of this project.

use serde_json::Value;
use st_core::compat::{value_text, is_truthy};
use st_core::{ExtraColumn, ExtraKind, Row};
use st_host::{fan_out, CallContext, Priority, Provider, ProviderError, ProviderMeta, ProviderResult};
use st_net::NetError;
use std::time::Duration;

pub const ID: &str = "jamendo";
/// Jamendo's public, keyless client id (read from the original provider file).
const CLIENT_ID: &str = "49daa4f5";

pub struct Jamendo {
    api: String,
}

impl Jamendo {
    pub fn new() -> Jamendo {
        Jamendo { api: "https://api.jamendo.com/v3.0".into() }
    }

    /// Point the provider at another base URL (tests use a local stub).
    pub fn with_base(api: &str) -> Jamendo {
        Jamendo { api: api.trim_end_matches('/').into() }
    }
}

impl Default for Jamendo {
    fn default() -> Self {
        Jamendo::new()
    }
}

fn first_text(v: &Value, key: &str) -> Option<String> {
    v.get(key).filter(|x| is_truthy(x)).map(value_text)
}

impl Provider for Jamendo {
    fn meta(&self) -> ProviderMeta {
        let mut m = ProviderMeta::new(ID, "Jamendo");
        m.set_fields(&[]);
        m.description = "Creative-Commons music radios \u{2014} free, artist-friendly.".into();
        m.homepage = "https://www.jamendo.com/".into();
        m.priority = Priority::Standard;
        m.icon_emoji = Some("\u{1F3B5}".into());
        m.extra_columns = vec![ExtraColumn::new("Radio ID", "radio_id", ExtraKind::Int, false), ExtraColumn::new("Type", "kind", ExtraKind::Text, false)];
        m
    }

    fn update_categories(&self, _ctx: &CallContext) -> ProviderResult<Vec<String>> {
        Ok(vec!["Radios".into()])
    }

    fn update_streams(&self, ctx: &CallContext, _category: &str, search: Option<&str>) -> ProviderResult<Vec<Row>> {
        let origin = "jamendo::update_streams";
        let mut o = ctx.request();
        o.timeout = Duration::from_secs(20);
        o.params = vec![("client_id".into(), CLIENT_ID.into()), ("format".into(), "json".into()), ("limit".into(), "200".into())];
        let data = ctx.http.get_json(&format!("{}/radios/", self.api), &o).map_err(|e| ProviderError::from_net(e, origin))?;
        // HTTP 200 with a failure header (a blocked client id, a rate limit) is a refusal, not an empty directory
        if let Some(head) = data.get("headers").filter(|h| h.is_object()) {
            let status = head.get("status").map(value_text).unwrap_or_else(|| "success".into());
            if !matches!(status.to_lowercase().as_str(), "success" | "ok") {
                let why = head.get("error_message").filter(|v| is_truthy(v)).or_else(|| head.get("code").filter(|v| is_truthy(v))).map(value_text).unwrap_or_else(|| "failed".into());
                let why: String = why.chars().take(120).collect();
                return Err(ProviderError::new("ValueError", &format!("Jamendo refused the request: {why}"), origin));
            }
        }
        let Some(radios) = data.get("results").and_then(Value::as_array) else {
            return Err(ProviderError::new("ValueError", "Directory response is missing its station list", origin));
        };
        let streams = fan_out(ctx, radios, 8, |rd| {
            let mut o = ctx.request();
            o.timeout = Duration::from_secs(12);
            let id = rd.get("id").map(value_text).unwrap_or_else(|| "None".into());
            o.params = vec![("client_id".into(), CLIENT_ID.into()), ("id".into(), id), ("format".into(), "json".into())];
            match ctx.http.get_json(&format!("{}/radios/stream/", self.api), &o) {
                Ok(s) => Ok(s.get("results").and_then(|r| r.as_array()).and_then(|a| a.first()).cloned().unwrap_or(Value::Object(Default::default()))),
                Err(NetError::Cancelled) => Err(ProviderError { text: "request cancelled".into(), origin: None }),
                Err(NetError::Deadline) => Err(ProviderError { text: "timed out".into(), origin: None }),
                // a missing stream just drops that radio
                Err(_) => Ok(Value::Object(Default::default())),
            }
        })?;
        let q = search.filter(|s| !s.is_empty()).map(str::to_lowercase);
        let mut rows = Vec::new();
        for (rd, res) in radios.iter().zip(streams.iter()) {
            if !rd.is_object() {
                return Err(ProviderError::new("AttributeError", "'str' object has no attribute 'get'", origin));
            }
            if !res.is_object() {
                return Err(ProviderError::new("AttributeError", "result entry has no attribute 'get'", origin));
            }
            let url = first_text(res, "stream").unwrap_or_default();
            let name = first_text(rd, "dispname").or_else(|| first_text(rd, "name")).unwrap_or_default();
            if url.is_empty() || name.is_empty() {
                continue;
            }
            if q.as_ref().is_some_and(|q| !name.to_lowercase().contains(q)) {
                continue;
            }
            let mut r = Row::make(&name, &url);
            r.genre = "Jamendo".into();
            r.favicon = first_text(rd, "image").or_else(|| first_text(res, "image")).unwrap_or_default();
            r.format = "audio/mpeg".into();
            r.listformat = "url".into();
            r.push_extra("radio_id", rd.get("id"));
            r.push_extra("kind", rd.get("type"));
            rows.push(r);
        }
        if !radios.is_empty() && rows.is_empty() && q.is_none() {
            return Err(ProviderError::new("ValueError", "Jamendo listed radios but none of their streams could be looked up", origin));
        }
        rows.sort_by_cached_key(|r| r.title.to_lowercase());
        Ok(rows)
    }
}

#[cfg(test)]
mod tests;
