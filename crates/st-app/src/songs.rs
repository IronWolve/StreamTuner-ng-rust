//! The song a live stream is announcing now, read from the first title block of its in-stream metadata (ICY): the
//! station is asked for metadata, answers with `icy-metaint` (how many audio bytes sit between two blocks), and each
//! block is a length byte (times 16) followed by text such as `StreamTitle='Artist - Song';`. A stream that sends no such
//! block (HLS, or a server that does not support it) has no song to read.

use st_net::{CancelToken, HttpService, RequestOptions, StopWhen, STREAM_UA};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Smaller or larger block intervals are not real title streams.
const MIN_METAINT: usize = 8;
const MAX_METAINT: usize = 256 * 1024;

fn metaint(headers: &[(String, String)]) -> usize {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("icy-metaint"))
        .and_then(|(_, v)| v.trim().parse().ok())
        .filter(|step| (MIN_METAINT..=MAX_METAINT).contains(step))
        .unwrap_or(0)
}

/// The metadata blocks of a stream body, in order: each `Some` is a non-empty block that has arrived whole. The walk
/// ends at the first block that has not arrived yet (`Err`) or cannot be told.
fn blocks(step: usize, body: &[u8]) -> impl Iterator<Item = Result<&[u8], ()>> {
    let mut at = step;
    let mut done = step == 0;
    std::iter::from_fn(move || {
        if done {
            return None;
        }
        let Some(len) = body.get(at).map(|b| *b as usize * 16) else {
            done = true;
            return Some(Err(()));
        };
        let Some(block) = body.get(at + 1..at + 1 + len) else {
            done = true;
            return Some(Err(()));
        };
        at += 1 + len + step;
        Some(Ok(block))
    })
}

/// Has the body arrived far enough to read the song? A block without a title (empty, or only a link) is passed over,
/// so the answer stays no until a title has come; the request's own size and time limits end a stream that has none.
pub fn enough(headers: &[(String, String)], body: &[u8]) -> bool {
    let step = metaint(headers);
    step == 0 || blocks(step, body).any(|b| b.is_ok_and(|b| block_title(b).is_some()))
}

/// The `StreamTitle` of the first metadata block that has one.
pub fn parse_stream_title(step: usize, body: &[u8]) -> Option<String> {
    blocks(step, body).map_while(Result::ok).find_map(block_title)
}

/// The cleaned title of one metadata block: UTF-8 text, else each byte as one character (older servers), with the
/// same cleaning as a title of the station that plays. `None` when the block has no title or an empty one.
fn block_title(block: &[u8]) -> Option<String> {
    const TAG: &[u8] = b"StreamTitle='";
    if block.is_empty() {
        return None;
    }
    let end = block.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1);
    if end < TAG.len() {
        return None;
    }
    let block = &block[..end];
    if !block.windows(TAG.len()).any(|w| w == TAG) {
        return None;
    }
    let text: std::borrow::Cow<'_, str> = match std::str::from_utf8(block) {
        Ok(text) => std::borrow::Cow::Borrowed(text),
        Err(_) => std::borrow::Cow::Owned(block.iter().map(|b| *b as char).collect()),
    };
    let rest = &text[text.find("StreamTitle='")? + "StreamTitle='".len()..];
    // up to the first quote that is followed by a semicolon, else up to the last quote
    let closing = rest.match_indices('\'').map(|(i, _)| i).find(|i| rest[i + 1..].trim_start().starts_with(';'));
    let end = closing.or_else(|| rest.rfind('\''))?;
    let title = st_player::clean_icy_title(rest[..end].trim());
    (!title.is_empty()).then_some(title)
}

/// The first stream address inside a playlist's text: a `FileN=` entry, else the `href` of a `<ref>` element, else a
/// line that is an address. An address in a title, a comment or another element is not one.
pub(crate) fn first_stream(text: &str) -> Option<String> {
    file_entry(text).or_else(|| ref_href(text)).or_else(|| address_line(text)).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn file_entry(text: &str) -> Option<&str> {
    text.lines().find_map(|line| {
        let line = line.trim_start();
        let rest = &line[line.get(..4).filter(|word| word.eq_ignore_ascii_case("file"))?.len()..];
        let number = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if number == 0 {
            return None;
        }
        rest[number..].trim_start().strip_prefix('=')?.split_whitespace().next()
    })
}

fn ref_href(text: &str) -> Option<&str> {
    // same length as the text, so a place found in it is the same place in the text
    let lower = text.to_ascii_lowercase();
    let mut from = 0;
    while let Some(found) = lower[from..].find("<ref") {
        let start = from + found + "<ref".len();
        if !lower.as_bytes().get(start).is_some_and(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n')) {
            from = start;
            continue;
        }
        let end = lower[start..].find('>').map_or(lower.len(), |e| start + e);
        if let Some((value, quote)) = href_value(&lower[start..end]) {
            let at = start + value;
            if let Some(rel_stop) = text[at..end].find(quote) {
                let stop = at + rel_stop;
                if stop > at {
                    return Some(&text[at..stop]);
                }
            }
        }
        from = start;
    }
    None
}

/// Where the value of the first `href="` (or `href='`) inside an element's text begins, and its opening quote.
fn href_value(tag: &str) -> Option<(usize, char)> {
    let mut from = 0;
    while let Some(found) = tag[from..].find("href") {
        let at = from + found;
        let own_word = tag[..at].chars().next_back().is_none_or(|c| !c.is_alphanumeric() && c != '_');
        let after = tag[at + 4..].trim_start();
        if let Some(value) = after.strip_prefix('=').map(str::trim_start).filter(|_| own_word) {
            if let Some(quote @ ('"' | '\'')) = value.chars().next() {
                return Some((tag.len() - value.len() + 1, quote));
            }
        }
        from = at + 4;
    }
    None
}

fn address_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim_start).find(|line| line.starts_with("http://") || line.starts_with("https://")).and_then(|line| line.split_whitespace().next())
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
    // a stream never ends by itself: the whole read is bounded, not just each wait
    o.deadline = Some(Instant::now() + Duration::from_secs(8));
    o.max_bytes = 400_000;
    o.headers = vec![("User-Agent".into(), STREAM_UA.into()), ("Icy-MetaData".into(), "1".into())];
    o.stop_when = Some(StopWhen(Arc::new(enough)));
    let r = http.request(&server, &o).ok()?;
    parse_stream_title(metaint(&r.headers), &r.body)
}

#[cfg(test)]
include!("songs.tests.rs");
