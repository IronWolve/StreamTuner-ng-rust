//! st-theme: the theme model, the 67 built-in themes (generated data), user-theme validation and
//! loading. GUI-free: it exports plain tokens; the UI crate converts them (plan 9.7).

mod builtin;
pub mod colors;

use serde_json::Value;
use std::path::Path;

pub type Rgb = [u8; 3];

/// A static built-in palette row (generated).
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub id: &'static str,
    pub label: &'static str,
    pub group: Option<&'static str>,
    pub name: Option<&'static str>,
    pub dark: bool,
    pub bg: Rgb,
    pub panel: Rgb,
    pub panel2: Rgb,
    pub text: Rgb,
    pub on: Rgb,
    pub on_text: &'static str,
    pub accent: Rgb,
    pub groove: Rgb,
    pub scroll: Rgb,
    pub scroll_hi: Rgb,
    pub wallpaper: Option<&'static str>,
}

/// A theme: the nine colours plus `on_text`, `dark` and an optional default wallpaper.
#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub id: String,
    pub label: String,
    pub group: Option<String>,
    pub name: Option<String>,
    pub dark: bool,
    pub bg: Rgb,
    pub panel: Rgb,
    pub panel2: Rgb,
    pub text: Rgb,
    pub on: Rgb,
    pub on_text: String,
    pub accent: Rgb,
    pub groove: Rgb,
    pub scroll: Rgb,
    pub scroll_hi: Rgb,
    pub wallpaper: Option<String>,
    pub builtin: bool,
}

impl Theme {
    fn from_palette(p: &Palette) -> Theme {
        Theme {
            id: p.id.into(),
            label: p.label.into(),
            group: p.group.map(Into::into),
            name: p.name.map(Into::into),
            dark: p.dark,
            bg: p.bg,
            panel: p.panel,
            panel2: p.panel2,
            text: p.text,
            on: p.on,
            on_text: p.on_text.into(),
            accent: p.accent,
            groove: p.groove,
            scroll: p.scroll,
            scroll_hi: p.scroll_hi,
            wallpaper: p.wallpaper.map(Into::into),
            builtin: true,
        }
    }

    /// The lit colour (checked buttons, the volume slider): `accent` for Dark and Light, `on` elsewhere.
    pub fn lit(&self) -> Rgb {
        if self.id == "dark" || self.id == "light" { self.accent } else { self.on }
    }

    /// Black or white text, whichever reads on `c` (relative luminance threshold 0.55).
    pub fn contrast(c: Rgb) -> &'static str {
        let l = (0.2126 * c[0] as f64 + 0.7152 * c[1] as f64 + 0.0722 * c[2] as f64) / 255.0;
        if l > 0.55 { "black" } else { "white" }
    }
}

/// The 67 built-in themes in menu order (the 20 base themes, then the 47 colour palettes).
pub fn builtin_themes() -> Vec<Theme> {
    builtin::BUILTIN.iter().map(Theme::from_palette).collect()
}

pub fn builtin_palettes() -> &'static [Palette] {
    &builtin::BUILTIN
}

/// Look a theme up by id, falling back to Dark.
pub fn find(themes: &[Theme], id: &str) -> Theme {
    themes.iter().find(|t| t.id == id).or_else(|| themes.iter().find(|t| t.id == "dark")).cloned().expect("dark theme exists")
}

const RGB_KEYS: [&str; 9] = ["bg", "panel", "panel2", "text", "on", "accent", "groove", "scroll", "scroll_hi"];

/// Validate a raw theme object (plan 6.7); `Err` carries the original's message.
pub fn validate_theme(id: &str, d: &Value) -> Result<Theme, String> {
    let obj = d.as_object().ok_or("theme must be a JSON object")?;
    let mut rgb = [[0u8; 3]; 9];
    for (i, k) in RGB_KEYS.iter().enumerate() {
        let bad = || format!("'{k}' must be [r, g, b] with three 0\u{2013}255 integers");
        let arr = obj.get(*k).and_then(Value::as_array).filter(|a| a.len() == 3).ok_or_else(bad)?;
        for (j, x) in arr.iter().enumerate() {
            let n = x.as_u64().filter(|n| *n <= 255).ok_or_else(bad)?;
            rgb[i][j] = n as u8;
        }
    }
    let on_text = match obj.get("on_text") {
        None => "white".to_string(),
        Some(Value::String(s)) => {
            let shape = s.starts_with('#') || (!s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_alphabetic()));
            if !shape || colors::parse_color(s).is_none() {
                return Err("on_text must be a single valid color".into());
            }
            s.clone()
        }
        Some(_) => return Err("on_text must be a single valid color".into()),
    };
    let dark = match obj.get("dark") {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("dark must be true or false".into()),
    };
    let mut wallpaper = None;
    if let Some(Value::String(w)) = obj.get("wallpaper") {
        let w = st_core::compat::strip(w);
        if !w.is_empty() {
            // "C:x.png" names the current folder of a drive, so joining it to the themes folder would leave that folder
            if w.contains('/') || w.contains('\\') || w == "." || w == ".." || w.chars().nth(1) == Some(':') {
                return Err("Theme wallpaper must be a filename within the themes folder".into());
            }
            wallpaper = Some(w.to_string());
        }
    }
    let label = obj
        .get("name")
        .and_then(Value::as_str)
        .map(|s| st_core::compat::strip(s).to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| id.to_string());
    Ok(Theme {
        id: id.into(),
        label,
        group: None,
        name: None,
        dark,
        bg: rgb[0],
        panel: rgb[1],
        panel2: rgb[2],
        text: rgb[3],
        on: rgb[4],
        accent: rgb[5],
        groove: rgb[6],
        scroll: rgb[7],
        scroll_hi: rgb[8],
        on_text,
        wallpaper,
        builtin: false,
    })
}

