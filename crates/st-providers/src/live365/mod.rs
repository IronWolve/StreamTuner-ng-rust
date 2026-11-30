//! Live365: the full station directory, keyless, through the public sitemap.
//!
//! Live365's station API is token-gated, but `sitemap-main.xml` publicly lists every station page and each URL embeds
//! the mount id: `/station/<Name-Slug>-a<id>`. The sitemap is read once (about 5,400 stations): the name comes from the slug,
//! the stream is `streaming.live365.com/<id>` (played directly, ICY). The `listen` page server-renders a small *featured*
//! set; each featured stream is probed with a header-only request (`Icy-MetaData: 1`, 4 s, 12 in parallel) for richer
//! metadata. Replicated quirk: the probe has **no HTTP status check**, so a 4xx/5xx still yields a row built from the
//! response headers (`title = icy-name or <id>`, `bitrate` only when all digits); a failed probe skips the station, and a
//! featured set in which every probe failed is an error.
//! Endpoints: `https://live365.com/sitemap-main.xml` (25 s), `https://live365.com/listen` (15 s).

use regex::Regex;
use st_core::{ExtraColumn, ExtraKind, ExtraValue, Row};
use st_host::{fan_out, CallContext, Priority, Provider, ProviderError, ProviderMeta, ProviderResult};
use st_net::{NetError, BROWSER_UA};
use std::collections::BTreeSet;
use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Duration;

pub const ID: &str = "live365";
const TOP: &str = "\u{2605} Featured";
const ALL: &str = "All Stations";

pub struct Live365 {
    sitemap: String,
    listen: String,
    stream: String,
}

impl Live365 {
    pub fn new() -> Live365 {
        Live365 { sitemap: "https://live365.com/sitemap-main.xml".into(), listen: "https://live365.com/listen".into(), stream: "https://streaming.live365.com/".into() }
    }

    /// Tests: a local stub serving `/sitemap-main.xml`, `/listen` and the streams under one base.
    pub fn with_base(base: &str) -> Live365 {
        let b = base.trim_end_matches('/');
        Live365 { sitemap: format!("{b}/sitemap-main.xml"), listen: format!("{b}/listen"), stream: format!("{b}/") }
    }

    fn all_stations(&self, ctx: &CallContext) -> ProviderResult<Vec<Row>> {
        static LOC: OnceLock<Regex> = OnceLock::new();
        static STATION: OnceLock<Regex> = OnceLock::new();
        let loc_re = LOC.get_or_init(|| Regex::new(r"<loc>\s*([^<\s]+)\s*</loc>").unwrap());
        let st_re = STATION.get_or_init(|| Regex::new(r"/station/(.+)-(a\d+)/?$").unwrap());
        let mut o = ctx.request();
        o.headers = vec![("User-Agent".into(), BROWSER_UA.into())];
        o.timeout = Duration::from_secs(25);
        let xml = ctx.http.get_text(&self.sitemap, &o).map_err(|e| ProviderError::from_net(e, "live365::all_stations"))?;
        let mut seen = HashSet::new();
        let mut rows = Vec::new();
        for c in loc_re.captures_iter(&xml) {
            let loc = &c[1];
            let Some(m) = st_re.captures(loc) else { continue };
            let url = format!("{}{}", self.stream, &m[2]);
            if !seen.insert(url.clone()) {
                continue;
            }
            let name = m[1].replace('-', " ").split_whitespace().collect::<Vec<_>>().join(" ");
            let mut r = Row::make(if name.is_empty() { &m[2] } else { &name }, &url);
            r.homepage = loc.to_string();
            r.listformat = "url".into();
            r.extra.push(("live365_id".into(), ExtraValue::Text(m[2].to_string())));
            rows.push(r);
        }
        if rows.is_empty() {
            // the sitemap lists thousands of stations; one that lists none is a changed or blocked reply, not an empty directory
            return Err(ProviderError::new("ValueError", "Live365 sitemap lists no stations", "live365::all_stations"));
        }
        rows.sort_by_cached_key(|r| r.title.to_lowercase());
        Ok(rows)
    }

