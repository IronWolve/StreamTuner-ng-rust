//! Nightride.FM: synthwave / darksynth / retrowave net radio, ad-free.
//!
//! No directory request: a fixed table of eight channels, each a direct MP3 stream. The one
//! interesting part is `resolve_url`: favourites and caches written when the service still used AAC
//! mounts hold `.m4a` URLs, and exactly those eight URLs are rewritten to the `.mp3` mounts at play time.

use st_core::Row;
use st_host::{CallContext, Priority, Provider, ProviderMeta, ProviderResult};

pub const ID: &str = "nightride";
const STREAM: &str = "https://stream.nightride.fm/{}.mp3";

/// (mount, display name, genre)
const CHANNELS: [(&str, &str, &str); 8] = [
    ("nightride", "Nightride", "Synthwave"),
    ("chillsynth", "ChillSynth", "Chillwave"),
    ("datawave", "DataWave", "Synthwave"),
    ("spacesynth", "SpaceSynth", "Spacesynth"),
    ("darksynth", "Darksynth", "Darksynth"),
    ("horrorsynth", "Horror Synth", "Horrorsynth"),
    ("ebsm", "EBSM", "EBM / Industrial"),
    ("rekt", "REKT", "Hard / Aggrotech"),
];

pub struct Nightride;

impl Provider for Nightride {
    fn meta(&self) -> ProviderMeta {
        let mut m = ProviderMeta::new(ID, "Nightride.FM");
        m.set_fields(&["genre", "format"]);
        m.description = "Nightride.FM \u{2014} synthwave / darksynth / retrowave radio (ad-free).".into();
        m.homepage = "https://nightride.fm/".into();
        m.priority = Priority::Standard;
        m.icon_emoji = Some("\u{1F303}".into());
        m.needs_resolve = true;
        m
    }

    fn update_categories(&self, _ctx: &CallContext) -> ProviderResult<Vec<String>> {
        Ok(vec!["Channels".into()])
    }

    fn update_streams(&self, _ctx: &CallContext, _category: &str, search: Option<&str>) -> ProviderResult<Vec<Row>> {
        let q = search.filter(|s| !s.is_empty()).map(str::to_lowercase);
        Ok(CHANNELS
            .iter()
            .filter(|(_, name, _)| q.as_ref().is_none_or(|q| name.to_lowercase().contains(q)))
            .map(|(mount, name, genre)| {
                let mut r = Row::make(name, &STREAM.replace("{}", mount));
                r.genre = (*genre).into();
                r.format = "audio/mpeg".into();
                r.listformat = "url".into();
                r
            })
            .collect())
    }

    fn resolve_url(&self, _ctx: &CallContext, row: &Row) -> ProviderResult<Row> {
        let mut out = row.clone();
        for (mount, _, _) in CHANNELS {
            if row.url == format!("https://stream.nightride.fm/{mount}.m4a") {
                out.url = STREAM.replace("{}", mount);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
