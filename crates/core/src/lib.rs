//! The image proxy's behavior, independent of any hosting platform.
//!
//! `docs/specs/image-proxy.md` is the source of truth. Each module cites the spec sections it
//! implements, and tests carry the acceptance-criterion ids they verify.

pub mod allowlist;
pub mod error;
pub mod options;
pub mod route;
pub mod sniff;
pub mod transform;
pub mod usage;

#[cfg(test)]
mod fixtures;
