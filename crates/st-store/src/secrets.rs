//! The secret store (plan 6.5): an owner-only file inside the data folder, no OS keyring.
//! Where owner-only protection cannot be enforced the values stay in memory for the session (D33).

use crate::error::{Result, StoreError};
use crate::files::{with_schema, Files, Kind, Layout};
use serde_json::Value;
use st_core::security::{is_secret_key, valid_id, MAX_STORE_BYTES};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protection {
    /// Mode bits verified to be owner-only on this filesystem.
    Enforced,
    /// The platform inherits the folder's access rules; protection is not claimed.
    Inherited,
    /// The filesystem cannot keep files private: credentials are not persisted.
    Unsupported,
}

/// Check what the data folder's filesystem can enforce, with a probe file we create and remove.
pub fn check_protection(dir: &Path) -> Protection {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let probe = dir.join(format!("tmp-protect-{}.tmp", std::process::id()));
        let r = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&probe);
        let out = match r {
            Ok(f) => {
                drop(f);
                match std::fs::metadata(&probe) {
                    Ok(m) if m.permissions().mode() & 0o077 == 0 => Protection::Enforced,
                    _ => Protection::Unsupported,
                }
            }
            Err(_) => Protection::Unsupported,
        };
        let _ = std::fs::remove_file(&probe);
        out
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Protection::Inherited
    }
}

struct State {
    values: BTreeMap<String, String>,
    declared: HashSet<String>,
}

#[derive(Clone)]
pub struct Secrets {
    files: Files,
    state: Arc<Mutex<State>>,
    protection: Protection,
}

impl Secrets {
    pub fn load(files: &Files, protection: Protection, errors: &mut Vec<String>) -> Secrets {
        let mut values = BTreeMap::new();
        if let Some(obj) = files.load("secrets", Kind::Secrets, errors) {
            if let Some(Value::Object(m)) = obj.get("values") {
                for (k, v) in m {
                    if let (true, Value::String(s)) = (valid_id(k), v) {
                        values.insert(k.clone(), s.clone());
                    }
                }
            }
        }
        let declared = values.keys().cloned().collect();
        Secrets { files: files.clone(), state: Arc::new(Mutex::new(State { values, declared })), protection }
    }

    pub fn protection(&self) -> Protection {
        self.protection
    }

    /// A key is a secret if its name matches the secret pattern or a provider declared it.
    pub fn is_secret(&self, key: &str) -> bool {
        is_secret_key(key) || self.state.lock().unwrap().declared.contains(key)
    }

    pub fn register(&self, key: &str) {
        self.state.lock().unwrap().declared.insert(key.to_string());
    }

    pub fn get(&self, key: &str) -> String {
        self.state.lock().unwrap().values.get(key).cloned().unwrap_or_default()
    }

    /// Store a value ("clearing" stores an empty string). The value stays usable in memory even
    /// when it cannot be persisted.
    pub fn set(&self, key: &str, value: &str) -> Result<()> {
        if !valid_id(key) {
            return Err(StoreError::msg("Invalid credential name or value"));
        }
        let snapshot = {
            let mut g = self.state.lock().unwrap();
            g.values.insert(key.to_string(), value.to_string());
            g.values.clone()
        };
        if self.protection == Protection::Unsupported {
            return Err(StoreError::msg(
                "This drive cannot keep credentials private, so the value was not saved; it stays usable until the app closes.",
            ));
        }
        let mut m = serde_json::Map::new();
        for (k, v) in snapshot {
            m.insert(k, Value::String(v));
        }
        self.files.save("secrets", with_schema(vec![("values", Value::Object(m))]), Layout::Pretty, MAX_STORE_BYTES)
    }

    /// Every non-empty secret value, for redaction.
    pub fn redaction_values(&self) -> Vec<String> {
        self.state.lock().unwrap().values.values().filter(|v| !v.is_empty()).cloned().collect()
    }
}
