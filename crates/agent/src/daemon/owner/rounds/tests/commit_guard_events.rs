//! The two commit-guard names of the daemon's log, each produced by its real cause in a running daemon with a fake CLI:
//! a run whose repository switched the guard off (`commit_guard_off`) and a run whose commit changed a frozen test past
//! the hook (`commit_guard_bypassed`).

use std::collections::BTreeSet;
use std::path::Path;

use agent_core::log::{LogEntry, LogEvent};
use agent_core::state::MergeMode;
use agent_runtime::history::Reader;

use super::rig::{ONE, Rig, git, investigator, normal};

/// A reviewer that never answers: the tests read the log of the run of the member.
const SILENT: &str = "sleep";

/// What a script of the stand-in CLI starts with: commits without signing.
const PRELUDE: &str = "set -eu\ncommit() { git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q \"$@\"; }\n";

/// Writes the script `name` of the stand-in CLI.
fn script(rig: &Rig, name: &str, body: &str) {
    let dir = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{name}.sh")), format!("{PRELUDE}{body}")).unwrap();
}

/// The rows of `daemon_logs` in the history file `path`.
fn logs_in(path: &Path) -> Vec<LogEntry> {
    Reader::open(path).unwrap().daemon_logs().unwrap()
}

/// The first row of `event` in `logs`; the test fails with every row when there is none.
fn row(logs: &[LogEntry], event: LogEvent) -> &LogEntry {
    logs.iter()
        .find(|entry| entry.event() == event)
        .unwrap_or_else(|| panic!("no {event} row in {logs:#?}"))
}

/// The text of the field `name` of `entry`.
fn field<'a>(entry: &'a LogEntry, name: &str) -> &'a str {
    entry
        .fields()
        .get(name)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("{} has no text field {name}: {entry:?}", entry.event()))
}

/// Records `event` as proved, after checking that `entry` is a row of it at its level.
fn proved(observed: &mut BTreeSet<LogEvent>, entry: &LogEntry, event: LogEvent) {
    assert_eq!(entry.event(), event);
    assert_eq!(entry.level(), event.level(), "{entry:?}");
    observed.insert(event);
}

/// A rig of one member whose repository has `[repos.example.checks]` with `extra` after the test, code and protected
/// paths, and a seeded `tests/existing.txt` and `src/code.txt`; `script_name` is the `script:` behaviour of its run.
async fn rig_with_checks(script_name: &'static str, extra: &str) -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", script_name),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    let text = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        format!(
            "{}[repos.example.checks]\ntest_paths = [\"tests/\"]\ncode_paths = [\"src/\"]\nprotected_paths = [\"ci/\"]\n{extra}",
            text.replace("fix_passes = 5", "fix_passes = 5\ncheck_passes = 2")
        ),
    )
    .unwrap();
    for (name, body) in [("tests/existing.txt", "a\n"), ("src/code.txt", "code\n")] {
        let file = rig.repo.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, body).unwrap();
    }
    git(&rig.repo, &["add", "-A"]);
    git(&rig.repo, &["commit", "-q", "-m", "Seed the tests and the code"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    rig
}

/// Starts the rig, lets its member work on one item until its first run has ended, and stops it.
async fn work_until_the_run_ends(rig: &mut Rig) {
    rig.start().await;
    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let history = rig.home.history_file();
    rig.wait_for("the end of the first run", || {
        logs_in(&history)
            .iter()
            .any(|entry| entry.event() == LogEvent::RunEnded)
    })
    .await;
    rig.stop().await.unwrap();
}

/// A run in a repository whose `commit_guard` is off: `commit_guard_off` with the reason `disabled`.
async fn record_commit_guard_off(observed: &mut BTreeSet<LogEvent>) {
    let mut rig = rig_with_checks("script:add-both", "commit_guard = false\n").await;
    script(
        &rig,
        "add-both",
        "echo 'fn a() {}' > src/a.txt\necho case > tests/new.txt\ngit add src/a.txt tests/new.txt\ncommit -m 'Add code and test'\n",
    );
    work_until_the_run_ends(&mut rig).await;

    let logs = logs_in(&rig.home.history_file());
    let off = row(&logs, LogEvent::CommitGuardOff);
    assert_eq!(field(off, "reason"), "disabled");
    proved(observed, off, LogEvent::CommitGuardOff);
}

/// A run whose commit changes a test that a `RED:` commit froze, made with `--no-verify`: `commit_guard_bypassed`.
async fn record_commit_guard_bypassed(observed: &mut BTreeSet<LogEvent>) {
    let mut rig = rig_with_checks("script:bypass", "").await;
    script(
        &rig,
        "bypass",
        "echo case > tests/new.txt\ngit add tests/new.txt\ncommit --no-verify -m 'RED: Add a test'\n\
         echo changed > tests/new.txt\necho 'fn a() {}' > src/a.txt\ngit add tests/new.txt src/a.txt\n\
         commit --no-verify -m 'GREEN: Change the test and the code'\n",
    );
    work_until_the_run_ends(&mut rig).await;

    let logs = logs_in(&rig.home.history_file());
    let bypassed = row(&logs, LogEvent::CommitGuardBypassed);
    assert_eq!(field(bypassed, "paths"), "tests/new.txt");
    proved(observed, bypassed, LogEvent::CommitGuardBypassed);
}

/// Provokes both guard names and adds each whose row was found to `observed`.
pub(super) async fn record_commit_guard_events(observed: &mut BTreeSet<LogEvent>) {
    record_commit_guard_off(observed).await;
    record_commit_guard_bypassed(observed).await;
}

#[tokio::test]
async fn a_switched_off_guard_and_a_bypassed_commit_are_logged_by_name() {
    let mut observed = BTreeSet::new();
    record_commit_guard_events(&mut observed).await;
    assert_eq!(
        observed,
        BTreeSet::from([LogEvent::CommitGuardOff, LogEvent::CommitGuardBypassed])
    );
}
