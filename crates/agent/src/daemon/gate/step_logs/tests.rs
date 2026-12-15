//! Unit tests of the copy of the full step logs: which directories and files are opened, and how much of a file is copied.

use std::ffi::CString;
use std::io::Write;
use std::os::fd::{AsFd, OwnedFd};

use rustix::fs::{Mode, OFlags};

use super::*;
use crate::fixtures::task;

/// One mebibyte, the unit of the sizes the copy is tested with.
const MIB: usize = 1024 * 1024;

/// Opens `dir` as the copy opens a directory of the checkout: a descriptor, not a path.
fn open_dir(dir: &Path) -> OwnedFd {
    rustix::fs::open(dir, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty()).expect("directory")
}

/// Opens the step log `name` in `dir` the way the copy does, through the directory's descriptor.
fn open_in(dir: &Path, name: &str) -> io::Result<(File, u64)> {
    let directory = open_dir(dir);
    open_step_log(directory.as_fd(), &CString::new(name).expect("name without a NUL byte"))
}

#[test]
fn a_symbolic_link_is_refused_instead_of_followed() {
    let dir = tempfile::tempdir().expect("temp dir");
    let target = dir.path().join("outside.log");
    std::fs::write(&target, "outside the checkout\n").expect("outside file");
    let link = dir.path().join("rust-tests.log");
    std::os::unix::fs::symlink(&target, &link).expect("symbolic link");

    let Err(_refused) = open_in(dir.path(), "rust-tests.log") else {
        panic!("a symbolic link to a file outside the checkout is not opened for copying");
    };
}

#[test]
fn a_directory_is_refused_as_a_step_log() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::create_dir(dir.path().join("rust-tests.log")).expect("directory");

    let Err(error) = open_in(dir.path(), "rust-tests.log") else {
        panic!("a directory is not a step log");
    };

    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn a_fifo_is_refused_without_waiting_for_a_writer() {
    let dir = tempfile::tempdir().expect("temp dir");
    rustix::fs::mkfifoat(open_dir(dir.path()), "rust-tests.log", Mode::RUSR | Mode::WUSR).expect("fifo");

    // Without `O_NONBLOCK` this open waits for a writer that never comes, and the test does not return.
    let Err(error) = open_in(dir.path(), "rust-tests.log") else {
        panic!("a FIFO is not a step log");
    };

    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn a_step_log_that_grows_after_it_was_opened_is_copied_only_up_to_its_length_at_open() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = dir.path().join("rust-tests.log");
    std::fs::write(&source, vec![b'a'; MIB]).expect("step log");
    let (mut input, length) = open_in(dir.path(), "rust-tests.log").expect("step log opens");
    std::fs::OpenOptions::new()
        .append(true)
        .open(&source)
        .expect("step log for appending")
        .write_all(&vec![b'b'; MIB])
        .expect("growth of the step log");
    let destination = dir.path().join("gate-1.rust-tests.log");

    copy_open_capped(&mut input, length, &destination).expect("copy of the step log");

    assert_eq!(std::fs::read(&destination).expect("kept copy"), vec![b'a'; MIB]);
}

/// Builds a checkout whose `build` (`linked_at_build` true) or `build/gate` is a link to a directory outside it, the
/// outside directory holding a regular `rust-tests.log`. Returns the root holding the checkout, the outside directory's
/// log and the gate log of the checkout.
fn checkout_with_a_linked_step_log_directory(linked_at_build: bool) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let root = tempfile::tempdir().expect("temp dir");
    let checkout = root.path().join("checkout");
    std::fs::create_dir(&checkout).expect("checkout");
    let outside = root.path().join("outside").join("gate");
    std::fs::create_dir_all(&outside).expect("outside directory");
    std::fs::write(outside.join("rust-tests.log"), "outside the checkout\n").expect("outside step log");
    if linked_at_build {
        let build_target = root.path().join("outside");
        std::os::unix::fs::symlink(&build_target, checkout.join("build")).expect("linked build");
    } else {
        std::fs::create_dir(checkout.join("build")).expect("build");
        std::os::unix::fs::symlink(&outside, checkout.join("build").join("gate")).expect("linked gate");
    }
    let log = root.path().join("gate-1.log");
    std::fs::write(&log, "gate failed\n").expect("gate log");
    (root, checkout, log)
}

