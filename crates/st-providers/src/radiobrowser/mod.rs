//! RadioBrowser: the anchor directory. Free, about 50,000 stations, open API, no key.
//!
//! Endpoints (`https://<mirror>.api.radio-browser.info/json/...`): mirrors are discovered once per session from
//! `all.api.radio-browser.info/json/servers` (5 s; names must match `^[a-z0-9-]+\.api\.radio-browser\.info$`), shuffled,
//! and each call tries the last-good mirror first and at most 3 mirrors in total. Shapes read: `tags` (`name`),
//! `countries` (`name`, `iso_3166_1`, `stationcount`), and station pages (`name`, `url_resolved`/`url`, `homepage`,
//! `favicon`, `tags`, `country`, `votes`, `clickcount`, `bitrate`, `codec`, `language`, `state`).
//! Replicated quirks: the discovery flag is set before the attempt, so a failed discovery is never retried in the session
//! (the fallback mirror `de1` is used); the hidden setting `radiobrowser_srv` is tried first until discovery succeeds;
//! a station page that is not a list is an error; a search ignores the category and searches the whole directory.

use serde_json::Value;
use st_core::compat::{value_text, is_truthy, strip, title_case};
use st_core::urlparse::quote;
use st_core::{to_count, ExtraColumn, ExtraKind, ExtraValue, Row};
use st_host::{CallContext, PageResult, Priority, Provider, ProviderError, ProviderMeta, ProviderResult};
use st_net::NetError;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const ID: &str = "radiobrowser";
const TOP: &str = "\u{2605} Top 1000";
const ALL: &str = "\u{2605} All Stations";
const COUNTRY: &str = "Country: ";
const MIN_COUNTRY_STATIONS: i64 = 10;
const MAX_MIRRORS_PER_CALL: usize = 3;
const ALL_LIMIT: usize = 100_000;
const FETCH_TIMEOUT: Duration = Duration::from_secs(8);
/// Left over for the call to hand back the genres when the optional country list takes all the rest.
const CATEGORY_MARGIN: Duration = Duration::from_secs(1);

#[derive(Default)]
struct State {
    order: Vec<String>,
    discovered: bool,
    good: Option<String>,
    countries: Option<HashMap<String, String>>,
    primed: bool,
}

pub struct RadioBrowser {
    /// Where the mirror list is discovered (tests point it elsewhere).
    discovery_url: String,
    /// `Some(base)` bypasses discovery and uses `{base}/json/{endpoint}` (tests).
    fixed_base: Option<String>,
    /// A mirror's address, with `{}` standing for its name (tests point it at local stand-ins).
    mirror_base: String,
    state: Mutex<State>,
}

impl RadioBrowser {
    pub fn new() -> RadioBrowser {
        RadioBrowser { discovery_url: "https://all.api.radio-browser.info/json/servers".into(), fixed_base: None, mirror_base: "https://{}.api.radio-browser.info".into(), state: Mutex::new(State::default()) }
    }

    /// Tests: talk to one fixed base URL such as `http://127.0.0.1:1234`.
    pub fn with_fixed_base(base: &str) -> RadioBrowser {
        RadioBrowser { fixed_base: Some(base.trim_end_matches('/').into()), ..RadioBrowser::new() }
    }

