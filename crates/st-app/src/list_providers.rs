//! Favorites (with History) and Local as providers over the stores (plan 5.2, 8.3): their list *loads* go through the
//! airlock like a directory's; their mutations are direct calls on the stores.

use st_core::Row;
use st_host::{CallContext, Priority, Provider, ProviderMeta, ProviderResult};
use st_store::lists::{Bookmarks, LocalStations};

pub const FAVORITES: &str = "bookmarks";
pub const LOCAL: &str = "local";

pub struct BookmarksProvider(pub Bookmarks);

impl Provider for BookmarksProvider {
    fn meta(&self) -> ProviderMeta {
        let mut m = ProviderMeta::new(FAVORITES, "Favorites");
        m.description = "Your starred stations and play history.".into();
        m.priority = Priority::Core;
        m.category_pins = vec!["Favorites".into(), "History".into()];
        m.icon_emoji = Some("\u{2B50}".into());
        m
    }
    fn update_categories(&self, _ctx: &CallContext) -> ProviderResult<Vec<String>> {
        Ok(vec!["Favorites".into(), "History".into()])
    }
    fn update_streams(&self, _ctx: &CallContext, category: &str, search: Option<&str>) -> ProviderResult<Vec<Row>> {
        Ok(self.0.list(category, search))
    }
}

pub struct LocalProvider(pub LocalStations);

impl Provider for LocalProvider {
    fn meta(&self) -> ProviderMeta {
        let mut m = ProviderMeta::new(LOCAL, "Local");
        m.description = "Your own added streams.".into();
        m.priority = Priority::Core;
        m.icon_emoji = Some("\u{1F4C1}".into());
        m
    }
    fn update_categories(&self, _ctx: &CallContext) -> ProviderResult<Vec<String>> {
        Ok(vec!["My Stations".into()])
    }
    fn update_streams(&self, _ctx: &CallContext, _category: &str, search: Option<&str>) -> ProviderResult<Vec<Row>> {
        Ok(self.0.list(search))
    }
}

#[cfg(test)]
include!("list_providers.tests.rs");
