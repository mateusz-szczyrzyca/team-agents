//! The tail of a stage check's log is read only from a regular file of its own: the log lies in the run's writable task
//! directory, so a run could put a link to any file the daemon may read in its place (#1152).

use std::os::unix::fs::OpenOptionsExt as _;
use std::time::Duration;

use super::read_log_tail;

/// What the file a run points its log at holds; it must never come back in the tail.
const SECRET: &str = "github_token = \"not-a-real-token-1152\"";

/// Writes `SECRET` into `secrets.toml` of `dir`, outside the task directory the log lies in.
fn secret_file(dir: &std::path::Path) -> std::path::PathBuf {
    let secrets = dir.join("secrets.toml");
    std::fs::write(&secrets, format!("{SECRET}\n")).expect("write the secret file");
    secrets
}

/// The task directory of the test, where the run may write.
fn task_dir(dir: &std::path::Path) -> std::path::PathBuf {
    let task = dir.join("task");
    std::fs::create_dir(&task).expect("create the task directory");
    task
}

#[tokio::test]
async fn a_regular_log_is_still_read() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let log = task_dir(dir.path()).join("stage-1.log");
    std::fs::write(&log, "first\nsecond\n").expect("write the log");
    assert_eq!(read_log_tail(&log).await.expect("a regular log reads"), "first\nsecond");
}

#[tokio::test]
async fn a_log_replaced_by_a_symlink_is_not_read() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let secrets = secret_file(dir.path());
    let log = task_dir(dir.path()).join("stage-1.log");
    std::os::unix::fs::symlink(&secrets, &log).expect("link the log to the secret file");
    let read = read_log_tail(&log).await;
    assert!(read.is_err(), "a symlinked log must not be read, got {read:?}");
}

#[tokio::test]
async fn a_log_hard_linked_to_another_file_is_not_read() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let secrets = secret_file(dir.path());
    let log = task_dir(dir.path()).join("stage-1.log");
    std::fs::hard_link(&secrets, &log).expect("hard-link the log to the secret file");
    let read = read_log_tail(&log).await;
    assert!(read.is_err(), "a log with a second name must not be read, got {read:?}");
}

#[tokio::test]
async fn a_fifo_in_place_of_the_log_is_refused_without_blocking() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let log = task_dir(dir.path()).join("stage-1.log");
    rustix::fs::mkfifoat(rustix::fs::CWD, &log, rustix::fs::Mode::from_raw_mode(0o600)).expect("make a fifo");
    let read = tokio::time::timeout(Duration::from_secs(10), read_log_tail(&log)).await;
    // A reader still blocked in open(2) would keep the runtime from shutting down: a writer lets it go. When no reader
    // waits, the non-blocking open fails with ENXIO, which is the expected case and needs nothing.
    let writer = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits().cast_signed())
        .open(&log);
    drop(writer);
    let read = read.expect("opening a fifo in place of the log must not block the daemon");
    assert!(read.is_err(), "a fifo must not be read as a log, got {read:?}");
}
