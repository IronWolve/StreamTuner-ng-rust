//! st-app: the application library: worker pools, the memory cache, the controller with the load/search/playback
//! flows and the bootstrap that wires the stores, the provider host and the player. GUI-free (plan 9.2).

pub mod bootstrap;
pub mod cli;
pub mod controller;
pub mod presence;
#[cfg(feature = "desktop")]
pub mod desktop;
pub mod icons;
pub mod list_providers;
pub mod memcache;
pub mod selftest;
pub mod songlog;
pub mod songs;
pub mod pool;

pub use controller::{arrange_categories, Controller, Deps, SearchScope, ServiceEntry, View, LISTENERS_CATEGORY};
