//! The address people see for a station whose stored address is only a routing token. The table (cell, sort, Fields
//! box), the status line, Station Info and Copy URL all ask here; what is stored and played is not touched.

use std::borrow::Cow;
use std::sync::{Arc, RwLock};

/// The public, credential-free address behind a stored one, if its source knows one.
pub type AddressFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

static PROVIDER: RwLock<Option<AddressFn>> = RwLock::new(None);

pub fn set_provider(f: AddressFn) {
    *PROVIDER.write().unwrap_or_else(|e| e.into_inner()) = Some(f);
}

/// The name of the service a row came from, as the window knows the services.
pub type SourceFn = Arc<dyn Fn(&st_core::Row) -> String + Send + Sync>;

static SOURCE: RwLock<Option<SourceFn>> = RwLock::new(None);

pub fn set_source_provider(f: SourceFn) {
    *SOURCE.write().unwrap_or_else(|e| e.into_inner()) = Some(f);
}

/// Snapshot the installed source-name callback once before scanning many rows.
pub(crate) fn source_provider() -> Option<SourceFn> {
    SOURCE.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The text of the Source column.
pub fn source_of(row: &st_core::Row) -> String {
    source_provider().map(|f| f(row)).unwrap_or_default()
}

/// The address to show for `url`: itself unless it is a token its source can translate.
pub fn shown(url: &str) -> Cow<'_, str> {
    // asked for every row of a sort, so ordinary addresses leave at once
    if !url.starts_with("audioaddict://") {
        return Cow::Borrowed(url);
    }
    let provider = PROVIDER.read().unwrap_or_else(|e| e.into_inner()).clone();
    provider.and_then(|f| f(url)).map_or(Cow::Borrowed(url), Cow::Owned)
}