    fn shuffle(items: &mut [String]) {
        let mut x = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(88172645463325252, |d| d.as_nanos() as u64) | 1;
        for i in (1..items.len()).rev() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            items.swap(i, (x % (i as u64 + 1)) as usize);
        }
    }

    fn valid_mirror_name(name: &str) -> bool {
        let Some(label) = name.strip_suffix(".api.radio-browser.info") else { return false };
        !label.is_empty() && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    }

    /// The mirror list before discovery: the fallback, preceded by the hidden `radiobrowser_srv` setting when that is a
    /// mirror name. The setting is glued into the host name, so anything that is not one lowercase label is ignored.
    fn initial_order(pref: &str) -> Vec<String> {
        let mut order = vec!["de1".to_string()];
        if !pref.is_empty() && Self::valid_mirror_name(&format!("{pref}.api.radio-browser.info")) {
            order.retain(|x| x != pref);
            order.insert(0, pref.to_string());
        }
        order
    }

    /// GET `<mirror>/json/<endpoint>` with failover; raises the last error only if every mirror fails.
    fn get(&self, ctx: &CallContext, endpoint: &str, params: Vec<(String, String)>, timeout: Option<Duration>) -> ProviderResult<Value> {
        let origin = "radiobrowser::get";
        let timeout = timeout.unwrap_or(Duration::from_secs(8));
        let mk = |url: String| {
            let mut o = ctx.request();
            o.timeout = timeout;
            o.params = params.clone();
            (url, o)
        };
        if let Some(base) = &self.fixed_base {
            let (url, o) = mk(format!("{base}/json/{endpoint}"));
            let value = ctx.http.get_json(&url, &o).map_err(|e| ProviderError::from_net(e, origin))?;
            return Self::validate_reply(endpoint, value);
        }
        let do_discover = {
            let mut s = self.state.lock().unwrap();
            if !s.primed {
                s.primed = true;
                s.order = Self::initial_order(&ctx.options.get("radiobrowser_srv").unwrap_or_default());
            }
            let d = !s.discovered;
            s.discovered = true; // set before the attempt: a failed discovery is never retried
            d
        };
        if do_discover {
            let mut o = ctx.request();
            o.timeout = Duration::from_secs(5).min(ctx.deadline.saturating_duration_since(Instant::now()) / 3);
            match ctx.http.get_json(&self.discovery_url, &o) {
                Err(NetError::Cancelled) => {
                    self.state.lock().unwrap().discovered = false;
                    return Err(ProviderError { text: "request cancelled".into(), origin: None });
                }
                Err(NetError::Deadline) => return Err(ProviderError { text: "timed out".into(), origin: None }),
                Err(_) => {}
                Ok(Value::Array(list)) => {
                    let mut names: Vec<String> = Vec::new();
                    for r in &list {
                        let n = r.get("name").map(|v| if let Value::String(s) = v { s.clone() } else { String::new() }).unwrap_or_default();
                        if r.is_object() && !names.contains(&n) {
                            names.push(n);
                        }
                    }
                    let mut found: Vec<String> = names
                        .iter()
                        .filter(|n| Self::valid_mirror_name(n))
                        .map(|n| n.trim_end_matches(".api.radio-browser.info").to_string())
                        .collect();
                    if !found.is_empty() {
                        Self::shuffle(&mut found);
                        self.state.lock().unwrap().order = found;
                    }
                }
                Ok(_) => {}
            }
        }
        let (order, good): (Vec<String>, Option<String>) = {
            let s = self.state.lock().unwrap();
            let order = match &s.good {
                Some(g) => std::iter::once(g.clone()).chain(s.order.iter().filter(|x| *x != g).cloned()).collect(),
                None => s.order.clone(),
            };
            (order, s.good.clone())
        };
        let mut last: Option<ProviderError> = None;
        let attempts = order.len().min(MAX_MIRRORS_PER_CALL);
        for (index, srv) in order.iter().take(attempts).enumerate() {
            if ctx.cancel.is_cancelled() {
                return Err(ProviderError { text: "request cancelled".into(), origin: None });
            }
            let now = Instant::now();
            let remaining = ctx.deadline.saturating_duration_since(now);
            if remaining.is_zero() {
                return Err(ProviderError { text: "timed out".into(), origin: None });
            }
            let (url, mut o) = mk(format!("{}/json/{endpoint}", self.mirror_base.replace("{}", srv)));
            let proven = good.as_deref() == Some(srv.as_str());
            let attempts_left = attempts - index;
            let share = if proven { remaining } else { remaining / attempts_left as u32 };
            o.timeout = Self::attempt_timeout(timeout, remaining, attempts_left, proven);
            if o.timeout.is_zero() {
                return Err(ProviderError { text: "timed out".into(), origin: None });
            }
            o.deadline = Some(now.checked_add(share).map_or(ctx.deadline, |d| ctx.deadline.min(d)));
            let clear_good = || {
                let mut s = self.state.lock().unwrap();
                if s.good.as_deref() == Some(srv.as_str()) {
                    s.good = None;
                }
            };
            match ctx.http.get_json(&url, &o) {
                Ok(v) => match Self::validate_reply(endpoint, v) {
                    Ok(valid) => {
                        self.state.lock().unwrap().good = Some(srv.clone());
                        return Ok(valid);
                    }
                    Err(e) => {
                        clear_good();
                        last = Some(e);
                    }
                },
                Err(NetError::Cancelled) => return Err(ProviderError { text: "request cancelled".into(), origin: None }),
                Err(NetError::Deadline) => {
                    clear_good();
                    if Instant::now() >= ctx.deadline {
                        return Err(ProviderError { text: "timed out".into(), origin: None });
                    }
                    last = Some(ProviderError::from_net(NetError::Deadline, origin));
                }
                Err(e) => {
                    clear_good();
                    last = Some(ProviderError::from_net(e, origin));
                }
            }
        }
        Err(last.unwrap_or_else(|| ProviderError::new("RuntimeError", "no radio-browser mirror reachable", origin)))
    }

    /// The wait allowed on one mirror: an equal share of what the call has left, so a dead one leaves time for the next;
    /// the mirror that has just been answering gets all of its time.
    fn attempt_timeout(timeout: Duration, remaining: Duration, attempts_left: usize, proven: bool) -> Duration {
        let share = if proven { remaining } else { remaining / attempts_left as u32 };
        timeout.min(share)
    }

    fn validate_reply(endpoint: &str, value: Value) -> ProviderResult<Value> {
        let valid = value.as_array().is_some_and(|rows| rows.is_empty() || rows.iter().any(|row| {
            match endpoint {
                "tags" => row.get("name").is_some(),
                "countries" => row.get("iso_3166_1").is_some(),
                // shape only: the host rejects unusable addresses row by row, and such a page may still have a next one
                _ => ["url", "url_resolved"].iter().any(|key| row.get(*key).is_some()),
            }
        }));
        if valid {
            return Ok(value);
        }
        if endpoint == "stations" || endpoint.starts_with("stations/") {
            return Err(ProviderError::new("ValueError", "RadioBrowser returned an invalid station page", "radiobrowser::page"));
        }
        Err(ProviderError::new("ValueError", "Invalid directory response", "radiobrowser::get"))
    }

    fn country_map(&self, ctx: &CallContext, refresh: bool) -> ProviderResult<HashMap<String, String>> {
        if !refresh {
            if let Some(m) = self.state.lock().unwrap().countries.clone().filter(|m| !m.is_empty()) {
                return Ok(m);
            }
        }
        let data = self.get(ctx, "countries", vec![("hidebroken".into(), "true".into())], None)?;
        let mut found = HashMap::new();
        if let Value::Array(list) = data {
            for c in list {
                let (Some(name), Some(code)) = (c.get("name").and_then(Value::as_str), c.get("iso_3166_1").and_then(Value::as_str)) else { continue };
                let count = c.get("stationcount").and_then(Value::as_i64);
                if !strip(name).is_empty() && code.len() == 2 && code.bytes().all(|b| b.is_ascii_alphabetic()) && count.is_some_and(|n| n >= MIN_COUNTRY_STATIONS) {
                    found.insert(format!("{COUNTRY}{}", st_core::compat::cut(strip(name), 80)), code.to_uppercase());
                }
            }
        }
        self.state.lock().unwrap().countries = Some(found.clone());
        Ok(found)
    }

    fn language(v: Option<&Value>) -> String {
        match v {
            Some(Value::String(s)) => s.split(',').map(strip).filter(|p| !p.is_empty()).map(title_case).collect::<Vec<_>>().join(", "),
            _ => String::new(),
        }
    }

    /// Title-case a tag for the category list without turning "80s" into "80S".
    fn pretty_tag(tag: &str) -> String {
        let titled = title_case(tag);
        let mut out = String::with_capacity(titled.len());
        let mut prev_digit = false;
        for c in titled.chars() {
            if prev_digit && c.is_ascii_uppercase() {
                out.push(c.to_ascii_lowercase());
            } else {
                out.push(c);
            }
            prev_digit = c.is_ascii_digit();
        }
        out
    }

    /// `2026-11-06T18:02:59Z` -> `2026-11-06`.
    fn date(value: Option<&Value>) -> String {
        let text = value.and_then(Value::as_str).unwrap_or("");
        let day = text.get(..10).filter(|d| d.bytes().enumerate().all(|(i, b)| if matches!(i, 4 | 7) { b == b'-' } else { b.is_ascii_digit() }));
        day.unwrap_or("").to_string()
    }

    fn map(data: &[Value]) -> Vec<Row> {
        let mut rows = Vec::with_capacity(data.len());
        for s in data {
            let Some(o) = s.as_object() else { continue };
            let str_ref = |k: &str| o.get(k).and_then(Value::as_str).unwrap_or("");
            let text = |k: &str| str_ref(k).to_string();
            let codec = match o.get("codec") {
                Some(Value::String(c)) => c.to_lowercase(),
                _ => String::new(),
            };
            let url = o.get("url_resolved").filter(|x| is_truthy(x)).or_else(|| o.get("url")).and_then(Value::as_str).unwrap_or("");
            let mut r = Row::make(str_ref("name"), url);
            r.homepage = text("homepage");
            r.favicon = text("favicon");
            r.genre = text("tags");
            r.country = text("country");
            r.votes = to_count(o.get("votes").filter(|x| is_truthy(x)));
            r.listeners = to_count(o.get("clickcount").filter(|x| is_truthy(x)));
            r.bitrate = to_count(o.get("bitrate").filter(|x| is_truthy(x)));
            r.format = if codec.is_empty() { String::new() } else { format!("audio/{codec}") };
            r.listformat = "srv".into();
            r.extra.push(("language".into(), ExtraValue::Text(Self::language(o.get("language")))));
            if let Some(v) = o.get("state") {
                if matches!(v, Value::String(_) | Value::Number(_)) {
                    r.extra.push(("state".into(), ExtraValue::Text(value_text(v))));
                }
            }
            // fields the directory sends beyond the original columns: clean region and country codes, the click trend and
            // the time of the last check
            for (src, key) in [("iso_3166_2", "iso_3166_2"), ("countrycode", "countrycode"), ("lastchecktime_iso8601", "lastcheck")] {
                if let Some(Value::String(t)) = o.get(src) {
                    r.extra.push((key.into(), ExtraValue::Text(t.clone())));
                }
            }
            if let Some(n) = o.get("clicktrend").and_then(Value::as_i64) {
                r.extra.push(("trend".into(), ExtraValue::Int(n)));
            }
            r.push_extra_text("changed", Self::date(o.get("lastchangetime_iso8601")));
            r.push_extra_text("last_click", Self::date(o.get("clicktimestamp_iso8601")));
            r.push_extra_text("hls", if o.get("hls").is_some_and(is_truthy) { "Yes" } else { "" });
            if let (Some(lat), Some(lon)) = (o.get("geo_lat").and_then(Value::as_f64), o.get("geo_long").and_then(Value::as_f64)) {
                r.push_extra_text("location", format!("{lat:.3}, {lon:.3}"));
            }
            rows.push(r);
        }
        rows
    }

    fn page(raw: Value, offset: usize, requested: usize, ceiling: usize) -> ProviderResult<PageResult> {
        let Value::Array(list) = raw else {
            return Err(ProviderError::new("ValueError", "RadioBrowser returned an invalid station page", "radiobrowser::page"));
        };
        let raw_count = list.len();
        let rows = Self::map(&list);
        let has_more = raw_count > 0 && raw_count >= requested && offset + raw_count < ceiling;
        Ok(PageResult::Page { rows, has_more, next_offset: has_more.then_some(offset + raw_count), complete: true, errors: Vec::new() })
    }
}

