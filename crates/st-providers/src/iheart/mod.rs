//! iHeartRadio: about 3,700 live US broadcast stations (the official AM/FM streams) through iHeart's keyless web-player API.
//!
//! The directory is fetched once, in pages, and kept in a snapshot: `GET https://us.api.iheart.com/api/v2/content/liveStations
//! ?limit=500&offset=<n>` (20 s each). A full first page is followed by the remaining pages side by side (four at a time,
//! three while a refresh runs), put back in page order; a short first page is still followed one page at a time. One
//! transport hiccup on a page is asked again after 300 ms. The call is **all-or-nothing**: reaching offset 20,000 before
//! `total` raises `iHeart directory exceeds its supported safety limit`, an early empty page raises, and any error or the
//! airlock deadline yields no rows and nothing cached (the previously cached list stays on screen). Categories are the
//! stations' primary genres with at least eight stations; `\u{2605} All Stations` is everything, filtered locally.
//! Shapes read: `hits[]` with `name`, `callLetters`, `band`, `id`, `logo`, `genres[]{name,primary}`, `markets[]{city,
//! stateAbbreviation,country}` and `streams{secure_shoutcast_stream, secure_hls_stream, shoutcast_stream, hls_stream}`.

use serde_json::Value;
use st_core::compat::{value_text, is_truthy};
use st_core::{ExtraColumn, ExtraKind, ExtraValue, Row};
use st_host::{fan_out, CallContext, Priority, Provider, ProviderError, ProviderMeta, ProviderResult, Snapshots};
use st_net::NetError;
use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

pub const ID: &str = "iheart";
const ALL: &str = "\u{2605} All Stations";
const PAGE: usize = 500;
const SAFETY_CAP: usize = 20_000;

pub struct IHeart {
    api: String,
    snap: Snapshots<Vec<Row>>,
}

fn err(kind: &str, msg: &str) -> ProviderError {
    ProviderError::new(kind, msg, "iheart::load")
}

impl IHeart {
    pub fn new() -> IHeart {
        IHeart { api: "https://us.api.iheart.com/api/v2/content/liveStations".into(), snap: Snapshots::new() }
    }

    pub fn with_url(url: &str) -> IHeart {
        IHeart { api: url.into(), snap: Snapshots::new() }
    }

    /// One directory page. A transport error is asked again once, 300 ms later; cancel and the deadline are not.
    fn fetch_page(&self, ctx: &CallContext, offset: usize) -> ProviderResult<(Vec<Value>, usize)> {
        let mut attempt = 0u8;
        loop {
            if ctx.cancel.is_cancelled() {
                return Err(ProviderError { text: "request cancelled".into(), origin: None });
            }
            if Instant::now() >= ctx.deadline {
                return Err(ProviderError { text: "timed out".into(), origin: None });
            }
            let mut o = ctx.request();
            o.timeout = Duration::from_secs(20);
            match ctx.http.get_json(&format!("{}?limit={PAGE}&offset={offset}", self.api), &o) {
                Err(e @ (NetError::Cancelled | NetError::Deadline)) => return Err(ProviderError::from_net(e, "iheart::load")),
                Err(_) if attempt == 0 => {
                    attempt = 1;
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
                    continue;
                }
                Err(e) => return Err(ProviderError::from_net(e, "iheart::load")),
                Ok(d) => {
                    let Value::Object(mut d) = d else { return Err(err("ValueError", "iHeart returned an invalid station page")) };
                    let hits = match d.shift_remove("hits") {
                        Some(Value::Array(h)) if d.contains_key("total") => h,
                        _ => return Err(err("ValueError", "iHeart station page is missing required fields")),
                    };
                    let raw = d.get("total").filter(|x| is_truthy(x));
                    let n = match raw {
                        None => 0,
                        Some(v) => st_core::row::lenient_int(v).ok_or_else(|| err("ValueError", "invalid literal for int() with base 10"))?,
                    };
                    return Ok((hits, usize::try_from(n.max(0)).unwrap_or(usize::MAX)));
                }
            }
        }
    }

    fn load(&self, ctx: &CallContext) -> ProviderResult<Vec<Row>> {
        self.snap.get_or_load("stations", ctx, || self.fetch_all(ctx))
    }

