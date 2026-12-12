//! Contracts of the token files: their modes and contents, their listing, and the errors of a damaged directory.

use super::*;
use crate::control_tokens::scrub::MARKER;
use std::os::unix::fs::PermissionsExt;
use std::str::FromStr;

fn run(name: &str) -> RunId {
    RunId::from_str(name).expect("valid run id")
}

fn token(fill: &str) -> ControlToken {
    ControlToken::new(fill.repeat(32))
}

fn mode_of(path: &Path) -> u32 {
    std::fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

#[test]
fn write_creates_a_private_directory_and_a_private_file_holding_only_the_token() {
    let home = tempfile::tempdir().expect("temp home");
    let secret = token("ab");
    write_run_token(home.path(), &run("run-20261211-100000-runa"), &secret).expect("token written");

    let dir = run_token_dir(home.path());
    assert_eq!(mode_of(&dir), DIR_MODE);
    let file = dir.join("run-20261211-100000-runa.token");
    assert_eq!(mode_of(&file), FILE_MODE);
    assert_eq!(std::fs::read_to_string(&file).expect("file read"), secret.expose());
}

#[test]
fn write_replaces_the_token_of_the_same_run() {
    let home = tempfile::tempdir().expect("temp home");
    let id = run("run-20261211-100000-runa");
    write_run_token(home.path(), &id, &token("ab")).expect("first token written");
    write_run_token(home.path(), &id, &token("cd")).expect("second token written");

    let stored = stored_run_tokens(home.path()).expect("listed");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].token().expose(), "cd".repeat(32));
}

#[test]
fn remove_deletes_the_file_and_an_absent_file_is_not_an_error() {
    let home = tempfile::tempdir().expect("temp home");
    let id = run("run-20261211-100000-runa");
    write_run_token(home.path(), &id, &token("ab")).expect("token written");
    assert_eq!(stored_run_tokens(home.path()).expect("listed").len(), 1);
    remove_run_token(home.path(), &id).expect("token removed");
    assert!(stored_run_tokens(home.path()).expect("listed").is_empty());

    remove_run_token(home.path(), &id).expect("a second removal of an absent file is fine");
}

#[test]
fn stored_lists_each_run_token_and_ignores_names_that_are_not_tokens() {
    let home = tempfile::tempdir().expect("temp home");
    write_run_token(home.path(), &run("run-20261211-100000-runa"), &token("ab")).expect("first written");
    write_run_token(home.path(), &run("run-20261211-100000-runb"), &token("cd")).expect("second written");
    let dir = run_token_dir(home.path());
    std::fs::write(dir.join("notes.txt"), "not a token").expect("other file written");
    std::fs::write(dir.join(".tmpabcdef"), "half-written").expect("temporary written");

    let mut stored: Vec<(String, String)> = stored_run_tokens(home.path())
        .expect("listed")
        .into_iter()
        .map(|entry| (entry.run().to_owned(), entry.token().expose().to_owned()))
        .collect();
    stored.sort_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(
        stored,
        vec![
            ("run-20261211-100000-runa".to_owned(), "ab".repeat(32)),
            ("run-20261211-100000-runb".to_owned(), "cd".repeat(32)),
        ]
    );
}

#[test]
fn stored_of_a_home_without_the_directory_is_empty_until_a_token_is_written() {
    let home = tempfile::tempdir().expect("temp home");
    assert!(stored_run_tokens(home.path()).expect("listed").is_empty());
    write_run_token(home.path(), &run("run-20261211-100000-runa"), &token("ab")).expect("token written");
    assert_eq!(stored_run_tokens(home.path()).expect("listed").len(), 1);
}

#[test]
fn stored_fails_when_a_token_file_cannot_be_read() {
    let home = tempfile::tempdir().expect("temp home");
    let dir = run_token_dir(home.path());
    std::fs::create_dir_all(dir.join("run-20261211-100000-runa.token")).expect("a directory in the place of a file");

    let error = stored_run_tokens(home.path()).expect_err("an unreadable token file is an error");
    assert!(matches!(error, TokenError::Read { .. }), "{error:?}");
}

#[test]
fn the_debug_output_of_a_stored_token_never_shows_the_token() {
    let entry = StoredRunToken {
        run: "run-20261211-100000-runa".to_owned(),
        token: token("ab"),
        path: PathBuf::from("/homes/x/run-tokens/run-20261211-100000-runa.token"),
    };
    let shown = format!("{entry:?}");
    assert!(!shown.contains(&"ab".repeat(32)), "{shown}");
    assert!(shown.contains("run-20261211-100000-runa"), "{shown}");
}