impl Default for RadioBrowser {
    fn default() -> Self {
        RadioBrowser::new()
    }
}

impl Provider for RadioBrowser {
    fn meta(&self) -> ProviderMeta {
        let mut m = ProviderMeta::new(ID, "RadioBrowser");
        m.set_fields(&["genre", "bitrate", "format", "listeners", "votes", "country", "homepage"]);
        m.description = "Community directory, ~50k stations, open API, no key.".into();
        m.homepage = "https://www.radio-browser.info/".into();
        m.priority = Priority::Core;
        m.has_search = true;
        m.category_pins = vec![TOP.into(), ALL.into()];
        m.all_category = Some(ALL.into());
        m.listeners_category = Some("\u{2605} With Listeners".into());
        m.page_size = Some(250);
        m.page_batch_size = Some(1000);
        m.overrides_page = true;
        m.extra_columns = vec![
            ExtraColumn { label: "Language".into(), key: "language".into(), kind: ExtraKind::Text, shown: true },
            ExtraColumn { label: "State".into(), key: "state".into(), kind: ExtraKind::Text, shown: true },
            ExtraColumn { label: "Region code".into(), key: "iso_3166_2".into(), kind: ExtraKind::Text, shown: false },
            ExtraColumn { label: "Country code".into(), key: "countrycode".into(), kind: ExtraKind::Text, shown: false },
            ExtraColumn { label: "Trend".into(), key: "trend".into(), kind: ExtraKind::Int, shown: false },
            ExtraColumn { label: "Last checked".into(), key: "lastcheck".into(), kind: ExtraKind::Date, shown: false },
            ExtraColumn::new("Changed", "changed", ExtraKind::Date, false),
            ExtraColumn::new("Last click", "last_click", ExtraKind::Date, false),
            ExtraColumn::new("HLS", "hls", ExtraKind::Text, false),
            ExtraColumn::new("Location", "location", ExtraKind::Text, false),
        ];
        m
    }

