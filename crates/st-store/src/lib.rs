//! st-store: the data folder, settings, secrets, saved lists, caches, import and export.
//! GUI-free. See docs/plan.md section 6 and 9.2.

pub mod cache;
pub mod error;
pub mod files;
pub mod lists;
pub mod paths;
pub mod secrets;
pub mod settings;
pub mod transfer;

pub use error::{Result, StoreError};
