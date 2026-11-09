//! TuneIn, through the open OPML directory (`opml.radiotime.com`, the "Radio Time" API). No key.
//!
//! Stations come back as `Tune.ashx` links that must be resolved to a real stream URL at play time (`needs_resolve`),
//! so no stream URL is fetched up front. The directory is served over **plain HTTP** (owner-approved).
//! Endpoints: `Browse.ashx?c=local|talk|sports|music`, `Search.ashx?query=`, `Tune.ashx` (resolve: the first line that
//! starts with `http`). A category load is a bounded crawl: it follows `key="nextStations"` pagination and one level of
//! sub-genres (`id=g<digit>`, never `filter=p`), with a request budget (12 per category, 4 per search, 5 per genre inside
//! All Music) so a click stays bounded. Only `type="audio"` outlines whose URL contains `Tune.ashx` are stations (not shows).
//! **All Music** is synthetic: it aggregates the music genres, four per page. Category names are routed through a snapshot
//! (`routing`), because disk-cached category names do not restore the name -> URL map.

use html_escape::decode_html_entities;
use indexmap::IndexMap;
use regex::Regex;
use st_core::compat::cut;
use st_core::urlparse::{quote_safe, urlsplit};
use st_core::{to_count, ExtraColumn, ExtraKind, ExtraValue, Row};
use st_host::{fan_out, CallContext, PageResult, Priority, Provider, ProviderError, ProviderMeta, ProviderResult, Snapshots};
use st_net::NetError;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

pub const ID: &str = "tunein";
const ALL_MUSIC: &str = "All Music";
const ALL_MUSIC_PAGE_GENRES: usize = 4;

#[derive(Clone)]
struct Routing {
    catmap: IndexMap<String, String>,
    names: Vec<String>,
}

pub struct TuneIn {
    base: String,
    snap: Snapshots<Routing>,
}

fn unescape(s: &str) -> String {
    decode_html_entities(s).into_owned()
}

