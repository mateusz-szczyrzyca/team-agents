use std::fs;
use std::str::FromStr;

use agent_core::config::AbsolutePath;

use super::*;
use crate::log_command_tests::story_history;

fn home_in(dir: &tempfile::TempDir) -> Home {
    Home::new(&AbsolutePath::from_str(dir.path().to_str().expect("utf-8 path")).expect("absolute path"))
}

fn task() -> TaskId {
    "task-20261111-193001-q1w2".parse().expect("a valid task id")
}

fn run(suffix: &str) -> RunId {
    format!("run-20261111-193001-{suffix}").parse().expect("a valid run id")
}

fn note(path: std::path::PathBuf, text: &str) {
    fs::create_dir_all(path.parent().expect("a parent")).expect("run dir");
    fs::write(path, text).expect("note written");
}

#[test]
fn no_note_gives_no_line() {
    let dir = tempfile::tempdir().unwrap();
    let home = home_in(&dir);

    assert_eq!(lines_of_run(&home, &task(), &run("aaaa")), "");
}

#[test]
fn an_off_note_gives_its_reason_and_detail() {
    let dir = tempfile::tempdir().unwrap();
    let home = home_in(&dir);
    note(
        home.commit_guard_off_file(&task(), &run("aaaa")),
        "no_binary\n/opt/bin/agent\n",
    );

    assert_eq!(
        lines_of_run(&home, &task(), &run("aaaa")),
        "commit guard: off in the last run (no_binary: /opt/bin/agent)\n"
    );
}

#[test]
fn an_off_note_without_detail_ends_at_the_reason() {
    let dir = tempfile::tempdir().unwrap();
    let home = home_in(&dir);
    note(home.commit_guard_off_file(&task(), &run("aaaa")), "disabled\n");

    assert_eq!(
        lines_of_run(&home, &task(), &run("aaaa")),
        "commit guard: off in the last run (disabled)\n"
    );
}

#[test]
fn a_bypass_note_lists_its_commits() {
    let dir = tempfile::tempdir().unwrap();
    let home = home_in(&dir);
    note(
        home.commit_guard_bypassed_file(&task(), &run("aaaa")),
        "abc1234 src/a_test.rs\ndef5678 src/b_test.rs\n",
    );

    assert_eq!(
        lines_of_run(&home, &task(), &run("aaaa")),
        "commit guard: 2 commit(s) past the guard in the last run: abc1234 src/a_test.rs, def5678 src/b_test.rs\n"
    );
}

#[test]
fn four_bypassed_commits_show_three_and_dots() {
    let dir = tempfile::tempdir().unwrap();
    let home = home_in(&dir);
    note(
        home.commit_guard_bypassed_file(&task(), &run("aaaa")),
        "a111111 a\nb222222 b\nc333333 c\nd444444 d\n",
    );

    assert_eq!(
        lines_of_run(&home, &task(), &run("aaaa")),
        "commit guard: 4 commit(s) past the guard in the last run: a111111 a, b222222 b, c333333 c, ...\n"
    );
}

#[test]
fn only_the_newest_run_counts() {
    let dir = tempfile::tempdir().unwrap();
    let home = home_in(&dir);
    let written = story_history::write_history(&home.history_file());
    let task = agent_runtime::history::Reader::open(&home.history_file())
        .unwrap()
        .runs_of_round(&written.rounds[0])
        .unwrap()[0]
        .start
        .value
        .task
        .clone();
    note(home.commit_guard_off_file(&task, &run("zzzz")), "disabled\n");

    assert_eq!(lines(&home, &task), "");
}

#[test]
fn a_history_that_cannot_be_read_gives_no_line_because_no_note_is_known() {
    let dir = tempfile::tempdir().unwrap();
    let home = home_in(&dir);
    fs::write(home.history_file(), "this is not a database").unwrap();

    assert_eq!(lines(&home, &task()), "");
}
