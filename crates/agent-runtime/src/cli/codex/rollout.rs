//! The rate-limit readings of a Codex run, read from its session file.
//!
//! `codex exec --json` writes no rate limits to its stream. Codex writes them to the rollout file of the session,
//! `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<local time>-<session id>.jsonl`, in the `token_count` events of the
//! conversation. A reader of the file takes the last event that has them: the newest reading of the session.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agent_core::cli::SessionId;
use agent_core::config::EnvName;
use agent_core::limit_reading::LimitReading;
use time::Date;

/// The readings one line of a rollout file tells: the `primary` and `secondary` windows of its `rate_limits`, each one
/// that is an object of a known length. A line that is not JSON, has no `rate_limits` or tells a value no reading
/// holds gives none: that is no error, so that a change of Codex's records costs a reading and never the run.
pub(crate) fn readings_of_line(_line: &str) -> Vec<LimitReading> {
    Vec::new()
}

/// The `CODEX_HOME` of a run: the one in its environment, else `.codex` under `home`.
pub(crate) fn codex_home(_env: &BTreeMap<EnvName, String>, _home: &Path) -> PathBuf {
    PathBuf::new()
}

/// The readings of the session `session` in the rollout file of `codex_home`, from the last line that tells any. The
/// files are looked for in the directories of `today` and the seven days before it, where Codex files a session by its
/// start. No directory, no file or an unreadable file gives none: the failure is logged, not an error of the run.
pub(crate) fn rollout_readings(_codex_home: &Path, _session: &SessionId, _today: Date) -> Vec<LimitReading> {
    Vec::new()
}

#[cfg(test)]
mod tests;
