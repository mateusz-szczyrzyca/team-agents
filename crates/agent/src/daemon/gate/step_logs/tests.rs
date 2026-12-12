//! Unit tests of the copy of the full step logs: what is opened, and how much of it is copied.

use std::io::Write;

use super::*;

/// One mebibyte, the unit of the sizes the copy is tested with.
const MIB: usize = 1024 * 1024;

#[tokio::test]
async fn a_symbolic_link_is_refused_instead_of_followed() {
    let dir = tempfile::tempdir().expect("temp dir");
    let target = dir.path().join("outside.log");
    std::fs::write(&target, "outside the checkout\n").expect("outside file");
    let link = dir.path().join("rust-tests.log");
    std::os::unix::fs::symlink(&target, &link).expect("symbolic link");

    let Err(_refused) = open_regular(&link).await else {
        panic!("a symbolic link to a file outside the checkout is not opened for copying");
    };
}

#[tokio::test]
async fn a_directory_is_refused_as_a_step_log() {
    let dir = tempfile::tempdir().expect("temp dir");
    let step_log = dir.path().join("rust-tests.log");
    std::fs::create_dir(&step_log).expect("directory");

    let Err(error) = open_regular(&step_log).await else {
        panic!("a directory is not a step log");
    };

    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[tokio::test]
async fn a_step_log_that_grows_after_it_was_opened_is_copied_only_up_to_its_length_at_open() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = dir.path().join("rust-tests.log");
    std::fs::write(&source, vec![b'a'; MIB]).expect("step log");
    let (mut input, length) = open_regular(&source).await.expect("step log opens");
    std::fs::OpenOptions::new()
        .append(true)
        .open(&source)
        .expect("step log for appending")
        .write_all(&vec![b'b'; MIB])
        .expect("growth of the step log");
    let destination = dir.path().join("gate-1.rust-tests.log");

    copy_open_capped(&mut input, length, &destination)
        .await
        .expect("copy of the step log");

    assert_eq!(std::fs::read(&destination).expect("kept copy"), vec![b'a'; MIB]);
}
