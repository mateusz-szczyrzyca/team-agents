//! The rate-limit readings of a Codex run, read from its session file.
//!
//! `codex exec --json` writes no rate limits to its stream. Codex writes them to the rollout file of the session,
//! `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<local time>-<session id>.jsonl`, in the `token_count` events of the
//! conversation. A reader of the file takes the last event that has them: the newest reading of the session.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};

use agent_core::cli::SessionId;
use agent_core::config::EnvName;
use agent_core::limit_reading::{LimitReading, LimitWindow};
use agent_core::log::LogEvent;
use serde::Deserialize;
use serde_json::Value;
use time::{Date, Duration};

/// The length of the five-hour window in minutes, as Codex's `window_minutes` gives it.
const FIVE_HOUR_MINUTES: u32 = 300;

/// The length of the seven-day window in minutes, as Codex's `window_minutes` gives it.
const SEVEN_DAY_MINUTES: u32 = 10_080;

/// How many days before today a session's file is looked for: a session that started a week ago may still be running.
const SESSION_DAYS: i64 = 7;

/// The name of the environment variable that holds a run's Codex home.
const CODEX_HOME_VAR: &str = "CODEX_HOME";

/// One window of a `rate_limits` object, as Codex writes it.
#[derive(Debug, Deserialize)]
struct RawWindow {
    /// The share of the window used, in percent.
    used_percent: f64,
    /// The length of the window in minutes.
    window_minutes: u32,
    /// When the window resets, in seconds since the Unix epoch.
    resets_at: i64,
}

/// The readings one line of a rollout file tells: the `primary` and `secondary` windows of its `rate_limits`, each one
/// that is an object of a known length. A line that is not JSON, has no `rate_limits` or tells a value no reading
/// holds gives none: that is no error, so that a change of Codex's records costs a reading and never the run.
pub(crate) fn readings_of_line(line: &str) -> Vec<LimitReading> {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let Some(limits) = value
        .pointer("/payload/rate_limits")
        .filter(|limits| limits.is_object())
    else {
        return Vec::new();
    };
    ["primary", "secondary"]
        .iter()
        .filter_map(|key| limits.get(*key))
        .filter_map(reading_of_window)
        .collect()
}

/// The reading of one window object, if it is an object of a known length that holds a valid value.
fn reading_of_window(window: &Value) -> Option<LimitReading> {
    // Only an object is the shape of a window: serde would also read a struct from a two-element array.
    if !window.is_object() {
        return None;
    }
    let Ok(raw) = RawWindow::deserialize(window) else {
        return None;
    };
    let kind = match raw.window_minutes {
        FIVE_HOUR_MINUTES => LimitWindow::FiveHour,
        SEVEN_DAY_MINUTES => LimitWindow::SevenDay,
        _ => return None,
    };
    LimitReading::from_unix(kind, raw.used_percent / 100.0, raw.resets_at).ok()
}

/// The `CODEX_HOME` a run sets in its environment, if it sets one. A run that sets it needs no home directory.
pub(crate) fn codex_home_of_env(env: &BTreeMap<EnvName, String>) -> Option<PathBuf> {
    env.iter()
        .find(|(name, _)| name.as_str() == CODEX_HOME_VAR)
        .map(|(_, value)| PathBuf::from(value))
}

/// The `CODEX_HOME` of a run: the one in its environment, else `.codex` under `home`.
pub(crate) fn codex_home(env: &BTreeMap<EnvName, String>, home: &Path) -> PathBuf {
    codex_home_of_env(env).unwrap_or_else(|| home.join(".codex"))
}

/// The readings of the session `session` in the rollout file of `codex_home`, from the last line that tells any. The
/// files are looked for in the directories of `today` and the seven days before it: Codex files a session under the day
/// it started, so `today` is the day the run ends and a run that started up to seven days earlier is found. No
/// directory, no file or an unreadable file gives none: the failure is logged, not an error of the run.
pub(crate) fn rollout_readings(codex_home: &Path, session: &SessionId, today: Date) -> Vec<LimitReading> {
    let suffix = format!("-{}.jsonl", session.as_str());
    for back in 0..=SESSION_DAYS {
        let Some(day) = today.checked_sub(Duration::days(back)) else {
            break;
        };
        if let Some(path) = file_of_session(&day_dir(codex_home, day), &suffix) {
            return readings_of_file(&path);
        }
    }
    Vec::new()
}

/// The directory `sessions/YYYY/MM/DD` of `codex_home` in which Codex files the sessions of `day`.
fn day_dir(codex_home: &Path, day: Date) -> PathBuf {
    codex_home
        .join("sessions")
        .join(format!("{:04}", day.year()))
        .join(format!("{:02}", u8::from(day.month())))
        .join(format!("{:02}", day.day()))
}

/// The file of `dir` whose name ends with `suffix`. A directory that does not exist holds no session; any other failure
/// to read it is logged and the lookup goes on without the entry that failed.
fn file_of_session(dir: &Path, suffix: &str) -> Option<PathBuf> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        // A day without sessions has no directory: that is the normal case, not a failure.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => {
            log_unreadable(dir, &error);
            return None;
        }
    };
    for entry in entries {
        match entry {
            Ok(entry) => {
                let path = entry.path();
                if entry.file_name().to_str().is_some_and(|name| name.ends_with(suffix)) {
                    return Some(path);
                }
            }
            Err(error) => log_unreadable(dir, &error),
        }
    }
    None
}

/// The readings of the last line of the rollout file at `path` that tells any. A file that cannot be read gives none,
/// and the failure is logged.
fn readings_of_file(path: &Path) -> Vec<LimitReading> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) => {
            log_unreadable(path, &error);
            return Vec::new();
        }
    };
    let mut latest = Vec::new();
    for line in BufReader::new(file).lines() {
        match line {
            Ok(line) => {
                let readings = readings_of_line(&line);
                if !readings.is_empty() {
                    latest = readings;
                }
            }
            Err(error) => {
                log_unreadable(path, &error);
                return Vec::new();
            }
        }
    }
    latest
}

/// Logs that `path` cannot be read for the limit readings of a Codex run. The run goes on without them.
fn log_unreadable(path: &Path, error: &io::Error) {
    tracing::warn!(
        event = LogEvent::CliOutputUnreadable.as_str(),
        path = %path.display(),
        error = %error,
        "the Codex session file cannot be read: its limit readings are not shown"
    );
}

#[cfg(test)]
mod tests;