    fn probe(&self, ctx: &CallContext, sid: &str) -> ProviderResult<Option<Row>> {
        let url = format!("{}{sid}", self.stream);
        let mut o = ctx.request();
        o.headers = vec![("User-Agent".into(), BROWSER_UA.into()), ("Icy-MetaData".into(), "1".into())];
        o.timeout = Duration::from_secs(4);
        o.header_only = true;
        let resp = match ctx.http.request(&url, &o) {
            Ok(r) => r, // whatever the status: the headers make the row
            Err(NetError::Cancelled) => return Err(ProviderError { text: "request cancelled".into(), origin: None }),
            Err(NetError::Deadline) => return Err(ProviderError { text: "timed out".into(), origin: None }),
            Err(_) => return Ok(None), // a dead or blocked stream is just skipped
        };
        let h = |k: &str| resp.header(k).unwrap_or("").to_string();
        let br = h("icy-br").split(',').next().unwrap_or("").trim().to_string();
        let name = { let n = h("icy-name"); if n.is_empty() { sid.to_string() } else { n } };
        let mut r = Row::make(&name, &url);
        r.genre = h("icy-genre");
        r.homepage = h("icy-url");
        r.description = h("icy-description");
        r.extra.push(("live365_id".into(), ExtraValue::Text(sid.to_string())));
        r.bitrate = if !br.is_empty() && br.bytes().all(|b| b.is_ascii_digit()) { br.parse().unwrap_or(0) } else { 0 };
        r.format = { let c = h("content-type"); if c.is_empty() { "audio/mpeg".into() } else { c } };
        r.listformat = "url".into();
        Ok(Some(r))
    }

    fn featured(&self, ctx: &CallContext) -> ProviderResult<Vec<Row>> {
        static ID_RE: OnceLock<Regex> = OnceLock::new();
        let id_re = ID_RE.get_or_init(|| Regex::new(r"streaming\.live365\.com/([a-z0-9]+)").unwrap());
        let mut o = ctx.request();
        o.headers = vec![("User-Agent".into(), BROWSER_UA.into())];
        o.timeout = Duration::from_secs(15);
        let html = ctx.http.get_text(&self.listen, &o).map_err(|e| ProviderError::from_net(e, "live365::featured"))?;
        let ids: Vec<String> = id_re.captures_iter(&html).map(|c| c[1].to_string()).collect::<BTreeSet<_>>().into_iter().collect();
        if ids.is_empty() {
            return Err(ProviderError::new("ValueError", "Live365's page no longer lists stations in the expected form (the page changed)", "live365::featured"));
        }
        let mut rows: Vec<Row> = fan_out(ctx, &ids, 12, |sid| self.probe(ctx, sid))?.into_iter().flatten().collect();
        if rows.is_empty() {
            // not one probe got a reply: a failed load, so the saved list is not replaced by an empty one
            return Err(ProviderError::new("OSError", "No featured streams responded", "live365::featured"));
        }
        rows.sort_by_cached_key(|r| r.title.to_lowercase());
        Ok(rows)
    }
}

impl Default for Live365 {
    fn default() -> Self {
        Live365::new()
    }
}

impl Provider for Live365 {
    fn meta(&self) -> ProviderMeta {
        let mut m = ProviderMeta::new(ID, "Live365");
        m.set_fields(&["genre", "bitrate", "format", "description", "homepage"]);
        m.extra_columns = vec![ExtraColumn { label: "Live365 ID".into(), key: "live365_id".into(), kind: ExtraKind::Text, shown: false }];
        m.description = "Live365 \u{2014} independent stations (full directory via the public sitemap).".into();
        m.homepage = "https://live365.com/".into();
        m.priority = Priority::Standard;
        m.icon_emoji = Some("\u{1F4FB}".into());
        m.category_pins = vec![TOP.into(), ALL.into()];
        m.all_category = Some(ALL.into());
        m
    }

    fn update_categories(&self, _ctx: &CallContext) -> ProviderResult<Vec<String>> {
        Ok(vec![TOP.into(), ALL.into()])
    }

    fn update_streams(&self, ctx: &CallContext, category: &str, search: Option<&str>) -> ProviderResult<Vec<Row>> {
        if category == TOP && !search.is_some_and(|s| !s.is_empty()) {
            self.featured(ctx)
        } else {
            self.all_stations(ctx)
        }
    }
}

#[cfg(test)]
mod tests;
