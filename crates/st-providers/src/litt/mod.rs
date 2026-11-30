//! LITT Live (formerly Dash Radio): celebrity and DJ-curated live stations through Dash's keyless web API.
//!
//! One request lists every station with a free stream and a logo; categories are the genres. The list is kept
//! in a per-provider snapshot so the category call and the station calls share one fetch until a Reload
//! invalidates it. The `premium_stream_url` is the subscriber-only feed; this provider uses the free `stream_url`.

use serde_json::Value;
use st_core::compat::{value_text, is_truthy};
use st_core::{ExtraColumn, ExtraKind, Row};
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
        self.snap.get_or_load("stations", ctx, || self.fetch_stations(ctx))
    }

    fn fetch_stations(&self, ctx: &CallContext) -> ProviderResult<Vec<Row>> {
        let origin = "litt::load";
        let mut o = ctx.request();
        o.timeout = Duration::from_secs(20);
        let data = ctx.http.get_json(&self.api, &o).map_err(|e| ProviderError::from_net(e, origin))?;
        let Some(stations) = data.get("data").and_then(|d| d.get("stations")).and_then(Value::as_array) else {
            return Err(ProviderError::new("ValueError", "station directory is missing a station list", origin));
        };
        let mut rows = Vec::new();
        for s in stations {
            let Some(o) = s.as_object() else {
                return Err(ProviderError::new("AttributeError", "station has no attribute 'get'", origin));
            };
            if o.get("enabled") == Some(&Value::Bool(false)) {
                continue;
            }
            let pick = |a: &str, b: &str| -> String {
                o.get(a).filter(|x| is_truthy(x)).or_else(|| o.get(b).filter(|x| is_truthy(x))).map(value_text).unwrap_or_default()
            };
            let url = pick("stream_url", "recovery_stream_url");
            if url.is_empty() {
                continue;
            }
            let text = |k: &str| o.get(k).filter(|x| is_truthy(x)).map(value_text).unwrap_or_default();
            let mut r = Row::make(&pick("name", "short_name"), &url);
            let site = text("web_url");
            r.homepage = if site.starts_with("http://") || site.starts_with("https://") { site } else { "https://littlive.com/".into() };
            r.push_extra("curator", o.get("curator_name"));
            match o.get("tags") {
                Some(Value::Array(tags)) => {
                    let named: Vec<String> = tags.iter().filter(|t| t.is_string() || t.is_i64() || t.is_u64()).map(value_text).collect();
                    r.push_extra_text("tags", named.join(", "));
                }
                other => r.push_extra("tags", other),
            }
            r.genre = { let g = text("genre"); if g.is_empty() { "Other".into() } else { g } };
            r.description = text("description");
            r.favicon = pick("medium_logo_url", "square_logo_url");
            r.format = "audio/mpeg".into();
            r.listformat = "url".into();
            rows.push(r);
        }
        Ok(rows)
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
        m.set_fields(&["genre", "description", "homepage"]);
        m.description = "LITT Live (Dash Radio) \u{2014} celebrity & DJ-curated live stations.".into();
        m.homepage = "https://littlive.com/".into();
        m.priority = Priority::Standard;
        m.icon_emoji = Some("\u{1F525}".into());
        m.category_pins = vec![ALL.into()];
        m.all_category = Some(ALL.into());
        m.extra_columns = vec![ExtraColumn::new("Curator", "curator", ExtraKind::Text, true), ExtraColumn::new("Tags", "tags", ExtraKind::Text, true)];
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
