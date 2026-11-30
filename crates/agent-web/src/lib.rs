//! Read-only dashboard routes and the version shown by `agent status`.

#![forbid(unsafe_code)]

/// The version of this crate, taken from its manifest at build time.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
mod facts;
mod html;
mod models;
pub mod server;