    fn fetch_all(&self, ctx: &CallContext) -> ProviderResult<Vec<Row>> {
        let mut rows: Vec<Row> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let take = |mapped: Vec<Row>, rows: &mut Vec<Row>, seen: &mut HashSet<String>| {
            for r in mapped {
                if seen.insert(r.url.clone()) {
                    rows.push(r);
                }
            }
        };
        let (hits, total) = self.fetch_page(ctx, 0)?;
        if total == 0 && !hits.is_empty() {
            // stations without a usable total (0, false, null or "") are one page of a directory of unknown size
            return Err(err("ValueError", "iHeart station page has an unusable total"));
        }
        if hits.is_empty() && total > 0 {
            return Err(err("ValueError", "iHeart station directory ended before its reported total"));
        }
        take(Self::map(&hits)?, &mut rows, &mut seen);
        let mut offset = hits.len();
        drop(hits);
        if offset == PAGE && offset < total {
            // a full first page: the rest of the directory goes out together and comes back in page order
            let end = total.min(SAFETY_CAP);
            let mut offsets = Vec::new();
            let mut at = PAGE;
            while at < end {
                offsets.push(at);
                at += PAGE;
            }
            let pages = fan_out(ctx, &offsets, 4, |at| {
                let (raw, _) = self.fetch_page(ctx, *at)?;
                Ok((raw.len(), Self::map(&raw)?))
            })?;
            for (count, later) in pages {
                if count == 0 {
                    return Err(err("ValueError", "iHeart station directory ended before its reported total"));
                }
                offset += count;
                take(later, &mut rows, &mut seen);
            }
            if offset < total.min(SAFETY_CAP) {
                return Err(err("ValueError", "iHeart station directory ended before its reported total"));
            }
        } else {
            while offset < total && offset < SAFETY_CAP {
                let (hits, _) = self.fetch_page(ctx, offset)?;
                if hits.is_empty() {
                    return Err(err("ValueError", "iHeart station directory ended before its reported total"));
                }
                offset += hits.len();
                take(Self::map(&hits)?, &mut rows, &mut seen);
            }
        }
        if total > 0 && offset < total {
            return Err(err("ValueError", "iHeart directory exceeds its supported safety limit"));
        }
        Ok(rows)
    }

    fn genre(station: &serde_json::Map<String, Value>) -> ProviderResult<String> {
        let genres = station.get("genres").filter(|g| is_truthy(g));
        let list = match genres {
            None => return Ok("Other".into()),
            Some(Value::Array(a)) => a,
            Some(Value::Object(_)) => return Err(err("KeyError", "0")),
            Some(Value::String(_)) => return Ok("Other".into()),
            Some(_) => return Err(err("TypeError", "genres is not iterable")),
        };
        let name = |g: &Value| g.get("name").filter(|n| is_truthy(n)).map(value_text).unwrap_or_else(|| "Other".into());
        for g in list {
            if g.is_object() && g.get("primary").is_some_and(is_truthy) {
                return Ok(name(g));
            }
        }
        if let Some(first) = list.first() {
            if first.is_object() {
                return Ok(name(first));
            }
        }
        Ok("Other".into())
    }

