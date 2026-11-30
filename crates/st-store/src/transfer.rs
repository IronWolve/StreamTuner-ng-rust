//! Backup and CSV import/export (plan 6.6). The port's backup carries `schema`; a backup without it
//! is read as the original's (`bookmarks.favourite`), import only.

use crate::error::{Result, StoreError};
use crate::files::SCHEMA;
use serde_json::{Map, Value};
use st_core::identity::{APP_ID, VERSION};
use st_core::compat::{strip, title_case};
use st_core::row::{station_rows, Row};
use st_core::security::{csv_cell, scrub_data, valid_url, tokenized_url, MAX_IMPORT_BYTES, MAX_ROWS};

pub const COLUMN_NAMES: [&str; 10] =
    ["title", "genre", "bitrate", "format", "listeners", "votes", "country", "description", "playing", "url"];

/// Build the backup document (already scrubbed of secrets and URL queries).
pub fn export_backup(
    settings: &Map<String, Value>,
    bookmarks: Option<(Vec<Row>, Vec<Row>)>,
    local: Option<Vec<Row>>,
    secrets: &[String],
    exported_unix: i64,
) -> Value {
    let rows = |r: &[Row]| Value::Array(r.iter().map(Row::to_value).collect());
    let mut m = Map::new();
    m.insert("schema".into(), SCHEMA.into());
    m.insert("app".into(), APP_ID.into());
    m.insert("version".into(), VERSION.into());
    m.insert("exported".into(), exported_unix.into());
    m.insert("settings".into(), Value::Object(settings.clone()));
    m.insert(
        "bookmarks".into(),
        bookmarks.map_or(Value::Null, |(f, h)| {
            let mut b = Map::new();
            b.insert("favorites".into(), rows(&f));
            b.insert("history".into(), rows(&h));
            Value::Object(b)
        }),
    );
    m.insert(
        "local".into(),
        local.map_or(Value::Null, |s| {
            let mut b = Map::new();
            b.insert("stations".into(), rows(&s));
            Value::Object(b)
        }),
    );
    scrub_data(&Value::Object(m), 0, secrets)
}

/// Whether a backup document holds stations in `(bookmarks, local)`, in either of the two formats Import reads.
pub fn backup_holds(bytes: &[u8]) -> (bool, bool) {
    let Ok(doc) = serde_json::from_slice::<Value>(bytes) else { return (false, false) };
    if doc.get("app").and_then(Value::as_str) != Some(APP_ID) {
        return (false, false);
    }
    let holds = |container: &str, keys: &[&str]| {
        keys.iter().any(|key| doc.get(container).and_then(|c| c.get(key)).and_then(Value::as_array).is_some_and(|a| !a.is_empty()))
    };
    (holds("bookmarks", &["favorites", "favourite", "history"]), holds("local", &["stations"]))
}

/// A parsed backup, ready to merge.
#[derive(Debug, Clone, Default)]
pub struct BackupImport {
    pub settings: Map<String, Value>,
    pub favorites: Value,
    pub history: Value,
    pub stations: Value,
}

/// Validate and parse a backup file's bytes.
pub fn parse_backup(bytes: &[u8]) -> Result<BackupImport> {
    if bytes.len() as u64 > MAX_IMPORT_BYTES {
        return Err(StoreError::msg("Backup exceeds the import size limit"));
    }
    let v: Value = serde_json::from_slice(bytes).map_err(|e| StoreError::msg(format!("JSONDecodeError: {e}")))?;
    let mut obj = match v {
        Value::Object(m) if m.get("app").and_then(Value::as_str) == Some(APP_ID) => m,
        _ => return Err(StoreError::msg("This is not a StreamTuner-ng backup")),
    };
    let original_format = !obj.contains_key("schema");
    if let Some(s) = obj.get("schema") {
        match s.as_i64() {
            Some(n) if n > SCHEMA => return Err(StoreError::msg("This backup was made by a newer version of StreamTuner-ng")),
            Some(n) if n >= 1 => {}
            _ => return Err(StoreError::msg("This is not a StreamTuner-ng backup")),
        }
    }
    let settings = match obj.shift_remove("settings") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => allowed_settings(&m),
        Some(_) => return Err(StoreError::msg("Backup settings must be an object")),
    };
    let take_container = |obj: &mut Map<String, Value>, k: &str| -> Result<Map<String, Value>> {
        match obj.shift_remove(k) {
            None | Some(Value::Null) => Ok(Map::new()),
            Some(Value::Object(m)) => Ok(m),
            Some(_) => Err(StoreError::msg("Backup station containers must be objects")),
        }
    };
    let (mut b, mut l) = (take_container(&mut obj, "bookmarks")?, take_container(&mut obj, "local")?);
    drop(obj);
    let fav_key = if original_format { "favourite" } else { "favorites" };
    let take_list = |m: &mut Map<String, Value>, k: &str| -> Result<Value> {
        match m.shift_remove(k) {
            None => Ok(Value::Array(vec![])),
            Some(Value::Array(a)) if a.len() <= MAX_ROWS => Ok(Value::Array(a)),
            Some(_) => Err(StoreError::msg("Backup station list is invalid or too large")),
        }
    };
    Ok(BackupImport {
        settings,
        favorites: take_list(&mut b, fav_key)?,
        history: take_list(&mut b, "history")?,
        stations: take_list(&mut l, "stations")?,
    })
}