#[tokio::test]
async fn a_linked_build_directory_is_not_followed_and_nothing_is_copied() {
    let (root, checkout, log) = checkout_with_a_linked_step_log_directory(true);

    keep(&checkout, &log, &task(1)).await;

    assert_eq!(std::fs::read_to_string(&log).expect("gate log"), "gate failed\n");
    assert!(
        !root.path().join("gate-1.rust-tests.log").exists(),
        "no step log is copied through a link"
    );
}

#[tokio::test]
async fn a_linked_step_log_directory_is_not_followed_and_nothing_is_copied() {
    let (root, checkout, log) = checkout_with_a_linked_step_log_directory(false);

    keep(&checkout, &log, &task(1)).await;

    assert_eq!(std::fs::read_to_string(&log).expect("gate log"), "gate failed\n");
    assert!(
        !root.path().join("gate-1.rust-tests.log").exists(),
        "no step log is copied through a link"
    );
}

/// A checkout whose `build/gate/` holds each `(step, text)` as `<step>.log`, beside a gate log `gate-1.log`. Returns the
/// root holding both, the checkout and the gate log.
fn checkout_with_step_logs(steps: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let root = tempfile::tempdir().expect("temp dir");
    let checkout = root.path().join("checkout");
    let step_dir = checkout.join("build").join("gate");
    std::fs::create_dir_all(&step_dir).expect("step-log directory");
    for (step, text) in steps {
        std::fs::write(step_dir.join(format!("{step}.log")), text).expect("step log");
    }
    let log = root.path().join("gate-1.log");
    std::fs::write(&log, "gate failed\n").expect("gate log");
    (root, checkout, log)
}

// Rule (#876): a step whose full log shows the message of a refused file access is named, the others are not.
#[tokio::test]
async fn a_step_log_with_a_refused_write_is_named_and_a_clean_one_is_not() {
    let (_root, checkout, log) = checkout_with_step_logs(&[
        ("rust-static", "clippy: 0 findings\n"),
        (
            "rust-tests",
            "Why: cannot write the file \"/tmp/tam/task-1\" of the run: Permission denied (os error 13)\n",
        ),
    ]);

    let refused = keep(&checkout, &log, &task(1)).await;

    assert_eq!(refused, vec!["rust-tests".to_owned()]);
}

// Rule (#876): the `Debug` name of the error kind counts as a refusal as well as its message.
#[tokio::test]
async fn a_step_log_with_the_debug_name_of_a_refusal_is_named() {
    let (_root, checkout, log) = checkout_with_step_logs(&[(
        "rust-tests",
        "launch: LayDown { path: \"/tmp/tam/x\", source: Os { code: 13, kind: PermissionDenied } }\n",
    )]);

    let refused = keep(&checkout, &log, &task(1)).await;

    assert_eq!(refused, vec!["rust-tests".to_owned()]);
}

// Rule (#876): step logs that fail for another reason name no step, and the gate log only names the kept copies.
#[tokio::test]
async fn step_logs_without_a_refusal_name_no_step() {
    let (_root, checkout, log) = checkout_with_step_logs(&[("rust-tests", "assertion `left == right` failed\n")]);

    let refused = keep(&checkout, &log, &task(1)).await;

    assert!(refused.is_empty(), "{refused:?}");
    assert_eq!(
        std::fs::read_to_string(&log).expect("gate log"),
        format!(
            "gate failed\nfull log: tasks/{}/gate-1.rust-tests.log\n",
            task(1).as_str()
        )
    );
}

// Rule (#876): the refusal is looked for in the whole kept copy, not only in its first part.
#[tokio::test]
async fn a_refusal_at_the_end_of_a_long_step_log_is_found() {
    let long = format!("{}Permission denied (os error 13)\n", "ok\n".repeat(MIB));
    let (_root, checkout, log) = checkout_with_step_logs(&[("rust-tests", &long)]);

    let refused = keep(&checkout, &log, &task(1)).await;

    assert_eq!(refused, vec!["rust-tests".to_owned()]);
}
