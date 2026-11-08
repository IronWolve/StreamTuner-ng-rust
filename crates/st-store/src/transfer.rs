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
    let obj = match &v {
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
    let settings = match obj.get("settings") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return Err(StoreError::msg("Backup settings must be an object")),
    };
    let empty = Value::Object(Map::new());
    let container = |k: &str| -> Result<Map<String, Value>> {
        match obj.get(k).unwrap_or(&empty) {
            Value::Null => Ok(Map::new()),
            Value::Object(m) => Ok(m.clone()),
            _ => Err(StoreError::msg("Backup station containers must be objects")),
        }
    };
    let (b, l) = (container("bookmarks")?, container("local")?);
    let fav_key = if original_format { "favourite" } else { "favorites" };
    let list = |m: &Map<String, Value>, k: &str| -> Result<Value> {
        match m.get(k) {
            None => Ok(Value::Array(vec![])),
            Some(Value::Array(a)) if a.len() <= MAX_ROWS => Ok(Value::Array(a.clone())),
            Some(_) => Err(StoreError::msg("Backup station list is invalid or too large")),
        }
    };
    Ok(BackupImport {
        settings: allowed_settings(&settings),
        favorites: list(&b, fav_key)?,
        history: list(&b, "history")?,
        stations: list(&l, "stations")?,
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

/// Parse CSV text into records (RFC 4180: quotes, doubled quotes, embedded newlines).
pub fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut in_q = false;
    let mut any = false;
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        any = true;
        if in_q {
            if c == '"' {
                if it.peek() == Some(&'"') {
                    cell.push('"');
                    it.next();
                } else {
                    in_q = false;
                }
            } else {
                cell.push(c);
            }
        } else {
            match c {
                '"' => in_q = true,
                ',' => row.push(std::mem::take(&mut cell)),
                '\r' | '\n' => {
                    if c == '\r' && it.peek() == Some(&'\n') {
                        it.next();
                    }
                    row.push(std::mem::take(&mut cell));
                    rows.push(std::mem::take(&mut row));
                    any = false;
                }
                _ => cell.push(c),
            }
        }
    }
    if any {
        row.push(cell);
        rows.push(row);
    }
    rows
}

#[derive(Debug, Clone, Default)]
pub struct CsvImport {
    pub rows: Vec<Row>,
    pub invalid: usize,
}

/// Parse a Favorites CSV (plan 6.6): needs a `url` column, at most 100,000 data rows.
pub fn import_csv(bytes: &[u8]) -> std::result::Result<CsvImport, String> {
    if bytes.len() as u64 > MAX_IMPORT_BYTES {
        return Err("CSV exceeds the import size limit".into());
    }
    let text = String::from_utf8_lossy(bytes);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let recs = parse_csv(text);
    let Some(head) = recs.first() else { return Err("The CSV needs a URL column".into()) };
    let names: Vec<String> = head.iter().map(|h| strip(h).to_lowercase()).collect();
    let Some(url_col) = names.iter().position(|n| n == "url") else { return Err("The CSV needs a URL column".into()) };
    if recs.len() - 1 > MAX_ROWS {
        return Err("CSV has too many rows".into());
    }
    let col = |name: &str| names.iter().position(|n| n == name);
    let mut out = CsvImport::default();
    for rec in &recs[1..] {
        let get = |i: Option<usize>| i.and_then(|i| rec.get(i)).map(|s| strip(s).to_string()).unwrap_or_default();
        let url = tokenized_url(&get(Some(url_col)));
        if !valid_url(&url, true, false, false) {
            out.invalid += 1;
            continue;
        }
        let mut r = Row::make(&get(col("title")), &url);
        if r.title.is_empty() {
            r.title = url.clone();
        }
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