/// The settings allow-list (plan 6.6): exact types, strings up to 4,096 characters.
pub fn allowed_settings(src: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for (k, v) in src {
        let ok = match k.as_str() {
            "theme" | "app_font_family" | "audioaddict_quality" | "station_icon_mode" | "visualization" | "tray_icon" => {
                v.as_str().is_some_and(|s| s.chars().count() <= 4096)
            }
            "app_font_size" | "volume" | "io_threads" | "wallpaper_dim" => v.is_i64() || v.is_u64(),
            "notifications" | "normalize" | "show_album_art" | "show_vu" | "wallpaper_enabled" | "tray_enabled" | "tray_close" => {
                v.is_boolean()
            }
            "visible_columns" => {
                if let Value::Array(a) = v {
                    if a.len() <= 10 {
                        let cols: Vec<Value> =
                            a.iter().filter(|x| x.as_str().is_some_and(|s| COLUMN_NAMES.contains(&s))).cloned().collect();
                        out.insert(k.clone(), Value::Array(cols));
                    }
                }
                false
            }
            _ => false,
        };
        if ok {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

fn csv_quote(cell: &str) -> String {
    if cell.contains([',', '"', '\r', '\n']) { format!("\"{}\"", cell.replace('"', "\"\"")) } else { cell.to_string() }
}

/// CSV text for a list. `labels` maps an extra key to its displayed label.
pub fn export_csv(rows: &[Row], secrets: &[String], labels: &dyn Fn(&str) -> Option<String>) -> String {
    let mut extras: Vec<String> = Vec::new();
    for r in rows {
        for (k, _) in &r.extra {
            if !extras.contains(k) && extras.len() < 12 {
                extras.push(k.clone());
            }
        }
    }
    let mut head: Vec<String> =
        ["Title", "URL", "Genre", "Country", "Bitrate", "Format", "Homepage"].iter().map(|s| s.to_string()).collect();
    for k in &extras {
        head.push(labels(k).unwrap_or_else(|| title_case(&k.replace('_', " "))));
    }
    let mut out = head.iter().map(|c| csv_quote(&csv_cell(c, secrets))).collect::<Vec<_>>().join(",");
    out.push_str("\r\n");
    for r in rows {
        let mut cells = vec![
            r.title.clone(),
            r.url.clone(),
            r.genre.clone(),
            r.country.clone(),
            r.bitrate.to_string(),
            r.format.clone(),
            r.homepage.clone(),
        ];
        for k in &extras {
            cells.push(match r.extra.iter().find(|(x, _)| x == k) {
                None => String::new(),
                Some((_, st_core::ExtraValue::Text(s))) => s.clone(),
                Some((_, st_core::ExtraValue::Int(i))) => i.to_string(),
                Some((_, st_core::ExtraValue::Float(f))) => st_core::compat::float_repr(*f),
            });
        }
        out.push_str(&cells.iter().map(|c| csv_quote(&csv_cell(c, secrets))).collect::<Vec<_>>().join(","));
        out.push_str("\r\n");
    }
    out
}

/// What one CSV record may hold. A file inside the byte limit can still be millions of commas or empty lines, and each
/// would become an allocated cell or record if it were read in full.
const MAX_CSV_FIELDS: usize = 256;
const MAX_CSV_CELL: usize = 64 * 1024;

struct CsvBounds {
    fields: usize,
    cell: usize,
}

enum CsvStop {
    TooManyFields,
    CellTooLong,
}

/// Reads CSV one record at a time (RFC 4180: quotes, doubled quotes, embedded newlines). A quote opens a quoted
/// section only as the first character of a field; anywhere else it is text, so a stray one (an inch mark) cannot
/// swallow the lines after it.
struct CsvReader<'a> {
    it: std::iter::Peekable<std::str::Chars<'a>>,
    /// The record last read was an empty line.
    blank: bool,
}

impl<'a> CsvReader<'a> {
    fn new(text: &'a str) -> CsvReader<'a> {
        CsvReader { it: text.chars().peekable(), blank: false }
    }

    /// The next record, or `None` at the end. Only the first `keep` cells are stored; the others are read past and
    /// dropped. A record with more than `bounds.fields` cells, or a stored cell longer than `bounds.cell` bytes, stops
    /// the read before it is allocated.
    fn next_record(&mut self, keep: usize, bounds: &CsvBounds) -> std::result::Result<Option<Vec<String>>, CsvStop> {
        let mut row: Vec<String> = Vec::new();
        let mut cell = String::new();
        let (mut done, mut in_q, mut any) = (0usize, false, false);
        let mut field_start = true;
        self.blank = false;
        while let Some(c) = self.it.next() {
            any = true;
            let first = std::mem::replace(&mut field_start, false);
            let mut text = None;
            if in_q {
                if c != '"' {
                    text = Some(c);
                } else if self.it.peek() == Some(&'"') {
                    self.it.next();
                    text = Some('"');
                } else {
                    in_q = false;
                }
            } else {
                match c {
                    '"' if first => in_q = true,
                    ',' => {
                        field_start = true;
                        if done < keep {
                            row.push(std::mem::take(&mut cell));
                        }
                        done += 1;
                        if done >= bounds.fields {
                            return Err(CsvStop::TooManyFields);
                        }
                    }
                    '\r' | '\n' => {
                        // nothing before the line end: not even a comma or an empty pair of quotes
                        self.blank = first && done == 0;
                        if c == '\r' && self.it.peek() == Some(&'\n') {
                            self.it.next();
                        }
                        if done < keep {
                            row.push(cell);
                        }
                        return Ok(Some(row));
                    }
                    _ => text = Some(c),
                }
            }
            if let (Some(ch), true) = (text, done < keep) {
                if cell.len() + ch.len_utf8() > bounds.cell {
                    return Err(CsvStop::CellTooLong);
                }
                cell.push(ch);
            }
        }
        if any {
            if done < keep {
                row.push(cell);
            }
            return Ok(Some(row));
        }
        Ok(None)
    }
}

/// Parse CSV text into records, without a bound on their number or size.
pub fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let (mut reader, mut rows) = (CsvReader::new(text), Vec::new());
    let free = CsvBounds { fields: usize::MAX, cell: usize::MAX };
    while let Ok(Some(rec)) = reader.next_record(usize::MAX, &free) {
        rows.push(rec);
    }
    rows
}

#[derive(Debug, Clone, Default)]
pub struct CsvImport {
    pub rows: Vec<Row>,
    pub invalid: usize,
}

/// Parse a Favorites CSV (plan 6.6): UTF-8, needs a `url` column, at most 100,000 data rows (blank lines count), 256 columns
/// and 64 KiB in a kept cell.
pub fn import_csv(bytes: &[u8]) -> std::result::Result<CsvImport, String> {
    if bytes.len() as u64 > MAX_IMPORT_BYTES {
        return Err("CSV exceeds the import size limit".into());
    }
    // other encodings are refused whole: replacement characters would be saved for good, as a later import does not
    // overwrite a saved station
    let text = std::str::from_utf8(bytes).map_err(|_| "The CSV is not UTF-8; nothing was imported. Save it as UTF-8 and import it again.".to_string())?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let bounds = CsvBounds { fields: MAX_CSV_FIELDS, cell: MAX_CSV_CELL };
    let stop = |s: CsvStop| {
        match s {
            CsvStop::TooManyFields => "CSV has too many columns",
            CsvStop::CellTooLong => "CSV has a cell that is too long",
        }
        .to_string()
    };
    let mut reader = CsvReader::new(text);
    let Some(head) = reader.next_record(MAX_CSV_FIELDS, &bounds).map_err(stop)? else { return Err("The CSV needs a URL column".into()) };
    let names: Vec<String> = head.iter().map(|h| strip(h).to_lowercase()).collect();
    let Some(url_col) = names.iter().position(|n| n == "url") else { return Err("The CSV needs a URL column".into()) };
    let col = |name: &str| names.iter().position(|n| n == name);
    // records are read one at a time and only the columns used below are kept, so rows and cells the importer would
    // drop anyway are never allocated; the row limit stops the read itself
    let keep = ["title", "genre", "country", "homepage", "format", "bitrate"].iter().filter_map(|n| col(n)).fold(url_col, usize::max) + 1;
    let mut out = CsvImport::default();
    let mut seen = 0usize;
    while let Some(rec) = reader.next_record(keep, &bounds).map_err(stop)? {
        seen += 1;
        if seen > MAX_ROWS {
            return Err("CSV has too many rows".into());
        }
        // an empty line is no station and no mistake
        if reader.blank {
            continue;
        }
        let get = |i: Option<usize>| i.and_then(|i| rec.get(i)).map(|s| strip(s).to_string()).unwrap_or_default();
        let url = tokenized_url(&get(Some(url_col)));
        if !valid_url(&url, true, false, false) {
            out.invalid += 1;
            continue;
        }
        let mut r = Row::make(&get(col("title")), &url);
        r.genre = get(col("genre"));
        r.country = get(col("country"));
        r.homepage = get(col("homepage"));
        r.format = get(col("format"));
        let br = get(col("bitrate"));
        r.bitrate = if !br.is_empty() && br.bytes().all(|b| b.is_ascii_digit()) { br.parse().unwrap_or(0) } else { 0 };
        out.rows.push(r);
    }
    // normalise exactly like any other row source
    let v = Value::Array(out.rows.iter().map(Row::to_value).collect());
    out.rows = station_rows(&v, false, None, None, None);
    Ok(out)
}
