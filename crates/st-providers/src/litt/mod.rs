//! LITT Live (formerly Dash Radio): celebrity and DJ-curated live stations through Dash's keyless web API.
//!
//! One request lists every station with a free stream and a logo; categories are the genres. The list is kept
//! in a per-provider snapshot so the category call and the station calls share one fetch until a Reload
//! invalidates it. The `premium_stream_url` is the subscriber-only feed; this provider uses the free `stream_url`.

use serde_json::Value;
use st_core::compat::{py_str, py_truthy};
use st_core::Row;
use st_host::{CallContext, Priority, Provider, ProviderError, ProviderMeta, ProviderResult, Snapshots};
use std::time::Duration;

pub const ID: &str = "litt";
const ALL: &str = "\u{2605} All Stations";

pub struct Litt {
    api: String,
    snap: Snapshots<Vec<Row>>,
}

impl Litt {
    pub fn new() -> Litt {
        Litt { api: "https://web-api.dash-api.com/v1/stations".into(), snap: Snapshots::new() }
    }

    pub fn with_url(url: &str) -> Litt {
        Litt { api: url.into(), snap: Snapshots::new() }
    }

    fn load(&self, ctx: &CallContext) -> ProviderResult<Vec<Row>> {
        let origin = "litt::load";
        let (generation, cached, current) = self.snap.read("stations");
        if current {
            if let Some(c) = cached {
                return Ok(c);
            }
        }
        let mut o = ctx.request();
        o.timeout = Duration::from_secs(20);
        let fetched = ctx.http.get_json(&self.api, &o).map_err(|e| ProviderError::from_net(e, origin));
        let stations: Vec<Value> = match fetched {
            Err(e) => {
                if let Some(newer) = self.snap.after_error("stations", generation) {
                    return Ok(newer);
                }
                return Err(e);
            }
            Ok(d) => match &d {
                Value::Null => Vec::new(),
                Value::Object(m) => match m.get("data") {
                    Some(Value::Object(dm)) => match dm.get("stations") {
                        Some(Value::Array(a)) => a.clone(),
                        Some(v) if !py_truthy(v) => Vec::new(),
                        Some(Value::Object(m)) => m.keys().map(|k| Value::String(k.clone())).collect(),
                        _ => Vec::new(),
                    },
                    _ => Vec::new(),
                },
                _ => return Err(ProviderError::new("AttributeError", "response has no attribute 'get'", origin)),
            },
        };
        let mut rows = Vec::new();
        for s in &stations {
            let Some(o) = s.as_object() else {
                return Err(ProviderError::new("AttributeError", "station has no attribute 'get'", origin));
            };
            if o.get("enabled") == Some(&Value::Bool(false)) {
                continue;
            }
            let pick = |a: &str, b: &str| -> String {
                o.get(a).filter(|x| py_truthy(x)).or_else(|| o.get(b).filter(|x| py_truthy(x))).map(py_str).unwrap_or_default()
            };
            let url = pick("stream_url", "recovery_stream_url");
            if url.is_empty() {
                continue;
            }
            let text = |k: &str| o.get(k).filter(|x| py_truthy(x)).map(py_str).unwrap_or_default();
            let mut r = Row::make(&pick("name", "short_name"), &url);
            r.homepage = "https://littlive.com/".into();
            r.genre = { let g = text("genre"); if g.is_empty() { "Other".into() } else { g } };
            r.description = text("description");
            r.favicon = pick("medium_logo_url", "square_logo_url");
            r.format = "audio/mpeg".into();
            r.listformat = "url".into();
            rows.push(r);
        }
        Ok(self.snap.publish("stations", generation, rows))
    }
}

impl Default for Litt {
    fn default() -> Self {
        Litt::new()
    }
}

impl Provider for Litt {
    fn meta(&self) -> ProviderMeta {
        let mut m = ProviderMeta::new(ID, "LITT Live");
        m.set_fields(&["genre", "format", "description"]);
        m.description = "LITT Live (Dash Radio) \u{2014} celebrity & DJ-curated live stations.".into();
        m.homepage = "https://littlive.com/".into();
        m.priority = Priority::Standard;
        m.icon_emoji = Some("\u{1F525}".into());
        m.category_pins = vec![ALL.into()];
        m.all_category = Some(ALL.into());
        m
    }

    fn invalidate_cache(&self) {
        self.snap.invalidate();
    }

    fn update_categories(&self, ctx: &CallContext) -> ProviderResult<Vec<String>> {
        let rows = self.load(ctx)?;
        let mut genres: Vec<String> = rows.iter().map(|r| r.genre.clone()).filter(|g| !g.is_empty()).collect();
        genres.sort();
        genres.dedup();
        let mut out = vec![ALL.to_string()];
        out.extend(genres);
        Ok(out)
    }

    fn update_streams(&self, ctx: &CallContext, category: &str, search: Option<&str>) -> ProviderResult<Vec<Row>> {
        let mut rows = self.load(ctx)?;
        if category != ALL {
            rows.retain(|r| r.genre == category);
        }
        if let Some(q) = search.filter(|s| !s.is_empty()).map(str::to_lowercase) {
            rows.retain(|r| r.title.to_lowercase().contains(&q) || r.genre.to_lowercase().contains(&q));
        }
        Ok(rows)
    }
}

#[cfg(test)]
mod tests;
