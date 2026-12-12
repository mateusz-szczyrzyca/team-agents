//! Tests of the run-token lock: while one holder has it, a second holder is refused without waiting.

use super::{LOCK_FILE, acquire_run_token_lock, lock_path};

/// Tries to lock the lock file of `home` without waiting, from a file of its own, and reports whether it got the lock.
fn lock_is_free(home: &std::path::Path) -> bool {
    let probe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock_path(home))
        .expect("the lock file exists once it is taken");
    match rustix::fs::flock(&probe, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => true,
        Err(errno) if errno == rustix::io::Errno::WOULDBLOCK => false,
        Err(errno) => panic!("unexpected flock failure: {errno}"),
    }
}

#[test]
fn the_lock_file_is_named_beside_the_token_directory() {
    let home = tempfile::tempdir().expect("temp dir");
    let _lock = acquire_run_token_lock(home.path()).expect("the lock is taken");

    assert_eq!(lock_path(home.path()), home.path().join(LOCK_FILE));
    assert!(lock_path(home.path()).is_file());
}

#[test]
fn a_held_lock_refuses_another_holder_until_it_is_released() {
    let home = tempfile::tempdir().expect("temp dir");
    let held = acquire_run_token_lock(home.path()).expect("the lock is taken");

    assert!(!lock_is_free(home.path()));

    drop(held);
    assert!(lock_is_free(home.path()));
}
