//! `clean_icy_title` (plan 5.5, R8 §1.11): some streams (notably iHeart) stuff the ICY title with metadata tags.

use regex::Regex;
use std::collections::HashMap;
use std::sync::OnceLock;

fn strip_ws(s: &str) -> &str {
    st_core::compat::strip(s)
}

pub fn clean_icy_title(title: &str) -> String {
    static KV: OnceLock<Regex> = OnceLock::new();
    static OLD: OnceLock<Regex> = OnceLock::new();
    static TEXT: OnceLock<Regex> = OnceLock::new();
    static JUNK: OnceLock<Regex> = OnceLock::new();
    if title.is_empty() {
        return String::new();
    }
    let title = strip_ws(title);
    if !title.contains("=\"") {
        let cleaned = title.trim_matches(|c: char| c == ' ' || c == ',' || c == '-');
        return if cleaned.is_empty() { title.to_string() } else { cleaned.to_string() };
    }
    let kv_re = KV.get_or_init(|| Regex::new(r#"(\w+)="([^"]*)""#).unwrap());
    let kv: HashMap<&str, &str> = kv_re.captures_iter(title).filter_map(|c| Some((c.get(1)?.as_str(), c.get(2)?.as_str()))).collect();
    let nonempty = |k: &str| kv.get(k).is_some_and(|v| !v.is_empty());
    if nonempty("title") || nonempty("artist") {
        let artist = strip_ws(kv.get("artist").copied().unwrap_or(""));
        let song = strip_ws(kv.get("title").copied().unwrap_or(""));
        if !artist.is_empty() && !song.is_empty() {
            return if artist.to_lowercase() == song.to_lowercase() { song.to_string() } else { format!("{artist} - {song}") };
        }
        return if song.is_empty() { artist.to_string() } else { song.to_string() };
    }
    if title.contains("text=\"") {
        let old = OLD.get_or_init(|| Regex::new(r#"^(.*?)\s*-\s*text="([^"]*)""#).unwrap());
        if let Some(m) = old.captures(title) {
            let artist = strip_ws(&m[1]);
            let song = strip_ws(&m[2]);
            return if !artist.is_empty() && !song.is_empty() {
                format!("{artist} - {song}")
            } else if song.is_empty() {
                artist.to_string()
            } else {
                song.to_string()
            };
        }
        let text = TEXT.get_or_init(|| Regex::new(r#"text="([^"]*)""#).unwrap());
        if let Some(m2) = text.captures(title) {
            if !strip_ws(&m2[1]).is_empty() {
                return strip_ws(&m2[1]).to_string();
            }
        }
    }
    let junk = JUNK.get_or_init(|| Regex::new(r#"\s*\b\w+="[^"]*""#).unwrap());
    let cleaned = junk.replace_all(title, "");
    let cleaned = cleaned.trim_matches(|c: char| c == ' ' || c == ',' || c == '-');
    if cleaned.is_empty() { title.to_string() } else { cleaned.to_string() }
}

#[cfg(test)]
include!("icy.tests.rs");
