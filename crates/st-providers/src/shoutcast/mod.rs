//! Shoutcast, through directory.shoutcast.com's own internal API (keyless).
//!
//! The directory website calls these endpoints; they answer JSON if the request looks like a browser (a plain user
//! agent gets HTTP 405), so every request, the genre page included, sends the browser user agent, `Accept`, a
//! `Referer` and `X-Requested-With`. This is the one source with true live listener counts. Stations play through the
//! public tune-in `.pls`, which the audio engine loads directly.
//!
//! Endpoints: `GET /Genre` (HTML, genre links), `POST /Home/BrowseByGenre` (`genrename`), `POST /Home/Top` (empty form),
//! `POST /Search/UpdateSearch` (`query`). Replicated quirks: a degraded genre state (the seed list plus a marker
//! error) lives in the snapshot until the next refresh and makes `\u{2605} All Stations` PARTIAL meanwhile; `\u{2605} All Stations`
//! pages ten genres at a time (the seed genres first, then the scraped tail); rows without `ID` are skipped.

use serde_json::Value;
use st_core::compat::{value_text, is_truthy};
use st_core::urlparse::unquote;
use st_core::{to_count, ExtraColumn, ExtraKind, Row};
use st_host::{fan_out, CallContext, PageResult, Priority, Provider, ProviderError, ProviderMeta, ProviderResult, Snapshots, SortSpec};
use st_net::{Method, NetError, BROWSER_UA};
use std::collections::HashSet;
use std::time::{Duration, Instant};

pub const ID: &str = "shoutcast";
const TOP: &str = "\u{2605} Top 500";
const ALL: &str = "\u{2605} All Stations";
const TUNEIN: &str = "https://yp.shoutcast.com/sbin/tunein-station.pls?id=";
const GENRE_BATCH: usize = 10;

/// The seed genres: they lead the All sweep and are the category list when the scrape fails.
const GENRES: [&str; 30] = [
    "Pop", "Rock", "Alternative", "Electronic", "Dance", "Jazz", "Classical", "Country", "Hip Hop", "Metal", "Reggae", "Blues", "Folk",
    "Latin", "Oldies", "R&B", "Soul", "Funk", "Punk", "Ambient", "Lounge", "Soundtrack", "Talk", "News", "Sports", "Religious",
    "World", "Top 40", "80s", "90s",
];

#[derive(Debug, Clone)]
struct GenreState {
    genres: Vec<String>,
    errors: Vec<String>,
}

pub struct Shoutcast {
    base: String,
    snap: Snapshots<GenreState>,
}

impl Shoutcast {
    pub fn new() -> Shoutcast {
        Shoutcast { base: "https://directory.shoutcast.com".into(), snap: Snapshots::new() }
    }

    /// Tests: point the provider at a local stub.
    pub fn with_base(base: &str) -> Shoutcast {
        Shoutcast { base: base.trim_end_matches('/').into(), snap: Snapshots::new() }
    }

    fn headers() -> Vec<(String, String)> {
        vec![
            ("User-Agent".into(), BROWSER_UA.into()),
            ("Accept".into(), "application/json, text/plain, */*".into()),
            ("Referer".into(), "https://directory.shoutcast.com/".into()),
            ("X-Requested-With".into(), "XMLHttpRequest".into()),
        ]
    }

    fn post(&self, ctx: &CallContext, path: &str, form: Vec<(String, String)>, secs: u64) -> Result<Value, NetError> {
        let mut o = ctx.request();
        o.method = Method::Post;
        o.headers = Self::headers();
        o.form = Some(form);
        o.timeout = Duration::from_secs(secs);
        ctx.http.get_json(&format!("{}{path}", self.base), &o)
    }

    /// Genre names from the `/Genre` page: every `href="/Genre?name=<value>"`, unquoted, as a sorted set.
    fn scrape(page: &str) -> Vec<String> {
        let needle = "href=\"/Genre?name=";
        let mut set: Vec<String> = Vec::new();
        let mut rest = page;
        while let Some(i) = rest.find(needle) {
            rest = &rest[i + needle.len()..];
            if let Some(j) = rest.find('"') {
                if j > 0 {
                    set.push(unquote(&rest[..j]));
                }
                rest = &rest[j..];
            } else {
                break;
            }
        }
        set.sort();
        set.dedup();
        set
    }

