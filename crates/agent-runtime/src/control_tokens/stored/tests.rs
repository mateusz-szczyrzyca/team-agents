//! Contracts of the token files: their modes and contents, their listing, and the errors of a damaged directory.

use super::*;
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
