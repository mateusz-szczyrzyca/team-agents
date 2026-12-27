//! The steps of a scope: re-exported from `agent_runtime::history` for the CLI and its tests.

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use agent_runtime::history::{TimedStep, covered_runs, run_steps};
