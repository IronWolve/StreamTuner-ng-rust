//! st-core: rows, validators, redaction, identity, result types. GUI-free, no I/O.
//! See docs/plan.md section 9.2.

pub mod candidates;
pub mod identity;
pub mod compat;
pub mod result;
pub mod row;
pub mod security;
pub mod urlparse;

pub use result::{CallResult, Page, Status};
pub use row::{to_count, ExtraColumn, ExtraKind, ExtraValue, Row, station_row, station_rows};

#[cfg(test)]
include!("lib.tests.rs");