/// Load every `themes/*.json` (templates starting with `_` skipped); a bad file is reported, never fatal.
/// Returns `(themes, errors as (file name, message))`.
pub fn load_user_themes(dir: &Path) -> (Vec<Theme>, Vec<(String, String)>) {
    let builtin_ids: Vec<&str> = builtin::BUILTIN.iter().map(|p| p.id).collect();
    let mut out = Vec::new();
    let mut errors = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return (out, errors) };
    let mut files: Vec<_> = rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
    files.sort();
    for path in files {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        if name.starts_with('_') {
            continue;
        }
        let stem = path.file_stem().and_then(|n| n.to_str()).unwrap_or("").to_string();
        let res = (|| -> Result<Theme, String> {
            let meta = std::fs::symlink_metadata(&path).map_err(|e| format!("OSError: {e}"))?;
            if meta.file_type().is_symlink() || meta.len() > 65536 {
                return Err("ValueError: Theme is too large or is a symbolic link".into());
            }
            let text = std::fs::read_to_string(&path).map_err(|e| format!("OSError: {e}"))?;
            let v: Value = serde_json::from_str(&text).map_err(|e| format!("JSONDecodeError: {e}"))?;
            if builtin_ids.contains(&stem.as_str()) {
                return Err("ValueError: Built-in themes cannot be replaced".into());
            }
            validate_theme(&stem, &v).map_err(|e| format!("ValueError: {e}"))
        })();
        match res {
            Ok(t) => out.push(t),
            Err(e) => errors.push((name, e)),
        }
    }
    (out, errors)
}

/// A font family the settings may hold: at most 256 characters, no control characters, none of `" \\ { } ;`.
pub fn valid_font_family(s: &str) -> bool {
    s.chars().count() <= 256 && !s.chars().any(|c| c.is_control() || matches!(c, '"' | '\\' | '{' | '}' | ';'))
}

fn ascii_escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    out
}

/// The normalised file text of a theme: keys `name, dark, on_text`, the nine arrays, `wallpaper` only when present;
/// indent 2 with ASCII escapes (the original's default).
pub fn theme_file_text(t: &Theme) -> String {
    let mut m = serde_json::Map::new();
    m.insert("name".into(), Value::String(t.label.clone()));
    m.insert("dark".into(), Value::Bool(t.dark));
    m.insert("on_text".into(), Value::String(t.on_text.clone()));
    for (k, v) in RGB_KEYS.iter().zip([t.bg, t.panel, t.panel2, t.text, t.on, t.accent, t.groove, t.scroll, t.scroll_hi]) {
        m.insert((*k).into(), Value::Array(v.iter().map(|x| Value::from(*x)).collect()));
    }
    if let Some(w) = &t.wallpaper {
        m.insert("wallpaper".into(), Value::String(w.clone()));
    }
    ascii_escaped(&serde_json::to_string_pretty(&Value::Object(m)).unwrap_or_default())
}

/// The starter file `themes/_example.json`: a copy of Dracula named for copying, rewritten at every start unless it is
/// a symbolic link. A name that starts with an underscore is never loaded as a theme.
pub fn write_example_theme(themes_dir: &Path) {
    let dest = themes_dir.join("_example.json");
    if std::fs::symlink_metadata(&dest).is_ok_and(|m| m.file_type().is_symlink()) {
        return;
    }
    let mut t = find(&builtin_themes(), "dracula");
    t.label = "My Theme (copy me, drop the underscore)".to_string();
    t.wallpaper = None;
    if std::fs::create_dir_all(themes_dir).is_ok() {
        let _ = std::fs::write(dest, theme_file_text(&t));
    }
}

/// Options: Import theme. Reads a theme file (at most 64 KiB, not a symlink), validates it, and writes the normalised
/// copy into `themes_dir` as `<stem>.json`; a stem that is a built-in id gets `-custom` appended.
pub fn import_theme_file(path: &Path, themes_dir: &Path) -> Result<Theme, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() || meta.len() > 65536 {
        return Err("Theme is too large or is a symbolic link".into());
    }
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("JSONDecodeError: {e}"))?;
    let mut stem = path.file_stem().and_then(|n| n.to_str()).unwrap_or("theme").to_string();
    if builtin::BUILTIN.iter().any(|p| p.id == stem) {
        stem.push_str("-custom");
    }
    let theme = validate_theme(&stem, &v)?;
    std::fs::create_dir_all(themes_dir).map_err(|e| e.to_string())?;
    let dest = themes_dir.join(format!("{stem}.json"));
    st_store::files::atomic_write(&dest, theme_file_text(&theme).as_bytes(), true, &mut || {
        if std::fs::symlink_metadata(&dest).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(st_store::StoreError::msg("The destination is a symbolic link"));
        }
        Ok(())
    }).map_err(|e| e.to_string())?;
    Ok(theme)
}

#[cfg(test)]
include!("lib.tests.rs");
