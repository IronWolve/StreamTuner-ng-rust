//! Settings (plan 6.2): a free-form JSON object holding only keys the user changed.
//! Defaults live at the reading site; unknown keys survive; typed reads follow the original.

use crate::error::Result;
use crate::files::{Files, Kind, Layout, Standing};
use crate::secrets::Secrets;
use serde_json::{Map, Value};
use st_core::security::{is_secret_key, MAX_STORE_BYTES};
use std::sync::{Arc, Mutex};

/// Keys clamped on read (never on write): (name, min, max).
const CLAMPS: [(&str, i64, i64); 4] =
    [("volume", 0, 100), ("io_threads", 1, 32), ("wallpaper_dim", 0, 90), ("app_font_size", 8, 28)];

#[derive(Clone)]
pub struct Settings {
    files: Files,
    secrets: Secrets,
    map: Arc<Mutex<Map<String, Value>>>,
    /// Credentials the secret store has taken whose copy is still in `settings.json`: the copy goes only once the
    /// secret store's file is written, so a failed write never leaves the credential in neither file.
    moved: Arc<Mutex<Vec<String>>>,
}

/// True when `v` has the type of `default` under the original's `get` rules.
fn same_type(v: &Value, default: &Value) -> bool {
    match default {
        Value::Null => true,
        Value::Bool(_) => v.is_boolean(),
        // a JSON true still counts as an int; an int does not count as a bool or float
        Value::Number(n) if n.is_f64() => v.as_f64().is_some() && v.is_f64(),
        Value::Number(_) => v.is_boolean() || v.is_i64() || v.is_u64(),
        Value::String(_) => v.is_string(),
        Value::Array(_) => v.is_array(),
        Value::Object(_) => v.is_object(),
    }
}

impl Settings {
    /// Load `settings.json` and run the secret migration (secret-named string values move to the store).
    pub fn load(files: &Files, secrets: &Secrets, errors: &mut Vec<String>) -> Settings {
        let mut map = files.load("settings", Kind::Settings, errors).unwrap_or_default();
        map.shift_remove("schema");
        let s = Settings { files: files.clone(), secrets: secrets.clone(), map: Arc::new(Mutex::new(map)), moved: Arc::default() };
        let moved: Vec<(String, String)> = {
            let g = s.map.lock().unwrap();
            g.iter()
                .filter(|(k, _)| s.secrets.is_secret(k))
                .filter_map(|(k, v)| v.as_str().map(|t| (k.clone(), t.to_string())))
                .collect()
        };
        // A value leaves settings.json only once the secret store has written it; until then that copy is the only
        // one on disk. A failed move leaves the key in the settings map too (it is still read from the secret store's
        // memory this session), so no later settings save can drop it.
        for (k, v) in &moved {
            if s.secrets.contains(k) {
                s.moved.lock().unwrap().push(k.clone());
                continue;
            }
            match s.secrets.set(k, v) {
                Ok(()) => s.moved.lock().unwrap().push(k.clone()),
                Err(e) => errors.push(format!(
                    "The saved credential \"{k}\" could not be moved out of settings.json ({e}); it was left there unchanged and works until the app closes."
                )),
            }
        }
        let _ = s.finish_moves();
        s
    }

    /// Take out of `settings.json` the credential copies whose new home is on disk by now. Cheap when there is none.
    pub fn finish_moves(&self) -> Result<()> {
        let mut moved = self.moved.lock().unwrap();
        if moved.is_empty() || !self.files.is_written("secrets") {
            return Ok(());
        }
        let mut map = self.map.lock().unwrap();
        let mut changed = false;
        for key in moved.drain(..) {
            changed |= map.shift_remove(&key).is_some();
        }
        if changed { self.save_locked(&map) } else { Ok(()) }
    }

    /// `get(key, default)` with the original's type check and read-time clamps.
    pub fn get(&self, key: &str, default: &Value) -> Value {
        if self.secrets.is_secret(key) {
            return Value::String(self.secrets.get(key));
        }
        let stored = self.map.lock().unwrap().get(key).cloned();
        let mut out = match stored {
            Some(v) if same_type(&v, default) => v,
            _ => default.clone(),
        };
        if let Some((_, lo, hi)) = CLAMPS.iter().find(|(k, _, _)| *k == key) {
            let n = match &out {
                Value::Bool(b) => *b as i64,
                Value::Number(n) => n.as_i64().unwrap_or_else(|| n.as_f64().map_or(0, |f| f as i64)),
                _ => return out,
            };
            out = Value::Number(n.clamp(*lo, *hi).into());
        }
        out
    }

    pub fn get_int(&self, key: &str, default: i64) -> i64 {
        self.get(key, &Value::Number(default.into())).as_i64().unwrap_or(default)
    }

