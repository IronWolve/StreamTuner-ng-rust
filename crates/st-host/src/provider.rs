//! The `Provider` trait (plan 8.2): what a directory supplies. Native providers implement it;
//! the airlock (host.rs) wraps every call.

use st_core::{ExtraColumn, Row};
use st_net::{CancelToken, HttpService};
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    Core,
    Standard,
    Default,
    Optional,
}

impl Priority {
    /// `core`, `standard` and `default` providers are enabled by default.
    pub fn default_on(self) -> bool {
        !matches!(self, Priority::Optional)
    }
}

/// One entry of a provider's `options_spec`.
#[derive(Debug, Clone, PartialEq)]
pub enum OptionSpec {
    Choice { key: String, label: String, choices: Vec<(String, String)>, default: String },
    Secret { key: String, label: String },
}

/// The default sort a provider asks for: a column name and a direction.
#[derive(Debug, Clone, PartialEq)]
pub struct SortSpec {
    pub column: String,
    pub descending: bool,
}

/// Static description of a provider; the host reads it at use time.
#[derive(Debug, Clone)]
pub struct ProviderMeta {
    pub id: String,
    pub title: String,
    pub description: String,
    pub homepage: String,
    pub priority: Priority,
    pub has_search: bool,
    pub needs_resolve: bool,
    pub page_size: Option<usize>,
    pub page_batch_size: Option<usize>,
    /// A continuation can repeat only stations found in other groups while still advancing.
    pub overlapping_pages: bool,
    pub category_sort: bool,
    pub category_pins: Vec<String>,
    pub all_category: Option<String>,
    pub all_chunked: bool,
    pub listeners_category: Option<String>,
    pub default_sort: Option<SortSpec>,
    pub icon_emoji: Option<String>,
    pub options_spec: Vec<OptionSpec>,
    pub extra_columns: Vec<ExtraColumn>,
    /// The built-in fields (column keys such as `genre`, `bitrate`, `format`) this feed's own data really carries: its
    /// table offers these and `extra_columns` as columns to switch on. A value the app only assumes (a fixed codec or
    /// country) is not a field. `Some(empty)`: none; `None`: not declared, every built-in field (Favorites, Local).
    pub fields: Option<Vec<String>>,
    pub local_files: bool,
    pub test_only: bool,
    pub overrides_page: bool,
}

impl ProviderMeta {
    /// Declare the built-in fields this feed fills.
    pub fn set_fields(&mut self, keys: &[&str]) {
        self.fields = Some(keys.iter().map(|k| k.to_string()).collect());
    }

    pub fn new(id: &str, title: &str) -> ProviderMeta {
        ProviderMeta {
            id: id.into(),
            title: title.into(),
            description: String::new(),
            homepage: String::new(),
            priority: Priority::Optional,
            has_search: false,
            needs_resolve: false,
            page_size: None,
            page_batch_size: None,
            overlapping_pages: false,
            category_sort: true,
            category_pins: Vec::new(),
            all_category: None,
            all_chunked: false,
            listeners_category: None,
            default_sort: None,
            icon_emoji: None,
            options_spec: Vec::new(),
            extra_columns: Vec::new(),
            fields: None,
            local_files: false,
            test_only: false,
            overrides_page: false,
        }
    }
}

/// A provider failure: the text is `Type: message`; `origin` is `module::fn` (plan 8.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderError {
    pub text: String,
    pub origin: Option<String>,
}

impl ProviderError {
    pub fn new(kind: &str, message: impl std::fmt::Display, origin: &str) -> ProviderError {
        ProviderError { text: format!("{kind}: {message}"), origin: Some(origin.into()) }
    }

    pub fn from_net(e: st_net::NetError, origin: &str) -> ProviderError {
        ProviderError { text: e.to_string(), origin: Some(origin.into()) }
    }
}

pub type ProviderResult<T> = Result<T, ProviderError>;

/// Where a provider reads its option values (settings and the secret store behind it).
pub trait OptionSource: Send + Sync {
    /// The stored value, or `None` when the key was never set (so a provider can tell "" from missing).
    fn get(&self, key: &str) -> Option<String>;
}

/// An option source with no values (tests and defaults).
pub struct NoOptions;

impl OptionSource for NoOptions {
    fn get(&self, _key: &str) -> Option<String> {
        None
    }
}

/// What a provider call receives: the one HTTP service, a cancel token, the deadline and options.
#[derive(Clone)]
pub struct CallContext {
    pub http: Arc<HttpService>,
    pub cancel: CancelToken,
    pub deadline: Instant,
    pub provider_id: String,
    pub options: Arc<dyn OptionSource>,
    /// A background call (see `Call::background`): its parallel fetches are few and its threads run at a low priority.
    pub background: bool,
}

impl CallContext {
    /// Request options with this call's session key, cancel token and deadline filled in.
    pub fn request(&self) -> st_net::RequestOptions {
        st_net::RequestOptions {
            provider: Some(self.provider_id.clone()),
            cancel: Some(self.cancel.clone()),
            deadline: Some(self.deadline),
            ..st_net::RequestOptions::default()
        }
    }
}

/// What `update_streams_page` returns: a plain list or a page with continuation state.
#[derive(Debug, Clone)]
pub enum PageResult {
    List(Vec<Row>),
    Page { rows: Vec<Row>, has_more: bool, next_offset: Option<usize>, complete: bool, errors: Vec<String> },
}

pub trait Provider: Send + Sync + 'static {
    fn meta(&self) -> ProviderMeta;

    /// Whether the provider ships enabled; the default follows its `priority`.
    fn default_enabled(&self) -> bool {
        self.meta().priority.default_on()
    }

    /// Forget the provider's cached snapshots (advance their generation).
    fn invalidate_cache(&self) {}

    /// A fresh category list: invalidates the snapshots first (Reload and the background refresh call this).
    fn refresh_categories(&self, ctx: &CallContext) -> ProviderResult<Vec<String>> {
        self.invalidate_cache();
        self.update_categories(ctx)
    }

    /// Never called by the application; part of the whitelist of six methods.
    fn refresh_streams(&self, ctx: &CallContext, category: &str, search: Option<&str>) -> ProviderResult<Vec<Row>> {
        self.invalidate_cache();
        self.update_categories(ctx)?;
        self.update_streams(ctx, category, search)
    }

    fn update_categories(&self, ctx: &CallContext) -> ProviderResult<Vec<String>>;

    fn update_streams(&self, ctx: &CallContext, category: &str, search: Option<&str>) -> ProviderResult<Vec<Row>>;

    /// Default adapter: one complete `update_streams` list at offset 0, nothing afterwards.
    fn update_streams_page(
        &self,
        ctx: &CallContext,
        category: &str,
        offset: usize,
        _limit: Option<usize>,
        search: Option<&str>,
    ) -> ProviderResult<PageResult> {
        if offset > 0 {
            return Ok(PageResult::List(Vec::new()));
        }
        Ok(PageResult::List(self.update_streams(ctx, category, search)?))
    }

    /// The credential-free address to show for a stored routing token; `None` when the stored address is the one to
    /// show. Called while the window paints: no network, no secrets.
    fn public_address(&self, _url: &str, _options: &dyn OptionSource) -> Option<String> {
        None
    }

    /// Resolve a row to a playable URL (providers with `needs_resolve`); the default returns the row.
    fn resolve_url(&self, _ctx: &CallContext, row: &Row) -> ProviderResult<Row> {
        Ok(row.clone())
    }
}
