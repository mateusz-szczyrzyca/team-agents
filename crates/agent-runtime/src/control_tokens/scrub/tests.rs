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

#[test]
fn a_directory_at_the_path_is_refused_as_not_regular_and_left_alone() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("out.jsonl");
    std::fs::create_dir(&path).expect("create the directory");

    let err = scrub_file(&path, &token()).expect_err("a directory is not a regular file");

    assert!(matches!(&err, ScrubError::NotRegular { path: refused } if *refused == path));
    assert!(path.is_dir());
}

#[test]
fn a_symbolic_link_at_the_path_is_refused_and_its_target_is_untouched() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let target = dir.path().join("target.txt");
    std::fs::write(&target, b"the user's file run-secret-token").expect("write the target");
    let path = dir.path().join("out.jsonl");
    std::os::unix::fs::symlink(&target, &path).expect("create the link");

    let err = scrub_file(&path, &token()).expect_err("a link is not scrubbed");

    assert!(matches!(&err, ScrubError::NotRegular { path: refused } if *refused == path));
    assert_eq!(
        std::fs::read(&target).expect("read the target"),
        b"the user's file run-secret-token"
    );
}

#[test]
fn a_symbolic_link_where_the_cleaned_copy_would_go_is_not_followed() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let target = dir.path().join("target.txt");
    std::fs::write(&target, b"the user's file").expect("write the target");
    let path = dir.path().join("out.jsonl");
    std::fs::write(&path, b"a run-secret-token").expect("write the file");
    std::os::unix::fs::symlink(&target, dir.path().join(".out.jsonl.scrub")).expect("create the link");

    let rewritten = scrub_file(&path, &token()).expect("the file can be scrubbed");

    assert!(rewritten, "the file holds the token");
    assert_eq!(std::fs::read(&target).expect("read the target"), b"the user's file");
    assert_eq!(
        std::fs::read_to_string(&path).expect("read the file"),
        format!("a {MARKER}")
    );
}

#[test]
fn the_rewritten_file_is_readable_by_its_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let (_dir, path) = file_with(b"a run-secret-token");

    scrub_file(&path, &token()).expect("the file can be scrubbed");

    let mode = std::fs::metadata(&path).expect("stat the file").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn a_token_that_straddles_a_chunk_boundary_is_replaced() {
    let chunk = super::CHUNK_BYTES;
    let token_len = token().expose().len();
    for before_boundary in [1, token_len / 2, token_len - 1] {
        let start = chunk - before_boundary;
        let mut text = vec![b'x'; start];
        text.extend_from_slice(token().expose().as_bytes());
        text.extend_from_slice(b" tail");
        let (_dir, path) = file_with(&text);

        scrub_file(&path, &token()).expect("the file can be scrubbed");

        let expected = format!("{}{MARKER} tail", "x".repeat(start));
        assert_eq!(
            std::fs::read_to_string(&path).expect("read the file"),
            expected,
            "the token starting {before_boundary} bytes before the boundary"
        );
    }
}

#[test]
fn a_file_of_many_chunks_is_rewritten_in_full() {
    let filler = "y".repeat(3000);
    let mut text = String::new();
    let mut expected = String::new();
    for _ in 0..40 {
        text.push_str(&filler);
        text.push_str("run-secret-token");
        expected.push_str(&filler);
        expected.push_str(MARKER);
    }
    let (_dir, path) = file_with(text.as_bytes());

    scrub_file(&path, &token()).expect("the file can be scrubbed");

    assert_eq!(std::fs::read_to_string(&path).expect("read the file"), expected);
}

#[test]
fn a_rewrite_leaves_no_temporary_file_beside_the_file() {
    let (dir, path) = file_with(b"a run-secret-token");

    scrub_file(&path, &token()).expect("the file can be scrubbed");

    let names: Vec<std::ffi::OsString> = std::fs::read_dir(dir.path())
        .expect("read the directory")
        .map(|entry| entry.expect("directory entry").file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("out.jsonl")]);
}
