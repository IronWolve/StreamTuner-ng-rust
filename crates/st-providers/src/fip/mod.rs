//! FIP (Radio France): the eclectic French public music station and its themed webradios.
//!
//! There is no directory request: the stations are a fixed table of Icecast mounts, so this
//! provider is the simplest example of a static source. Each row is a direct MP3 stream.
//! Replicated from the original: one category `Channels`, no search of its own, `needs_resolve` off.

use st_core::Row;
use st_host::{CallContext, Priority, Provider, ProviderMeta, ProviderResult};

pub const ID: &str = "fip";
const STREAM: &str = "https://icecast.radiofrance.fr/{}-midfi.mp3";

/// (Icecast mount, display name)
const CHANNELS: [(&str, &str); 11] = [
    ("fip", "FIP"),
    ("fiprock", "FIP Rock"),
    ("fipjazz", "FIP Jazz"),
    ("fipgroove", "FIP Groove"),
    ("fipworld", "FIP Monde"),
    ("fipnouveautes", "FIP Nouveaut\u{e9}s"),
    ("fipreggae", "FIP Reggae"),
    ("fipelectro", "FIP Electro"),
    ("fipmetal", "FIP Metal"),
    ("fippop", "FIP Pop"),
    ("fiphiphop", "FIP Hip-Hop"),
];

pub struct Fip;

impl Provider for Fip {
    fn meta(&self) -> ProviderMeta {
        let mut m = ProviderMeta::new(ID, "FIP");
        m.set_fields(&["genre", "format", "country"]);
        m.description = "FIP (Radio France) \u{2014} eclectic French public radio + themed webradios.".into();
        m.homepage = "https://www.fip.fr/".into();
        m.priority = Priority::Standard;
        m.icon_emoji = Some("\u{1F3B6}".into());
        m
    }

    fn update_categories(&self, _ctx: &CallContext) -> ProviderResult<Vec<String>> {
        Ok(vec!["Channels".into()])
    }

    fn update_streams(&self, _ctx: &CallContext, _category: &str, search: Option<&str>) -> ProviderResult<Vec<Row>> {
        let q = search.filter(|s| !s.is_empty()).map(str::to_lowercase);
        Ok(CHANNELS
            .iter()
            .filter(|(_, name)| q.as_ref().is_none_or(|q| name.to_lowercase().contains(q)))
            .map(|(mount, name)| {
                let mut r = Row::make(name, &STREAM.replace("{}", mount));
                r.genre = "FIP".into();
                r.country = "France".into();
                r.format = "audio/mpeg".into();
                r.listformat = "url".into();
                r
            })
            .collect())
    }
}

#[cfg(test)]
mod tests;
