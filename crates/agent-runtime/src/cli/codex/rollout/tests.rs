//! Tests of the rollout file readings: the lines, the file of a session, the Codex home.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::cli::SessionId;
use agent_core::config::EnvName;
use agent_core::limit_reading::{LimitReading, LimitWindow};
use serde_json::{Value, json};
use time::{Date, Month};

use super::{codex_home, codex_home_of_env, readings_of_line, rollout_readings};

/// 2026-11-30 12:00 UTC, in seconds since the Unix epoch.
const NOON: i64 = 1_796_040_000;

/// 2026-11-30 20:00 UTC, in seconds since the Unix epoch.
const EVENING: i64 = 1_796_068_800;

/// The day the files are looked for from.
fn today() -> Date {
    Date::from_calendar_date(2026, Month::November, 30).expect("a valid date")
}

/// One window of a `rate_limits` object, as Codex writes it.
fn window(window_minutes: u32, used_percent: f64, resets_at: i64) -> Value {
    json!({"used_percent": used_percent, "window_minutes": window_minutes, "resets_at": resets_at})
}

/// A `token_count` line of a rollout file with the given `primary` and `secondary` windows.
fn token_count(primary: &Value, secondary: &Value) -> String {
    json!({
        "timestamp": "2026-11-30T14:35:05Z",
        "type": "event_msg",
        "payload": {
            "type": "token_count",
            "info": null,
            "rate_limits": {
                "limit_id": "codex",
                "limit_name": null,
                "primary": primary.clone(),
                "secondary": secondary.clone(),
                "credits": null,
                "plan_type": "prolite"
            }
        }
    })
    .to_string()
}

/// The session ID `text`, which the tests write as a literal.
fn session(text: &str) -> SessionId {
    SessionId::from_str(text).expect("a valid session ID")
}

/// The reading of `window` with `used` and `resets_at`, as the file's line gives it.
fn reading(window: LimitWindow, used: f64, resets_at: i64) -> LimitReading {
    LimitReading::from_unix(window, used, resets_at).expect("a valid reading")
}

/// Writes `lines` as the rollout file `name` in the directory `dir` under `codex_home`, creating the directories.
fn write_rollout(codex_home: &Path, dir: &[&str], name: &str, lines: &[String]) {
    let mut path = codex_home.join("sessions");
    for part in dir {
        path.push(part);
    }
    fs::create_dir_all(&path).expect("a session directory");
    fs::write(path.join(name), lines.join("\n")).expect("a rollout file");
}

#[test]
fn a_token_count_line_with_two_windows_gives_both() {
    let line = token_count(&window(300, 12.0, NOON), &window(10_080, 94.0, EVENING));

    assert_eq!(
        readings_of_line(&line),
        vec![
            reading(LimitWindow::FiveHour, 0.12, NOON),
            reading(LimitWindow::SevenDay, 0.94, EVENING),
        ]
    );
}

#[test]
fn a_null_secondary_gives_one_reading() {
    let line = token_count(&window(10_080, 95.0, NOON), &Value::Null);

    assert_eq!(
        readings_of_line(&line),
        vec![reading(LimitWindow::SevenDay, 0.95, NOON)]
    );
}

#[test]
fn a_window_of_another_length_is_skipped() {
    let line = token_count(&window(1_440, 50.0, NOON), &Value::Null);
    let five_hours = token_count(&window(300, 50.0, NOON), &Value::Null);

    assert_eq!(readings_of_line(&line), Vec::new());
    assert_eq!(
        readings_of_line(&five_hours),
        vec![reading(LimitWindow::FiveHour, 0.50, NOON)]
    );
}

#[test]
fn a_line_without_rate_limits_or_not_json_gives_none() {
    let without_limits = json!({"type": "event_msg", "payload": {"type": "token_count", "rate_limits": null}});
    let turn_context = json!({"type": "turn_context", "payload": {"model": "gpt-5"}});

    let with_limits = token_count(&window(10_080, 95.0, NOON), &Value::Null);

    assert_eq!(readings_of_line(&without_limits.to_string()), Vec::new());
    assert_eq!(readings_of_line(&turn_context.to_string()), Vec::new());
    assert_eq!(readings_of_line("not json"), Vec::new());
    assert_eq!(
        readings_of_line(&with_limits),
        vec![reading(LimitWindow::SevenDay, 0.95, NOON)]
    );
}

