//! example: a minimal, heavily commented provider that shows every optional feature. It is compiled for documentation
//! and tests only; it is **not** registered (it has no line in `registry.rs`) and never appears in the sidebar.
//!
//! What a provider supplies (plan 8.2): metadata (`meta`), categories, a station list per category (optionally paged,
//! with a search), and optionally a `resolve_url` for services whose list URLs must be turned into a playable stream
//! first. Everything a provider returns is normalised by the host, so a provider only has to fill a `Row`.
//!
//! This example reads one JSON list from a URL of your choice:
//! `[{"name": "...", "stream": "https://...", "genre": "...", "listeners": 12, "lang": "en"}, ...]`.
//!
//! Features shown here:
//! * categories (one per genre) with an `All` category and a pinned order;
//! * paging: `update_streams_page` hands out `PAGE` rows at a time and says whether more follow;
//! * search: `has_search` plus the `search` argument;
//! * `resolve_url`: here it only upgrades `http` to `https`, standing in for a real lookup;
//! * an option (`options_spec`): a choice stored in the settings and read back through `ctx.options`;
//! * an extra column (`extra_columns`): the `lang` field, shown as a table column.

use serde_json::Value;
use st_core::{ExtraColumn, ExtraKind, ExtraValue, Row};
use st_host::{CallContext, OptionSpec, PageResult, Priority, Provider, ProviderError, ProviderMeta, ProviderResult};

pub const ID: &str = "example";
const ALL: &str = "All";
const PAGE: usize = 2;

pub struct Example {
    /// Where the JSON list is read from; a real provider has this as a constant.
    url: String,
}

impl Example {
    pub fn new(url: &str) -> Example {
        Example { url: url.into() }
    }

    fn fetch(&self, ctx: &CallContext) -> ProviderResult<Vec<Value>> {
        let origin = "example::fetch";
        // Always go through `ctx.http`: it applies TLS, the redirect rules, size caps and cancellation for you.
        let data = ctx.http.get_json(&self.url, &ctx.request()).map_err(|e| ProviderError::from_net(e, origin))?;
        match data {
            Value::Array(a) => Ok(a),
            // Errors are `Type: message`; the host adds `[origin]` and redacts secrets.
            _ => Err(ProviderError::new("ValueError", "the list is not an array", origin)),
        }
    }

    fn rows(&self, ctx: &CallContext, category: &str, search: Option<&str>) -> ProviderResult<Vec<Row>> {
        let q = search.filter(|s| !s.is_empty()).map(str::to_lowercase);
        let mut out = Vec::new();
        for item in self.fetch(ctx)? {
            let text = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            if category != ALL && text("genre") != category {
                continue;
            }
            if q.as_ref().is_some_and(|q| !text("name").to_lowercase().contains(q)) {
                continue;
            }
            // `Row::make` strips the title and URL and defaults `listformat` to `pls`; set what you know.
            let mut row = Row::make(&text("name"), &text("stream"));
            row.genre = text("genre");
            row.listeners = st_core::to_count(item.get("listeners"));
            // Extra columns carry values the built-in columns do not have; they must be declared in `meta`.
            row.extra.push(("lang".into(), ExtraValue::Text(text("lang"))));
            out.push(row);
        }
        Ok(out)
    }
}

impl Provider for Example {
    fn meta(&self) -> ProviderMeta {
        let mut m = ProviderMeta::new(ID, "Example");
        m.description = "A teaching provider: categories, paging, search, resolve, options and extra columns.".into();
        m.priority = Priority::Optional; // optional providers are off until the user enables them
        m.has_search = true;
        m.needs_resolve = true;
        m.page_size = Some(PAGE);
        m.overrides_page = true;
        m.category_pins = vec![ALL.into()];
        m.all_category = Some(ALL.into());
        m.extra_columns = vec![ExtraColumn { label: "Language".into(), key: "lang".into(), kind: ExtraKind::Text, shown: true }];
        m.options_spec = vec![OptionSpec::Choice {
            key: "example_scheme".into(),
            label: "Stream scheme".into(),
            default: "https".into(),
            choices: vec![("Prefer HTTPS".into(), "https".into()), ("Keep as listed".into(), "keep".into())],
        }];
        m
    }

    fn update_categories(&self, ctx: &CallContext) -> ProviderResult<Vec<String>> {
        let mut genres: Vec<String> = self.fetch(ctx)?.iter().filter_map(|i| i.get("genre").and_then(Value::as_str)).map(str::to_string).collect();
        genres.sort();
        genres.dedup();
        let mut out = vec![ALL.to_string()];
        out.extend(genres);
        Ok(out)
    }

    fn update_streams(&self, ctx: &CallContext, category: &str, search: Option<&str>) -> ProviderResult<Vec<Row>> {
        self.rows(ctx, category, search)
    }

    /// Paging: return one slice and say whether more follow. The host fills `next_offset` from the limit you were given.
    fn update_streams_page(&self, ctx: &CallContext, category: &str, offset: usize, limit: Option<usize>, search: Option<&str>) -> ProviderResult<PageResult> {
        let all = self.rows(ctx, category, search)?;
        let step = limit.unwrap_or(PAGE).max(1);
        let end = (offset + step).min(all.len());
        let rows = all.get(offset..end).map(<[Row]>::to_vec).unwrap_or_default();
        Ok(PageResult::Page { rows, has_more: end < all.len(), next_offset: None, complete: true, errors: Vec::new() })
    }

    /// Turn a list URL into the URL the player should open. The host checks that the result is a valid stream URL.
    fn resolve_url(&self, ctx: &CallContext, row: &Row) -> ProviderResult<Row> {
        let scheme = ctx.options.get("example_scheme").unwrap_or_else(|| "https".into());
        let mut out = row.clone();
        if scheme == "https" {
            if let Some(rest) = row.url.strip_prefix("http://") {
                out.url = format!("https://{rest}");
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
