//! `agent hostctl`: the host side of the supervisor. `status` asks the daemon of the configured `AGENTS_HOME` what it is
//! and what a restart would cut now; it reads the configuration `hostctl.toml` that the human writes.

pub(crate) mod status;

#[cfg(test)]
mod tests;
