//! The commands that talk to the daemon.

pub(crate) mod accept;
pub(crate) mod add;
pub(crate) mod answer;
pub(crate) mod board_done_check;
pub(crate) mod checkpoints;
pub(crate) mod control;
pub(crate) mod daemon;
pub(crate) mod debug;
pub(crate) mod delegation_check;
pub(crate) mod gate;
pub(crate) mod guard;
pub(crate) mod hostctl;
pub(crate) mod log;
pub(crate) mod notify;
pub(crate) mod pause;
pub(crate) mod proposals;
pub(crate) mod remove;
pub(crate) mod renew;
pub(crate) mod resource;
pub(crate) mod restart_check;
pub(crate) mod resume;
pub(crate) mod room;
pub(crate) mod run;
pub(crate) mod sandbox_exec;
pub(crate) mod say;
pub(crate) mod status;
pub(crate) mod stop;
pub(crate) mod swap;
pub(crate) mod unhold;
pub(crate) mod unpause;

/// Stdio relay for a daemon-owned bus socket.
pub(crate) mod bus_relay;

#[cfg(test)]
mod proposal_tests;
