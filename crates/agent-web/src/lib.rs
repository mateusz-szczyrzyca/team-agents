//! Dashboard pages, daemon-backed answers and the version shown by `agent status`.

#![forbid(unsafe_code)]

/// The version of this crate, taken from its manifest at build time.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
mod answer_form;
mod answers;
mod bus_logs;
mod clock;
mod closed;
mod current_actions;
mod current_pauses;
mod current_shifts;
mod current_teams;
mod demon_logs;
mod facts;
mod gauges;
mod html;
mod info;
mod instances;
mod live;
mod markdown;
mod menu_counts;
mod models;
mod pool;
mod pool_runs;
mod questions;
mod rounds;
mod running_now;
mod say;
pub mod server;
mod state_view;
mod state_word;
mod supervisor;
mod tailnet;
mod task_log;
mod task_order;
mod tasks;
mod teams;
mod teams_now;
mod when;
mod worker_time;
mod worktrees;

mod stats;
