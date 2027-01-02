//! Effects of the agent harness: the state store, processes, git, the GitHub API, agentbus, prompts and
//! notifications (see `docs/architecture.md`).
//!
//! Everything here does I/O on behalf of the daemon; the decisions it carries out live in `agent-core`.
#![forbid(unsafe_code)]

/// The version of this crate, taken from its manifest at build time; `agent status` shows it with the other crates.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod agentbus;
pub mod autopilot_prompts;
pub mod cgroup;
pub mod checks_prompts;
pub mod cli;
mod cli_socket;
pub mod clock;
pub mod commit_guard;
pub mod contained_file;
pub mod control_tokens;
pub mod debug;
mod debug_redaction;
pub mod disk;
pub mod editor;
pub mod findings;
pub mod git;
pub mod github;
pub mod harness_prompts;
pub mod history;
pub mod host_facts;
pub mod notify;
pub mod plan;
pub mod pool_view;
pub mod process;
pub mod prompts;
pub mod questions_prompts;
pub mod request_workspace;
pub mod room_request_id;
pub mod run;
pub mod sandbox;
pub mod settings;
pub mod snapshot;
pub mod store;
pub mod team_prompts;
pub mod test_lock;
pub mod text_file;
pub mod verification;
pub mod worker_request;
pub mod worker_wait;

/// Durable bookkeeping for notices about runs outside open rounds.
pub mod outside_round_notice;
