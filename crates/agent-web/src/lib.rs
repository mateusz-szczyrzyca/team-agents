//! Read-only dashboard routes and the version shown by `agent status`.

#![forbid(unsafe_code)]

/// The version of this crate, taken from its manifest at build time.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
mod clock;
mod html;
mod rounds;
pub mod server;
mod state_view;
