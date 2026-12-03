//! Read-only dashboard routes and the version shown by `agent status`.

#![forbid(unsafe_code)]

/// The version of this crate, taken from its manifest at build time.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
mod bus_logs;
mod clock;
mod closed;
mod current_actions;
mod current_pauses;
mod current_shifts;
mod current_teams;
mod demon_logs;
mod facts;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the start page and its fragment use it from step 32.3 on")
)]
mod gauges;
mod html;
mod info;
mod instances;
mod live;
mod menu_counts;
mod models;
mod questions;
mod rounds;
pub mod server;
mod state_view;
mod state_word;
mod tasks;
mod teams;
mod when;
mod worktrees;
