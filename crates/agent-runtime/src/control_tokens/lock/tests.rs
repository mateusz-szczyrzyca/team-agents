//! Tests of the run-token lock: while one holder has it, a second holder is refused without waiting.

use super::acquire_run_token_lock;

/// Tries to lock `home` without waiting, from a descriptor of its own, and reports whether it got the lock.
fn lock_is_free(home: &std::path::Path) -> bool {
    let probe = std::fs::File::open(home).expect("the home directory is readable");
    match rustix::fs::flock(&probe, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => true,
        Err(errno) if errno == rustix::io::Errno::WOULDBLOCK => false,
        Err(errno) => panic!("unexpected flock failure: {errno}"),
    }
}

#[test]
fn the_lock_creates_no_file_in_the_home() {
    let home = tempfile::tempdir().expect("temp dir");
    let _lock = acquire_run_token_lock(home.path()).expect("the lock is taken");

    let names: Vec<_> = std::fs::read_dir(home.path())
        .expect("home listed")
        .map(|entry| entry.expect("entry read").file_name())
        .collect();
    assert_eq!(names, Vec::<std::ffi::OsString>::new());
}

#[test]
fn a_held_lock_refuses_another_holder_until_it_is_released() {
    let home = tempfile::tempdir().expect("temp dir");
    let held = acquire_run_token_lock(home.path()).expect("the lock is taken");

    assert!(!lock_is_free(home.path()));

    drop(held);
    assert!(lock_is_free(home.path()));
}
