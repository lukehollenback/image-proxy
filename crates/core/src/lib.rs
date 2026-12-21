//! The image proxy's behavior, independent of any hosting platform.
//!
//! `docs/specs/image-proxy.md` is the source of truth. Each module cites the spec sections it
//! implements, and tests carry the acceptance-criterion ids they verify.

pub mod allowlist;
pub mod error;
pub mod fetch;
pub mod handler;
pub mod http;
pub mod options;
pub mod route;
pub mod sniff;
pub mod transform;
pub mod usage;

#[cfg(test)]
mod fixtures;

pub use allowlist::{ALLOWED_SOURCES, AllowList, ConfigError};
pub use fetch::{Body, FetchError, Fetcher, UpstreamResponse};
pub use handler::{CacheEntry, Outcome, ProxyRequest, ResponseCache, handle};
pub use http::Response;