    fn invalidate_cache(&self) {
        let mut s = self.state.lock().unwrap();
        s.good = None;
        if s.order.len() <= 1 {
            s.discovered = false;
        }
    }

    fn update_categories(&self, ctx: &CallContext) -> ProviderResult<Vec<String>> {
        let origin = "radiobrowser::update_categories";
        let params = vec![
            ("order".into(), "stationcount".into()),
            ("reverse".into(), "true".into()),
            ("hidebroken".into(), "true".into()),
            ("limit".into(), "80".into()),
        ];
        let tags = self.get(ctx, "tags", params, None)?;
        let Value::Array(list) = tags else {
            return Err(ProviderError::new("TypeError", "tags is not iterable", origin));
        };
        let mut names: Vec<String> = Vec::new();
        for t in &list {
            let Some(o) = t.as_object() else {
                return Err(ProviderError::new("AttributeError", "tag has no attribute 'get'", origin));
            };
            match o.get("name") {
                Some(v) if is_truthy(v) => match v {
                    Value::String(s) => names.push(Self::pretty_tag(s)),
                    _ => return Err(ProviderError::new("AttributeError", "name has no attribute 'title'", origin)),
                },
                _ => {}
            }
        }
        names.sort();
        names.dedup();
        let mut optional = ctx.clone();
        optional.deadline = ctx.deadline.checked_sub(CATEGORY_MARGIN).unwrap_or(ctx.deadline);
        let mut countries: Vec<String> = match self.country_map(&optional, true) {
            Ok(m) => m.into_keys().collect(),
            Err(e) if ctx.cancel.is_cancelled() => return Err(e),
            // the countries seen last time stay: a slow reply must not take them out of the saved category list
            Err(_) => self.state.lock().unwrap().countries.iter().flat_map(|m| m.keys().cloned()).collect(),
        };
        countries.sort();
        names.extend(countries);
        let mut out = vec![TOP.to_string(), ALL.to_string()];
        out.extend(names);
        Ok(out)
    }