    pub fn get_bool(&self, key: &str, default: bool) -> bool {
        if self.secrets.is_secret(key) {
            return default;
        }
        self.map.lock().unwrap().get(key).and_then(Value::as_bool).unwrap_or(default)
    }

    pub fn get_str(&self, key: &str, default: &str) -> String {
        if self.secrets.is_secret(key) {
            return self.secrets.get(key);
        }
        self.map
            .lock()
            .unwrap()
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or(default)
            .to_string()
    }

    /// Whether the key is stored at all (not a default).
    pub fn contains(&self, key: &str) -> bool {
        self.map.lock().unwrap().contains_key(key)
    }

    /// Set a key (secret-named keys go to the secret store) and queue a save.
    pub fn set(&self, key: &str, value: Value) -> Result<()> {
        if self.secrets.is_secret(key) {
            return match value {
                Value::String(s) => {
                    self.secrets.set(key, &s)?;
                    // a copy kept in settings.json after a failed move would come back over this value at the next start
                    if self.map.lock().unwrap().contains_key(key) {
                        self.moved.lock().unwrap().push(key.to_string());
                    }
                    self.finish_moves()
                }
                _ => Err(crate::error::StoreError::msg("Invalid credential name or value")),
            };
        }
        let mut map = self.map.lock().unwrap();
        if map.get(key) == Some(&value) && self.files.is_written("settings") && self.files.standing("settings") == Standing::Held {
            return Ok(());
        }
        map.insert(key.to_string(), value);
        self.save_locked(&map)
    }

    /// Update several keys, queueing at most one `settings.json` write (and none when nothing changed).
    pub fn set_many(&self, entries: &[(&str, Value)]) -> Result<()> {
        let mut any_secret_moved = false;
        let mut non_secret: Vec<(&str, &Value)> = Vec::new();
        for (key, value) in entries {
            if self.secrets.is_secret(key) {
                match value {
                    Value::String(s) => {
                        self.secrets.set(key, s)?;
                        if self.map.lock().unwrap().contains_key(*key) {
                            self.moved.lock().unwrap().push((*key).to_string());
                            any_secret_moved = true;
                        }
                    }
                    _ => return Err(crate::error::StoreError::msg("Invalid credential name or value")),
                }
            } else {
                non_secret.push((*key, value));
            }
        }
        if any_secret_moved {
            self.finish_moves()?;
        }
        if non_secret.is_empty() {
            return Ok(());
        }
        let mut map = self.map.lock().unwrap();
        let mut changed = false;
        for (key, value) in non_secret {
            if map.get(key) != Some(value) {
                map.insert(key.to_string(), value.clone());
                changed = true;
            }
        }
        if !changed && self.files.is_written("settings") && self.files.standing("settings") == Standing::Held {
            return Ok(());
        }
        self.save_locked(&map)
    }

    /// Apply the backup allow-list in one ordered snapshot.
    pub fn restore(&self, imported: &Map<String, Value>) -> Result<()> {
        let approved = crate::transfer::allowed_settings(imported);
        let mut map = self.map.lock().unwrap();
        map.extend(approved);
        self.save_locked(&map)
    }

    pub fn remove(&self, key: &str) -> Result<()> {
        let mut map = self.map.lock().unwrap();
        if map.shift_remove(key).is_none() {
            return Ok(());
        }
        self.save_locked(&map)
    }

    // Keep capture and admission in the same order for concurrent callers.
    fn save_locked(&self, settings: &Map<String, Value>) -> Result<()> {
        let mut m = Map::new();
        m.insert("schema".into(), Value::Number(crate::files::SCHEMA.into()));
        for (k, v) in settings {
            m.insert(k.clone(), v.clone());
        }
        self.files.save("settings", Value::Object(m), Layout::Pretty, MAX_STORE_BYTES)
    }

    pub fn save(&self) -> Result<()> {
        self.save_locked(&self.map.lock().unwrap())
    }

    /// What the secret store's filesystem can enforce (for the Options text).
    pub fn secrets_protection(&self) -> crate::secrets::Protection {
        self.secrets.protection()
    }

    /// Every stored secret value, for redaction.
    pub fn secret_values(&self) -> Vec<String> {
        self.secrets.redaction_values()
    }

    /// The settings map without secret-named keys, for a backup.
    pub fn export(&self) -> Map<String, Value> {
        self.map.lock().unwrap().iter().filter(|(k, _)| !is_secret_key(k) && !self.secrets.is_secret(k)).map(|(k, v)| (k.clone(), v.clone())).collect()
    }
}

#[cfg(test)]
include!("settings.tests.rs");