fn attrs(tag: &str) -> HashMap<String, String> {
    static ATTR: OnceLock<Regex> = OnceLock::new();
    let re = ATTR.get_or_init(|| Regex::new(r#"(\w+)="([^"]*)""#).unwrap());
    re.captures_iter(tag).map(|c| (c[1].to_string(), c[2].to_string())).collect()
}

fn outlines(xml: &str, kind: &str) -> Vec<HashMap<String, String>> {
    static ANY: OnceLock<Regex> = OnceLock::new();
    let re = ANY.get_or_init(|| Regex::new(r#"<outline\b[^>]*>"#).unwrap());
    let needle = format!("type=\"{kind}\"");
    re.find_iter(xml).filter(|m| m.as_str().contains(&needle)).map(|m| attrs(m.as_str())).collect()
}

/// True for the directory's own reply: an OPML document whose head says status 200. An empty list from the directory looks
/// like this; a proxy or error page that happened to answer 200 does not.
fn is_directory_answer(xml: &str) -> bool {
    static OK: OnceLock<Regex> = OnceLock::new();
    xml.contains("<opml") && OK.get_or_init(|| Regex::new(r"<status>\s*200\s*</status>").unwrap()).is_match(xml)
}

struct Crawl {
    seen: HashSet<String>,
    pages: HashSet<String>,
    rows: Vec<Row>,
    budget: i32,
    errors: Vec<String>,
    /// A page came back as the directory's own reply (see `is_directory_answer`).
    answered: bool,
}

impl TuneIn {
    pub fn new() -> TuneIn {
        TuneIn { base: "http://opml.radiotime.com/".into(), snap: Snapshots::new() }
    }

    /// Tests: a local stub base such as `http://127.0.0.1:1234/`.
    pub fn with_base(base: &str) -> TuneIn {
        let mut b = base.to_string();
        if !b.ends_with('/') {
            b.push('/');
        }
        TuneIn { base: b, snap: Snapshots::new() }
    }

    /// True when `url` is a web address on the directory's own host. A directory page can name any link, so a crawl
    /// follows only those; a link with a user name in it, or no host, never counts.
    fn on_directory_host(&self, url: &str) -> bool {
        let (Ok(link), Ok(base)) = (urlsplit(url), urlsplit(&self.base)) else { return false };
        matches!(link.scheme.as_str(), "http" | "https") && !link.has_userinfo() && link.hostname().is_some() && link.hostname() == base.hostname()
    }

    fn routing(&self, ctx: &CallContext) -> ProviderResult<Routing> {
        let (generation, cached, current) = self.snap.read("routing");
        if current {
            if let Some(c) = cached {
                return Ok(c);
            }
        }
        let mut catmap = IndexMap::new();
        catmap.insert("Local Radio".to_string(), format!("{}Browse.ashx?c=local", self.base));
        catmap.insert("Talk".to_string(), format!("{}Browse.ashx?c=talk", self.base));
        catmap.insert("Sports".to_string(), format!("{}Browse.ashx?c=sports", self.base));
        let mut names: Vec<String> = ["Local Radio", ALL_MUSIC, "Talk", "Sports"].iter().map(|s| s.to_string()).collect();
        let xml = ctx.http.get_text(&format!("{}Browse.ashx?c=music", self.base), &ctx.request()).map_err(|e| ProviderError::from_net(e, "tunein::update_categories"))?;
        for a in outlines(&xml, "link") {
            let text = unescape(a.get("text").map_or("", String::as_str));
            let url = unescape(a.get("URL").map_or("", String::as_str));
            if !text.is_empty() && !url.is_empty() {
                catmap.insert(text.clone(), url);
                names.push(text);
            }
        }
        Ok(self.snap.publish("routing", generation, Routing { catmap, names }))
    }

    fn crawl(&self, ctx: &CallContext, url: &str, c: &mut Crawl, subgenres: bool) -> ProviderResult<()> {
        if c.budget <= 0 || c.pages.contains(url) {
            return Ok(());
        }
        if ctx.cancel.is_cancelled() {
            return Err(ProviderError { text: "request cancelled".into(), origin: None });
        }
        c.pages.insert(url.to_string());
        c.budget -= 1;
        if !self.on_directory_host(url) {
            c.errors.push("TuneIn directory page failed".into());
            return Ok(());
        }
        let xml = match ctx.http.get_text(url, &ctx.request()) {
            Ok(x) => x,
            Err(NetError::Cancelled) | Err(NetError::Deadline) => return Err(ProviderError { text: "request cancelled".into(), origin: None }),
            Err(_) => {
                c.errors.push("TuneIn directory page failed".into());
                return Ok(());
            }
        };
        c.answered |= is_directory_answer(&xml);
        for a in outlines(&xml, "audio") {
            let u = unescape(a.get("URL").map_or("", String::as_str));
            if !u.contains("Tune.ashx") || c.seen.contains(&u) {
                continue;
            }
            c.seen.insert(u.clone());
            let fmt = a.get("formats").map_or("", String::as_str).split(',').next().unwrap_or("");
            let mime = match fmt {
                "mp3" => "audio/mpeg",
                "aac" => "audio/aac",
                "ogg" => "audio/ogg",
                _ => "audio/mpeg",
            };
            let mut r = Row::make(&unescape(a.get("text").map_or("", String::as_str)), &u);
            r.description = unescape(a.get("subtext").map_or("", String::as_str));
            if let Some(b) = a.get("bitrate").filter(|b| !b.is_empty()) {
                r.bitrate = to_count(Some(&serde_json::Value::String(b.clone())));
            }
            r.format = mime.into();
            r.favicon = unescape(a.get("image").map_or("", String::as_str));
            r.listformat = "tunein".into();
            r.playing = unescape(a.get("playing").map_or("", String::as_str));
            if let Some(rel) = a.get("reliability").and_then(|s| s.trim().parse::<i64>().ok()) {
                r.extra.push(("reliability".into(), ExtraValue::Int(rel)));
            }
            c.rows.push(r);
        }
        let links = outlines(&xml, "link");
        // 1) pagination: the station list's "More Stations" (not "More Shows")
        for a in &links {
            if a.get("key").map(String::as_str) == Some("nextStations") {
                self.crawl(ctx, &unescape(a.get("URL").map_or("", String::as_str)), c, subgenres)?;
                break;
            }
        }
        // 2) sub-genres, one level deep, station lists only
        if subgenres {
            static SUB: OnceLock<Regex> = OnceLock::new();
            let sub = SUB.get_or_init(|| Regex::new(r"[?&]id=g\d").unwrap());
            for a in &links {
                if c.budget <= 0 {
                    break;
                }
                let u = unescape(a.get("URL").map_or("", String::as_str));
                if u.contains("Browse.ashx") && sub.is_match(&u) && !u.contains("filter=p") {
                    self.crawl(ctx, &u, c, false)?;
                }
            }
        }
        Ok(())
    }

    fn stations(&self, ctx: &CallContext, url: &str, budget: i32, subgenres: bool) -> ProviderResult<(Vec<Row>, Vec<String>)> {
        let mut c = Crawl { seen: HashSet::new(), pages: HashSet::new(), rows: Vec::new(), budget, errors: Vec::new(), answered: false };
        self.crawl(ctx, url, &mut c, subgenres)?;
        if c.rows.is_empty() && c.errors.is_empty() && !c.answered {
            // no station and no reply from the directory itself: a failed page, not an empty list worth keeping
            c.errors.push("TuneIn directory page failed".into());
        }
        Ok((c.rows, c.errors))
    }

    fn music_genres(&self, ctx: &CallContext) -> ProviderResult<Vec<String>> {
        let r = self.routing(ctx)?;
        Ok(r.catmap.iter().filter(|(n, _)| !["Local Radio", "Talk", "Sports", ALL_MUSIC].contains(&n.as_str())).map(|(_, u)| u.clone()).collect())
    }

    fn merge(results: Vec<(Vec<Row>, Vec<String>)>) -> (Vec<Row>, Vec<String>) {
        let mut seen = HashSet::new();
        let mut rows = Vec::new();
        let mut errors = Vec::new();
        for (rs, es) in results {
            errors.extend(es);
            for r in rs {
                if !r.url.is_empty() && seen.insert(r.url.clone()) {
                    rows.push(r);
                }
            }
        }
        (rows, errors)
    }
}

impl Default for TuneIn {
    fn default() -> Self {
        TuneIn::new()
    }
}

impl Provider for TuneIn {
    fn meta(&self) -> ProviderMeta {
        let mut m = ProviderMeta::new(ID, "TuneIn");
        m.set_fields(&["bitrate", "format", "description", "playing"]);
        m.description = "TuneIn directory (OPML / Radio Time) \u{2014} global stations & shows.".into();
        m.homepage = "https://tunein.com/".into();
        m.priority = Priority::Standard;
        m.has_search = true;
        m.needs_resolve = true;
        m.category_pins = ["Local Radio", ALL_MUSIC, "Talk", "Sports"].iter().map(|s| s.to_string()).collect();
        m.all_category = Some(ALL_MUSIC.into());
        m.overrides_page = true;
        m.extra_columns = vec![ExtraColumn { label: "Reliability".into(), key: "reliability".into(), kind: ExtraKind::Int, shown: false }];
        m
    }

    fn invalidate_cache(&self) {
        self.snap.invalidate();
    }

    fn update_categories(&self, ctx: &CallContext) -> ProviderResult<Vec<String>> {
        Ok(self.routing(ctx)?.names)
    }

    fn update_streams(&self, ctx: &CallContext, category: &str, search: Option<&str>) -> ProviderResult<Vec<Row>> {
        match self.update_streams_page(ctx, category, 0, None, search)? {
            PageResult::Page { rows, .. } | PageResult::List(rows) => Ok(rows),
        }
    }

    fn update_streams_page(&self, ctx: &CallContext, category: &str, offset: usize, _limit: Option<usize>, search: Option<&str>) -> ProviderResult<PageResult> {
        let page = |rows: Vec<Row>, errors: Vec<String>, has_more: bool, next: Option<usize>| PageResult::Page {
            rows,
            has_more,
            next_offset: next,
            complete: errors.is_empty(),
            errors,
        };
        if let Some(q) = search.filter(|s| !s.is_empty()) {
            let (rows, errs) = self.stations(ctx, &format!("{}Search.ashx?query={}", self.base, quote_safe(q, "/")), 4, false)?;
            return Ok(page(rows, errs, false, None));
        }
        let routing = self.routing(ctx)?;
        if category == ALL_MUSIC {
            let genres = self.music_genres(ctx)?;
            let start = offset;
            let stop = genres.len().min(start + ALL_MUSIC_PAGE_GENRES);
            let batch = if start < genres.len() { &genres[start..stop] } else { &[][..] };
            let results = fan_out(ctx, batch, ALL_MUSIC_PAGE_GENRES, |u| self.stations(ctx, u, 5, true))?;
            let (rows, errs) = Self::merge(results);
            let has_more = stop < genres.len();
            return Ok(page(rows, errs, has_more, has_more.then_some(stop)));
        }
        if offset > 0 {
            return Ok(page(Vec::new(), Vec::new(), false, None));
        }
        let url = routing.catmap.get(category).cloned().unwrap_or_else(|| format!("{}Browse.ashx?c=music", self.base));
        let (rows, errs) = self.stations(ctx, &url, 12, true)?;
        Ok(page(rows, errs, false, None))
    }

    fn resolve_url(&self, ctx: &CallContext, row: &Row) -> ProviderResult<Row> {
        let text = ctx.http.get_text(&row.url, &ctx.request()).map_err(|e| ProviderError::from_net(e, "tunein::resolve_url"))?;
        for line in text.lines() {
            let line = st_core::compat::strip(line);
            if line.starts_with("http") {
                let mut r = row.clone();
                r.url = cut(line, usize::MAX);
                return Ok(r);
            }
        }
        Ok(row.clone())
    }
}

#[cfg(test)]
mod tests;
