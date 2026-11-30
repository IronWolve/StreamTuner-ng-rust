//! The song a live stream is announcing now, read from the first title block of its in-stream metadata (ICY): the
//! station is asked for metadata, answers with `icy-metaint` (how many audio bytes sit between two blocks), and each
//! block is a length byte (times 16) followed by text such as `StreamTitle='Artist - Song';`. A stream that sends no such
//! block (HLS, or a server that does not support it) has no song to read.

use st_net::{CancelToken, HttpService, RequestOptions, StopWhen, STREAM_UA};
use std::sync::Arc;
use std::time::Duration;

/// How many blocks are looked at: the first is often empty.
const BLOCKS: usize = 3;

fn metaint(headers: &[(String, String)]) -> usize {
    headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("icy-metaint")).and_then(|(_, v)| v.trim().parse().ok()).unwrap_or(0)
}

/// Has the body arrived far enough to read the song (or to know there is none)?
pub fn enough(headers: &[(String, String)], body: &[u8]) -> bool {
    let step = metaint(headers);
    if step == 0 {
        return true;
    }
    let mut at = step;
    for _ in 0..BLOCKS {
        let Some(len) = body.get(at).map(|b| *b as usize * 16) else { return false };
        if len > 0 {
            return body.len() >= at + 1 + len;
        }
        at += 1 + step;
    }
    true
}

/// The `StreamTitle` of the first metadata block that has one.
pub fn parse_stream_title(step: usize, body: &[u8]) -> Option<String> {
    if step == 0 {
        return None;
    }
    let mut at = step;
    for _ in 0..BLOCKS {
        let len = *body.get(at)? as usize * 16;
        if len > 0 {
            let block = body.get(at + 1..at + 1 + len)?;
            let text = String::from_utf8_lossy(block);
            let text = text.trim_end_matches('\0');
            let start = text.find("StreamTitle='")? + "StreamTitle='".len();
            let rest = &text[start..];
            let end = rest.find("';").or_else(|| rest.rfind('\''))?;
            let title = rest[..end].trim();
            return if title.is_empty() { None } else { Some(title.to_string()) };
        }
        at += 1 + step;
    }
    None
}

/// The first stream address inside a playlist's text.
fn first_stream(text: &str) -> Option<String> {
    let at = text.find("http://").into_iter().chain(text.find("https://")).min()?;
    let rest = &text[at..];
    let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
    Some(rest[..end].to_string())
}

/// The song a station is announcing now, or `None` when its stream does not say (or cannot be reached).
pub fn stream_title(http: &HttpService, url: &str) -> Option<String> {
    stream_title_cancellable(http, url, None)
}

pub(crate) fn stream_title_cancellable(http: &HttpService, url: &str, cancel: Option<&CancelToken>) -> Option<String> {
    let mut server = url.to_string();
    if url.contains(".pls") || url.contains(".m3u") || url.contains(".asx") || url.contains("tunein-station") || url.contains("Tune.ashx") {
        let mut o = RequestOptions { cancel: cancel.cloned(), ..RequestOptions::default() };
        o.timeout = Duration::from_secs(6);
        server = first_stream(&http.get_text(url, &o).ok()?)?;
    }
    let mut o = RequestOptions { cancel: cancel.cloned(), ..RequestOptions::default() };
    o.timeout = Duration::from_secs(8);
    o.max_bytes = 400_000;
    o.headers = vec![("User-Agent".into(), STREAM_UA.into()), ("Icy-MetaData".into(), "1".into())];
    o.stop_when = Some(StopWhen(Arc::new(enough)));
    let r = http.request(&server, &o).ok()?;
    parse_stream_title(metaint(&r.headers), &r.body)
}

#[cfg(test)]
include!("songs.tests.rs");