    fn map(hits: &[Value]) -> ProviderResult<Vec<Row>> {
        let mut out = Vec::with_capacity(hits.len());
        let empty_map = serde_json::Map::new();
        for s in hits {
            let Some(o) = s.as_object() else { return Err(err("AttributeError", "hit has no attribute 'get'")) };
            let st = match o.get("streams").filter(|x| is_truthy(x)) {
                None => &empty_map,
                Some(Value::Object(m)) => m,
                Some(_) => return Err(err("AttributeError", "streams has no attribute 'get'")),
            };
            let url = ["secure_shoutcast_stream", "secure_hls_stream", "shoutcast_stream", "hls_stream"]
                .iter()
                .find_map(|k| st.get(*k).filter(|v| is_truthy(v)))
                .map(value_text)
                .unwrap_or_default();
            if url.is_empty() {
                continue;
            }
            let mk = match o.get("markets").filter(|x| is_truthy(x)) {
                None => &empty_map,
                Some(Value::Array(a)) => match a.first() {
                    Some(Value::Object(m)) => m,
                    Some(_) => return Err(err("AttributeError", "market has no attribute 'get'")),
                    None => &empty_map,
                },
                Some(_) => return Err(err("KeyError", "0")),
            };
            let get = |m: &serde_json::Map<String, Value>, k: &str| m.get(k).filter(|x| is_truthy(x)).map(value_text).unwrap_or_default();
            let city = mk.get("city").filter(|x| is_truthy(x)).map(value_text).unwrap_or_default();
            let state = mk.get("stateAbbreviation").filter(|x| is_truthy(x)).map(value_text).unwrap_or_default();
            // the national "Digital" market carries the placeholder `states/US-NAT`: a station list with no state
            let national = state == "states/US-NAT";
            let state = if national { "National".to_string() } else { state.trim_start_matches("states/").to_string() };
            let loc_state = if national { String::new() } else { state.clone() };
            let loc = [city.clone(), loc_state].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(", ");
            let tag = st_core::compat::strip(&format!("{} {}", get(o, "band"), get(o, "callLetters"))).to_string();
            let name = o.get("name").filter(|x| is_truthy(x)).or_else(|| o.get("callLetters").filter(|x| is_truthy(x))).map(value_text).unwrap_or_default();
            let mut r = Row::make(&name, &url);
            let id = get(o, "id");
            if !id.is_empty() {
                r.homepage = format!("https://www.iheart.com/live/{id}/");
            }
            r.genre = Self::genre(o)?;
            r.country = mk.get("country").filter(|x| is_truthy(x)).map(value_text).unwrap_or_else(|| "US".into());
            r.description = [loc, tag].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" \u{b7} ");
            r.favicon = o.get("logo").filter(|x| is_truthy(x)).map(value_text).unwrap_or_default();
            r.format = "audio/aac".into();
            r.listformat = "url".into();
            // the market and the broadcaster's own details as fields of their own
            let txt = |k: &str| match o.get(k) {
                Some(Value::String(s)) => s.clone(),
                _ => String::new(),
            };
            let market_city = mk.get("city").and_then(Value::as_str).unwrap_or_default().to_string();
            for (key, v) in [("city", market_city), ("state", state), ("freq", txt("freq")), ("band", txt("band")), ("tagline", txt("description"))] {
                if !v.is_empty() {
                    r.extra.push((key.into(), ExtraValue::Text(v)));
                }
            }
            if let Some(n) = o.get("cume").and_then(Value::as_i64).filter(|n| *n > 0) {
                r.extra.push(("audience".into(), ExtraValue::Int(n)));
            }
            r.push_extra("call_letters", o.get("callLetters"));
            r.push_extra("station_format", o.get("format"));
            r.push_extra("owner", o.get("provider"));
            let genres: Vec<String> = o.get("genres").and_then(Value::as_array).into_iter().flatten().filter_map(|g| g.get("name").filter(|n| is_truthy(n)).map(value_text)).collect();
            r.push_extra_text("genres", genres.join(", "));
            r.push_extra("site", o.get("website"));
            out.push(r);
        }
        Ok(out)
    }
}

impl Default for IHeart {
    fn default() -> Self {
        IHeart::new()
    }
}

impl Provider for IHeart {
    fn meta(&self) -> ProviderMeta {
        let mut m = ProviderMeta::new(ID, "iHeartRadio");
        m.set_fields(&["genre", "country", "description", "homepage"]);
        m.description = "iHeartRadio \u{2014} official US AM/FM broadcast stations.".into();
        m.homepage = "https://www.iheart.com/".into();
        m.priority = Priority::Standard;
        m.icon_emoji = Some("\u{2764}".into());
        m.category_pins = vec![ALL.into()];
        m.all_category = Some(ALL.into());
        m.extra_columns = vec![
            ExtraColumn { label: "City".into(), key: "city".into(), kind: ExtraKind::Text, shown: false },
            ExtraColumn { label: "State".into(), key: "state".into(), kind: ExtraKind::Text, shown: true },
            ExtraColumn { label: "Frequency".into(), key: "freq".into(), kind: ExtraKind::Text, shown: false },
            ExtraColumn { label: "Band".into(), key: "band".into(), kind: ExtraKind::Text, shown: false },
            ExtraColumn { label: "Audience".into(), key: "audience".into(), kind: ExtraKind::Int, shown: true },
            ExtraColumn { label: "Tagline".into(), key: "tagline".into(), kind: ExtraKind::Text, shown: false },
            ExtraColumn::new("Call letters", "call_letters", ExtraKind::Text, true),
            ExtraColumn::new("Station format", "station_format", ExtraKind::Text, false),
            ExtraColumn::new("Owner", "owner", ExtraKind::Text, false),
            ExtraColumn::new("Genres", "genres", ExtraKind::Text, false),
            ExtraColumn::new("Station site", "site", ExtraKind::Text, false),
        ];
        m
    }

    fn invalidate_cache(&self) {
        self.snap.invalidate();
    }

    fn update_categories(&self, ctx: &CallContext) -> ProviderResult<Vec<String>> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for r in self.load(ctx)? {
            if !r.genre.is_empty() {
                *counts.entry(r.genre).or_default() += 1;
            }
        }
        let mut out = vec![ALL.to_string()];
        out.extend(counts.into_iter().filter(|(_, n)| *n >= 8).map(|(g, _)| g));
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