    fn update_streams_page(&self, ctx: &CallContext, category: &str, offset: usize, limit: Option<usize>, search: Option<&str>) -> ProviderResult<PageResult> {
        let limit = limit.filter(|l| *l > 0).unwrap_or(ALL_LIMIT);
        let mut params = vec![
            ("hidebroken".to_string(), "true".to_string()),
            ("order".into(), "clickcount".into()),
            ("reverse".into(), "true".into()),
            ("limit".into(), limit.to_string()),
            ("offset".into(), offset.to_string()),
        ];
        if let Some(q) = search.filter(|s| !s.is_empty()) {
            params.push(("name".into(), q.to_string()));
            let raw = self.get(ctx, "stations/search", params, Some(FETCH_TIMEOUT))?;
            return Self::page(raw, offset, limit, ALL_LIMIT);
        }
        if category == TOP {
            if offset >= 1000 {
                return Self::page(Value::Array(Vec::new()), offset, 0, 1000);
            }
            let l = limit.min(1000 - offset);
            params[3].1 = l.to_string();
            let raw = self.get(ctx, "stations/topclick", params, Some(FETCH_TIMEOUT))?;
            return Self::page(raw, offset, l, 1000);
        }
        let endpoint = if category == ALL {
            "stations".to_string()
        } else if category.starts_with(COUNTRY) {
            let code = self.country_map(ctx, false)?.get(category).cloned();
            match code {
                Some(c) => format!("stations/bycountrycodeexact/{c}"),
                None => {
                    return Err(ProviderError::new(
                        "ValueError",
                        format!("Unknown RadioBrowser country: {}", st_core::compat::cut(category, 80)),
                        "radiobrowser::update_streams_page",
                    ))
                }
            }
        } else {
            format!("stations/bytag/{}", quote(&category.to_lowercase()))
        };
        let raw = self.get(ctx, &endpoint, params, Some(FETCH_TIMEOUT))?;
        Self::page(raw, offset, limit, ALL_LIMIT)
    }

    fn update_streams(&self, ctx: &CallContext, category: &str, search: Option<&str>) -> ProviderResult<Vec<Row>> {
        match self.update_streams_page(ctx, category, 0, Some(ALL_LIMIT), search)? {
            PageResult::Page { rows, .. } | PageResult::List(rows) => Ok(rows),
        }
    }
}

#[cfg(test)]
mod tests;