    fn genre_state(&self, ctx: &CallContext) -> ProviderResult<GenreState> {
        if ctx.cancel.is_cancelled() {
            return Err(ProviderError { text: "request cancelled".into(), origin: None });
        }
        if Instant::now() >= ctx.deadline {
            return Err(ProviderError { text: "timed out".into(), origin: None });
        }
        self.snap.get_or_load("genre_state", ctx, || {
            let mut o = ctx.request();
            o.headers = Self::headers();
            o.timeout = Duration::from_secs(15);
            match ctx.http.get_text(&format!("{}/Genre", self.base), &o) {
                Ok(page) => {
                    let names = Self::scrape(&page);
                    if names.is_empty() {
                        Ok(GenreState {
                            genres: GENRES.iter().map(|s| s.to_string()).collect(),
                            errors: vec!["Shoutcast genre list was empty; using primary genres".into()],
                        })
                    } else {
                        Ok(GenreState { genres: names, errors: Vec::new() })
                    }
                }
                Err(NetError::Cancelled) => Err(ProviderError { text: "request cancelled".into(), origin: None }),
                Err(NetError::Deadline) => Err(ProviderError { text: "timed out".into(), origin: None }),
                Err(_) => Ok(GenreState {
                    genres: GENRES.iter().map(|s| s.to_string()).collect(),
                    errors: vec!["Shoutcast genre list request failed".into()],
                }),
            }
        })
    }

    fn map(data: &Value) -> ProviderResult<Vec<Row>> {
        let Value::Array(list) = data else {
            return Err(ProviderError::new("ValueError", "Shoutcast returned an invalid station page", "shoutcast::map"));
        };
        let mut rows = Vec::with_capacity(list.len());
        for s in list {
            let Some(o) = s.as_object() else { continue };
            let Some(id) = o.get("ID").filter(|v| !v.is_null()) else { continue };
            let str_ref = |k: &str| o.get(k).and_then(Value::as_str).unwrap_or("");
            let text = |k: &str| str_ref(k).to_string();
            let mut r = Row::make(str_ref("Name"), &format!("{TUNEIN}{}", value_text(id)));
            r.genre = text("Genre");
            r.playing = text("CurrentTrack");
            r.homepage = text("IceUrl");
            r.listeners = to_count(o.get("Listeners").filter(|x| is_truthy(x)));
            r.bitrate = to_count(o.get("Bitrate").filter(|x| is_truthy(x)));
            r.format = match o.get("Format") {
                None => "audio/mpeg".into(),
                Some(Value::String(t)) => t.clone(),
                Some(_) => String::new(),
            };
            r.listformat = "pls".into();
            r.push_extra("shoutcast_id", Some(id));
            let aac = ["IsAACEnabled", "AACEnabled"].iter().any(|k| o.get(*k).is_some_and(is_truthy));
            r.push_extra_text("aac", if aac { "Yes" } else { "" });
            rows.push(r);
        }
        Ok(rows)
    }

    /// Fetch one bounded group of genres; per-genre failures are kept as errors, cancel and deadline propagate.
    fn sweep(&self, ctx: &CallContext, genres: &[String]) -> ProviderResult<(Vec<Row>, Vec<String>)> {
        let results = fan_out(ctx, genres, 10, |g| {
            // one hiccup in a few hundred genre requests must not drop that genre; cancel and the deadline still stop the sweep
            for attempt in 0..2 {
                match self.post(ctx, "/Home/BrowseByGenre", vec![("genrename".into(), g.clone())], 15) {
                    Err(NetError::Cancelled) => return Err(ProviderError { text: "request cancelled".into(), origin: None }),
                    Err(NetError::Deadline) => return Err(ProviderError { text: "timed out".into(), origin: None }),
                    Ok(v) => match Self::map(&v) {
                        Ok(rows) => return Ok((rows, None)),
                        Err(_) if attempt == 0 => {}
                        Err(_) => return Ok((Vec::new(), Some(format!("Shoutcast genre request failed: {g}")))),
                    },
                    Err(_) if attempt == 0 => {}
                    Err(_) => return Ok((Vec::new(), Some(format!("Shoutcast genre request failed: {g}")))),
                }
                for _ in 0..6 {
                    if ctx.cancel.is_cancelled() {
                        return Err(ProviderError { text: "request cancelled".into(), origin: None });
                    }
                    let remaining = ctx.deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(ProviderError { text: "timed out".into(), origin: None });
                    }
                    std::thread::sleep(Duration::from_millis(50).min(remaining));
                }
            }
            Ok((Vec::new(), Some(format!("Shoutcast genre request failed: {g}"))))
        })?;
        let mut seen = HashSet::new();
        let mut rows = Vec::new();
        let mut errors = Vec::new();
        for (list, err) in results {
            if let Some(e) = err {
                errors.push(e);
            }
            for r in list {
                if seen.insert(r.url.clone()) {
                    rows.push(r);
                }
            }
        }
        Ok((rows, errors))
    }

    fn net(e: NetError) -> ProviderError {
        ProviderError::from_net(e, "shoutcast::post")
    }
}