#[test]
fn a_used_percent_above_100_gives_none() {
    let line = token_count(&window(300, 101.0, NOON), &Value::Null);
    let full = token_count(&window(300, 100.0, NOON), &Value::Null);

    assert_eq!(readings_of_line(&line), Vec::new());
    assert_eq!(readings_of_line(&full), vec![reading(LimitWindow::FiveHour, 1.0, NOON)]);
}

#[test]
fn the_last_line_with_rate_limits_wins() {
    let lines = vec![
        token_count(&window(10_080, 94.0, NOON), &Value::Null),
        token_count(&window(10_080, 95.0, NOON), &Value::Null),
        json!({"type": "turn_context", "payload": {}}).to_string(),
    ];
    let dir = tempfile::tempdir().expect("a temporary directory");
    write_rollout(
        dir.path(),
        &["2026", "11", "30"],
        "rollout-2026-11-30T14-35-05-s-a.jsonl",
        &lines,
    );

    assert_eq!(
        rollout_readings(dir.path(), &session("s-a"), today()),
        vec![reading(LimitWindow::SevenDay, 0.95, NOON)]
    );
}

#[test]
fn the_file_of_the_session_is_found_and_another_sessions_file_is_not() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let day = ["2026", "11", "30"];
    write_rollout(
        dir.path(),
        &day,
        "rollout-2026-11-30T14-35-05-s-a.jsonl",
        &[token_count(&window(10_080, 95.0, NOON), &Value::Null)],
    );
    write_rollout(
        dir.path(),
        &day,
        "rollout-2026-11-30T14-36-00-s-b.jsonl",
        &[token_count(&window(10_080, 10.0, NOON), &Value::Null)],
    );

    assert_eq!(
        rollout_readings(dir.path(), &session("s-a"), today()),
        vec![reading(LimitWindow::SevenDay, 0.95, NOON)]
    );
}

#[test]
fn a_session_file_six_days_old_is_found_and_nine_days_old_is_not() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    write_rollout(
        dir.path(),
        &["2026", "11", "24"],
        "rollout-2026-11-24T10-00-00-s-old.jsonl",
        &[token_count(&window(10_080, 40.0, NOON), &Value::Null)],
    );
    write_rollout(
        dir.path(),
        &["2026", "11", "21"],
        "rollout-2026-11-21T10-00-00-s-older.jsonl",
        &[token_count(&window(10_080, 60.0, NOON), &Value::Null)],
    );

    assert_eq!(
        rollout_readings(dir.path(), &session("s-old"), today()),
        vec![reading(LimitWindow::SevenDay, 0.40, NOON)]
    );
    assert_eq!(rollout_readings(dir.path(), &session("s-older"), today()), Vec::new());
}

#[test]
fn a_session_file_seven_days_old_is_found_and_eight_days_old_is_not() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    write_rollout(
        dir.path(),
        &["2026", "11", "23"],
        "rollout-2026-11-23T10-00-00-s-seven.jsonl",
        &[token_count(&window(10_080, 30.0, NOON), &Value::Null)],
    );
    write_rollout(
        dir.path(),
        &["2026", "11", "22"],
        "rollout-2026-11-22T10-00-00-s-eight.jsonl",
        &[token_count(&window(10_080, 70.0, NOON), &Value::Null)],
    );

    assert_eq!(
        rollout_readings(dir.path(), &session("s-seven"), today()),
        vec![reading(LimitWindow::SevenDay, 0.30, NOON)]
    );
    assert_eq!(rollout_readings(dir.path(), &session("s-eight"), today()), Vec::new());
}

#[test]
fn codex_home_of_env_is_the_env_value_and_none_without_one() {
    let mut env = BTreeMap::new();
    assert_eq!(codex_home_of_env(&env), None);

    env.insert(
        EnvName::from_str("CODEX_HOME").expect("a valid name"),
        "/srv/codex".to_owned(),
    );
    assert_eq!(codex_home_of_env(&env), Some(PathBuf::from("/srv/codex")));
}

#[test]
fn no_sessions_directory_gives_none() {
    let dir = tempfile::tempdir().expect("a temporary directory");

    assert_eq!(rollout_readings(dir.path(), &session("s-a"), today()), Vec::new());
}

#[test]
fn codex_home_is_the_env_value_else_dot_codex_under_home() {
    let home = Path::new("/home/someone");
    let mut env = BTreeMap::new();

    assert_eq!(codex_home(&env, home), PathBuf::from("/home/someone/.codex"));

    env.insert(
        EnvName::from_str("CODEX_HOME").expect("a valid name"),
        "/srv/codex".to_owned(),
    );
    assert_eq!(codex_home(&env, home), PathBuf::from("/srv/codex"));
}
