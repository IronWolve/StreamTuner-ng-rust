//! The registry: the only place that lists providers (plan 8.4). One line each, in the original's registration order.
//! Display order is never this order (the sidebar sorts by title, plan 7.1).

use st_host::{PluginHost, Provider};
use std::sync::Arc;

use crate::{audioaddict, fip, iheart, jamendo, litt, live365, nightride, radiobrowser, radioparadise, shoutcast, somafm, tunein};

/// Optional providers that ship switched off in this release (decision D20): a provider listed here defaults to off,
/// and a saved `plugin_state` still wins. Filled at release time from the provider re-verification.
pub const DEFAULT_OFF_THIS_RELEASE: &[&str] = &[];

/// Every provider, in registration order.
pub fn all() -> Vec<Arc<dyn Provider>> {
    vec![
        Arc::new(radiobrowser::RadioBrowser::new()),
        Arc::new(somafm::SomaFm::new()),
        Arc::new(radioparadise::RadioParadise::new()),
        Arc::new(fip::Fip),
        Arc::new(nightride::Nightride),
        Arc::new(jamendo::Jamendo::new()),
        Arc::new(shoutcast::Shoutcast::new()),
        Arc::new(tunein::TuneIn::new()),
        Arc::new(live365::Live365::new()),
        Arc::new(iheart::IHeart::new()),
        Arc::new(litt::Litt::new()),
        Arc::new(audioaddict::AudioAddict::new()),
    ]
}

/// Register all providers with a host.
pub fn register_all(host: &PluginHost) -> Result<(), String> {
    for p in all() {
        let off = DEFAULT_OFF_THIS_RELEASE.contains(&p.meta().id.as_str());
        host.register(p, off)?;
    }
    Ok(())
}

#[cfg(test)]
include!("registry.tests.rs");