impl Default for Shoutcast {
    fn default() -> Self {
        Shoutcast::new()
    }
}

impl Provider for Shoutcast {
    fn meta(&self) -> ProviderMeta {
        let mut m = ProviderMeta::new(ID, "Shoutcast");
        m.set_fields(&["genre", "bitrate", "format", "listeners", "playing", "homepage"]);
        m.description = "Shoutcast directory \u{2014} with live listener counts.".into();
        m.homepage = "https://directory.shoutcast.com/".into();
        m.priority = Priority::Standard;
        m.has_search = true;
        m.category_pins = vec![TOP.into(), ALL.into()];
        m.all_category = Some(ALL.into());
        m.listeners_category = Some("\u{2605} With Listeners".into());
        m.default_sort = Some(SortSpec { column: "listeners".into(), descending: true });
        m.all_chunked = true;
        m.page_size = Some(600);
        m.overlapping_pages = true;
        m.overrides_page = true;
        m.extra_columns = vec![ExtraColumn::new("Shoutcast ID", "shoutcast_id", ExtraKind::Int, false), ExtraColumn::new("AAC", "aac", ExtraKind::Text, false)];
        m
    }

    fn invalidate_cache(&self) {
        self.snap.invalidate();
    }

    fn update_categories(&self, ctx: &CallContext) -> ProviderResult<Vec<String>> {
        let mut out = vec![TOP.to_string(), ALL.to_string()];
        out.extend(self.genre_state(ctx)?.genres);
        Ok(out)
    }

    fn update_streams(&self, ctx: &CallContext, category: &str, search: Option<&str>) -> ProviderResult<Vec<Row>> {
        match self.page_for(ctx, category, search)? {
            PageResult::List(r) => Ok(r),
            PageResult::Page { rows, .. } => Ok(rows),
        }
    }

    fn update_streams_page(&self, ctx: &CallContext, category: &str, offset: usize, _limit: Option<usize>, search: Option<&str>) -> ProviderResult<PageResult> {
        let searching = search.is_some_and(|s| !s.is_empty());
        if category == ALL && !searching {
            let state = self.genre_state(ctx)?;
            let seeded: HashSet<&str> = GENRES.iter().copied().collect();
            let mut genres: Vec<String> = GENRES.iter().map(|s| s.to_string()).collect();
            genres.extend(state.genres.iter().filter(|g| !seeded.contains(g.as_str())).cloned());
            let start = offset;
            let stop = genres.len().min(start + GENRE_BATCH);
            let (rows, errs) = if start >= genres.len() { (Vec::new(), Vec::new()) } else { self.sweep(ctx, &genres[start..stop])? };
            let has_more = stop < genres.len();
            let complete = errs.is_empty() && state.errors.is_empty();
            let mut errors = state.errors.clone();
            errors.extend(errs);
            return Ok(PageResult::Page { rows, has_more, next_offset: has_more.then_some(stop), complete, errors });
        }
        if offset > 0 {
            return Ok(PageResult::Page { rows: Vec::new(), has_more: false, next_offset: None, complete: true, errors: Vec::new() });
        }
        match self.page_for(ctx, category, search)? {
            PageResult::List(rows) => Ok(PageResult::Page { rows, has_more: false, next_offset: None, complete: true, errors: Vec::new() }),
            page => Ok(page),
        }
    }
}

impl Shoutcast {
    /// `update_streams` of the original: a list, or a `Page` for the full All sweep.
    fn page_for(&self, ctx: &CallContext, category: &str, search: Option<&str>) -> ProviderResult<PageResult> {
        let searching = search.filter(|s| !s.is_empty());
        if category == ALL && searching.is_none() {
            let state = self.genre_state(ctx)?;
            let (rows, errs) = self.sweep(ctx, &state.genres)?;
            let complete = errs.is_empty() && state.errors.is_empty();
            let mut errors = state.errors.clone();
            errors.extend(errs);
            return Ok(PageResult::Page { rows, has_more: false, next_offset: None, complete, errors });
        }
        let data = if let Some(q) = searching {
            self.post(ctx, "/Search/UpdateSearch", vec![("query".into(), q.to_string())], 20)
        } else if category == TOP {
            self.post(ctx, "/Home/Top", Vec::new(), 20)
        } else {
            self.post(ctx, "/Home/BrowseByGenre", vec![("genrename".into(), category.to_string())], 20)
        }
        .map_err(Self::net)?;
        Ok(PageResult::List(Self::map(&data)?))
    }
}

#[cfg(test)]
mod tests;
