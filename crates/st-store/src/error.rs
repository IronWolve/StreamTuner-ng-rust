//! Store errors. The `Display` text is the user-visible wording of the plan (6.1, 6.10).

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// The data folder cannot be created or written (exit code 3).
    DataFolder(String),
    /// Another live process holds the instance lock (exit code 2).
    InUse,
    /// The data folder is on a drive that cannot lock files (exit code 2).
    CannotLock,
    /// Free-form message (file errors, limits, refusals).
    Msg(String),
}

impl StoreError {
    pub fn msg(s: impl Into<String>) -> Self {
        StoreError::Msg(s.into())
    }

    /// Process exit code for start-up failures.
    pub fn exit_code(&self) -> i32 {
        match self {
            StoreError::DataFolder(_) => 3,
            StoreError::InUse | StoreError::CannotLock => 2,
            StoreError::Msg(_) => 1,
        }
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::DataFolder(m) | StoreError::Msg(m) => f.write_str(m),
            StoreError::InUse => f.write_str("This data folder is already in use."),
            StoreError::CannotLock => {
                f.write_str("This data folder is on a drive that cannot lock files. Move it to a local disk.")
            }
        }
    }
}

impl std::error::Error for StoreError {}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        StoreError::Msg(format!("OSError: {e}"))
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;
