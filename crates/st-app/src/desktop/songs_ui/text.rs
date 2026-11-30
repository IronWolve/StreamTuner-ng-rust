//! Time labels, the filter words, CSV text and the web search of the song history.

use super::*;

// ---------------------------------------------------------------- time labels

/// Days since 1970 of a civil date (proleptic Gregorian).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil date of a day count since 1970.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Seconds since 1970 as the machine writes a moment: `2026-11-08T23:09:43Z`.
pub(crate) fn utc_text(at: i64) -> String {
    let days = at.div_euclid(86_400);
    let secs = at.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", secs / 3600, (secs % 3600) / 60, secs % 60)
}

/// A moment as the viewer's clock shows it: `(day as YYYY-MM-DD, time as 3:09 PM)`. The time keeps the figure space
/// before a one-digit hour so the minutes of a column line up.
pub(crate) fn split_when(local: &str) -> (String, String) {
    match local.split_once(' ') {
        Some((day, time)) if day.len() == 10 => (day.to_string(), time.to_string()),
        _ => (String::new(), local.to_string()),
    }
}

/// The local day and time of an entry.
pub(super) fn local_parts(at: i64) -> (String, String) {
    split_when(&st_ui::table::local_seconds(at).unwrap_or_else(|| utc_text(at)))
}

fn ymd(day: &str) -> Option<(i64, u32, u32)> {
    let mut it = day.split('-');
    let y = it.next()?.parse().ok()?;
    let m = it.next()?.parse().ok()?;
    let d = it.next()?.parse().ok()?;
    (it.next().is_none() && (1..=12).contains(&m) && (1..=31).contains(&d)).then_some((y, m, d))
}

const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const WEEKDAYS: [&str; 7] = ["Thursday", "Friday", "Saturday", "Sunday", "Monday", "Tuesday", "Wednesday"];

/// The heading of a day group: `Today`, `Yesterday`, the weekday and date within the last week, the date with the
/// month written out after that, and the year as well once it is another year. Both are local `YYYY-MM-DD` days.
pub(crate) fn day_label(day: &str, today: &str) -> String {
    let (Some((y, m, d)), Some((ty, tm, td))) = (ymd(day), ymd(today)) else { return day.to_string() };
    let days = days_from_civil(y, m, d);
    let ago = days_from_civil(ty, tm, td) - days;
    let month = MONTHS[(m - 1) as usize];
    match ago {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        2..=6 => format!("{}, {month} {d}", WEEKDAYS[days.rem_euclid(7) as usize]),
        _ if y == ty => format!("{month} {d}"),
        _ => format!("{month} {d}, {y}"),
    }
}

/// The full local moment of an entry for the clipboard, tooltips and CSV: `2026-11-08 3:09 PM` (no figure space).
pub(crate) fn full_time(at: i64) -> String {
    st_ui::table::local_seconds(at).unwrap_or_else(|| utc_text(at)).replace('\u{2007}', "")
}

// ---------------------------------------------------------------- filter, text

/// The words typed in the filter box, lower case; an empty list means no filter.
pub(crate) fn filter_words(text: &str) -> Vec<String> {
    text.split_whitespace().map(st_core::compat::case_fold).collect()
}

pub(super) fn song_search_text(e: &SongEntry) -> String {
    let mut hay = String::with_capacity(e.song.len() + e.station.len() + e.source.len() + 2);
    for (i, part) in [&e.song, &e.station, &e.source].into_iter().enumerate() {
        if i > 0 {
            hay.push(' ');
        }
        st_core::compat::push_case_folded(&mut hay, part);
    }
    hay
}

#[cfg(test)]
pub(crate) fn entry_matches(e: &SongEntry, words: &[String]) -> bool {
    let hay = song_search_text(e);
    words.iter().all(|w| hay.contains(w))
}

/// One CSV cell: the shared helper (the one station exports use) first makes a leading `=`, `+`, `-`, `@`, tab or line
/// break harmless to a spreadsheet, then the text is quoted when it needs it.
fn csv_cell(s: &str) -> String {
    let s = st_core::security::csv_cell(s, &[]);
    if s.contains([',', '"', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s }
}

/// The entries as CSV: a header, then one line each with the local time, artist, title, station, feed and the station's
/// address with any password hidden.
pub(crate) fn csv_text(entries: &[&SongEntry]) -> String {
    let mut s = String::from("Time,Artist,Title,Station,Source,URL\r\n");
    for e in entries {
        let (artist, title) = e.artist_title();
        s.push_str(&format!("{},{},{},{},{},{}\r\n", csv_cell(&full_time(e.at)), csv_cell(artist), csv_cell(title), csv_cell(&e.station), csv_cell(&e.source), csv_cell(&redact_url(&e.url))));
    }
    s
}

/// The "Search the web for this song" menu item: opens the default browser on a search for the song. Used by every
/// menu that has a song to offer (the player bar, a station row, this window's rows).
pub(crate) fn search_item(song: &str) -> PopupMenuItem {
    web_search_item("Search the web for this song", song)
}

/// "Search the web for this station": the same for a station whose song is not known (a saved favorite, for one).
pub(crate) fn station_search_item(title: &str) -> PopupMenuItem {
    web_search_item("Search the web for this station", title)
}

pub(super) fn web_search_item(label: &'static str, text: &str) -> PopupMenuItem {
    let url = search_url(text);
    let disabled = url.is_empty();
    PopupMenuItem::new(label).disabled(disabled).on_click(move |_e, _w, cx| {
        if !url.is_empty() {
            cx.open_url(&url);
        }
    })
}

/// The file a song-history CSV export writes: the chosen path, with `.csv` added when missing.
pub(super) fn csv_export_path(path: std::path::PathBuf) -> std::path::PathBuf {
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("csv")) {
        path
    } else {
        st_store::files::append_extension(path, "csv")
    }
}

/// A web search for the song or the station, as an `https` address. Blank text gives an empty address.
/// Runs of space become one space, and the text is cut at 200 characters, before it is encoded.
pub(crate) fn search_url(song: &str) -> String {
    let words: String = song.split_whitespace().collect::<Vec<_>>().join(" ");
    let words: String = words.chars().take(200).collect();
    if words.is_empty() {
        return String::new();
    }
    let q: String = url::form_urlencoded::byte_serialize(words.as_bytes()).collect();
    format!("https://duckduckgo.com/?q={q}")
}

/// What a song's row says in its tooltip.
pub(super) fn row_tip(e: &SongEntry) -> String {
    format!("{}\n{}  \u{b7}  {}\n{}", e.song, e.station, e.source, full_time(e.at))
}

pub(super) fn replay_row(e: &SongEntry) -> Row {
    Row { title: e.station.clone(), url: e.url.clone(), listformat: e.listformat.clone(), source: Some(e.cid.clone()), ..Row::default() }
}