/// A run directory of `home` with the files a run leaves: `out.jsonl` and `outcome.json`, where given.
fn run_dir_with(home: &Path, run: &str, out: Option<&str>, outcome: Option<&str>) -> PathBuf {
    let dir = home
        .join("tasks")
        .join("task-20261211-100000-taska")
        .join("runs")
        .join(run);
    std::fs::create_dir_all(&dir).expect("run directory");
    if let Some(text) = out {
        std::fs::write(dir.join("out.jsonl"), text).expect("out.jsonl written");
    }
    if let Some(text) = outcome {
        std::fs::write(dir.join("outcome.json"), text).expect("outcome.json written");
    }
    dir
}

#[test]
fn recovery_scrubs_a_bare_token_from_both_files_and_removes_the_token_file() {
    let home = tempfile::tempdir().expect("temp home");
    let secret = "cd".repeat(32);
    let id = run("run-20261211-100000-runa");
    let dir = run_dir_with(
        home.path(),
        id.as_str(),
        Some(&format!("{{\"text\":\"Saw {secret}\"}}\n")),
        Some(&format!("{{\"final\":\"{secret}\"}}")),
    );
    write_run_token(home.path(), &id, &ControlToken::new(secret.clone())).expect("token written");

    let outcomes = recover_run_tokens(home.path()).expect("recovered");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].run(), id.as_str());
    assert_eq!(outcomes[0].outcome(), RunTokenRecovery::Scrubbed);
    let out = std::fs::read_to_string(dir.join("out.jsonl")).expect("out read");
    let outcome = std::fs::read_to_string(dir.join("outcome.json")).expect("outcome read");
    assert_eq!(out, format!("{{\"text\":\"Saw {MARKER}\"}}\n"));
    assert_eq!(outcome, format!("{{\"final\":\"{MARKER}\"}}"));
    assert!(stored_run_tokens(home.path()).expect("listed").is_empty());
}

#[test]
fn recovery_of_a_run_that_left_no_output_files_still_removes_its_token_file() {
    let home = tempfile::tempdir().expect("temp home");
    let id = run("run-20261211-100000-runb");
    run_dir_with(home.path(), id.as_str(), None, None);
    write_run_token(home.path(), &id, &token("ab")).expect("token written");

    let outcomes = recover_run_tokens(home.path()).expect("recovered");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].outcome(), RunTokenRecovery::Scrubbed);
    assert!(stored_run_tokens(home.path()).expect("listed").is_empty());
}

#[test]
fn recovery_removes_the_token_file_of_a_run_without_a_run_directory() {
    let home = tempfile::tempdir().expect("temp home");
    let id = run("run-20261211-100000-runc");
    write_run_token(home.path(), &id, &token("ab")).expect("token written");

    let outcomes = recover_run_tokens(home.path()).expect("recovered");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].outcome(), RunTokenRecovery::NoRun);
    assert!(stored_run_tokens(home.path()).expect("listed").is_empty());
}

#[test]
fn recovery_keeps_the_token_file_when_a_file_of_the_run_cannot_be_read() {
    let home = tempfile::tempdir().expect("temp home");
    let id = run("run-20261211-100000-rund");
    let dir = run_dir_with(home.path(), id.as_str(), None, None);
    // A directory in the place of `out.jsonl` cannot be read as a file: the cleaning of the run is not known to be done.
    std::fs::create_dir_all(dir.join("out.jsonl")).expect("a directory in the place of the output");
    write_run_token(home.path(), &id, &token("ab")).expect("token written");

    let outcomes = recover_run_tokens(home.path()).expect("recovered");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].outcome(), RunTokenRecovery::Kept);
    assert_eq!(stored_run_tokens(home.path()).expect("listed").len(), 1);
}

#[test]
fn stored_skips_a_token_file_whose_name_is_not_a_run_id() {
    let home = tempfile::tempdir().expect("temp home");
    write_run_token(home.path(), &run("run-20261211-100000-runa"), &token("ab")).expect("written");
    let dir = run_token_dir(home.path());
    std::fs::write(dir.join("not-a-run.token"), "cd".repeat(32)).expect("odd token file written");

    let names: Vec<String> = stored_run_tokens(home.path())
        .expect("listed")
        .into_iter()
        .map(|entry| entry.run().to_owned())
        .collect();
    assert_eq!(names, vec!["run-20261211-100000-runa".to_owned()]);
}

#[test]
fn a_token_file_is_not_written_while_the_run_token_lock_is_held() {
    let home = tempfile::tempdir().expect("temp home");
    let held = crate::control_tokens::acquire_run_token_lock(home.path()).expect("the lock is taken");
    let file = run_token_dir(home.path()).join("run-20261211-100000-runa.token");
    let home_path = home.path().to_path_buf();
    let writer =
        std::thread::spawn(move || write_run_token(&home_path, &run("run-20261211-100000-runa"), &token("ab")));

    // The write waits while the debug collection holds the lock: the file cannot exist before the release.
    assert!(!file.exists());

    drop(held);
    writer
        .join()
        .expect("the writer thread ends")
        .expect("the token is written once the lock is free");
    assert!(file.is_file());
}
