//! Tests of the run token replacement in a run's files.

use std::path::PathBuf;

use agent_core::protocol::ControlToken;

use super::{MARKER, ScrubError, scrub_file};

/// A token with a value that is easy to find in a text.
fn token() -> ControlToken {
    ControlToken::new("run-secret-token".to_owned())
}

/// Writes `text` into a new file of a temporary directory and returns the directory with the file's path.
fn file_with(text: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("out.jsonl");
    std::fs::write(&path, text).expect("write the file");
    (dir, path)
}

#[test]
fn rewrites_every_occurrence_of_the_token_with_the_marker() {
    let (_dir, path) = file_with(b"first run-secret-token then run-secret-token");

    let rewritten = scrub_file(&path, &token()).expect("the file can be scrubbed");

    assert!(rewritten, "a file that holds the token is rewritten");
    let expected = format!("first {MARKER} then {MARKER}");
    assert_eq!(std::fs::read_to_string(&path).expect("read the file"), expected);
}

#[test]
fn keeps_the_text_around_the_token_byte_for_byte() {
    let (_dir, path) = file_with("é run-secret-token ü\n".as_bytes());

    let rewritten = scrub_file(&path, &token()).expect("the file can be scrubbed");

    assert!(rewritten);
    let expected = format!("é {MARKER} ü\n");
    assert_eq!(std::fs::read_to_string(&path).expect("read the file"), expected);
}

#[test]
fn leaves_a_file_without_the_token_untouched() {
    let text = b"nothing secret here\n";
    let (_dir, path) = file_with(text);

    let rewritten = scrub_file(&path, &token()).expect("the file can be scrubbed");

    assert!(!rewritten, "a file without the token is not rewritten");
    assert_eq!(std::fs::read(&path).expect("read the file"), text);
}

#[test]
fn an_empty_token_changes_nothing() {
    let text = b"text\n";
    let (_dir, path) = file_with(text);

    let rewritten = scrub_file(&path, &ControlToken::new(String::new())).expect("the file can be scrubbed");

    assert!(!rewritten);
    assert_eq!(std::fs::read(&path).expect("read the file"), text);
}

#[test]
fn a_missing_file_is_a_read_error_with_its_path() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let missing = dir.path().join("outcome.json");

    let err = scrub_file(&missing, &token()).expect_err("the file does not exist");

    assert!(matches!(&err, ScrubError::Read { path, .. } if *path == missing));
}
