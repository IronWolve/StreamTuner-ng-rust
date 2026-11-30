//! st-net: the one HTTP policy (plan 9.6): TLS verification, manual redirects, a public-address
//! gate on every resolved answer, size caps, per-provider sessions and cancellation.

mod dns;
mod gate;
pub mod prio;
mod service;

pub use gate::is_public_ip;
pub use service::{decode_text, BROWSER_UA, STREAM_UA, CancelToken, HttpService, Method, NetError, RequestOptions, Response, StopWhen};
