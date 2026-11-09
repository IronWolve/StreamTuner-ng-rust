//! st-host: the `Provider` trait and the airlock that wraps every provider call.
//! GUI-free. See docs/plan.md sections 8.2, 8.3.

mod host;
pub mod messages;
mod provider;
mod snapshot;
pub mod testing;
mod util;

pub use host::{Call, CallData, Health, Method, PluginHost, PluginState, AUTO_DISABLE_THRESHOLD, DEFAULT_TIMEOUT, LOG_KEEP};
pub use provider::*;
pub use snapshot::Snapshots;
pub use util::{fan_out, BACKGROUND_WIDTH};
