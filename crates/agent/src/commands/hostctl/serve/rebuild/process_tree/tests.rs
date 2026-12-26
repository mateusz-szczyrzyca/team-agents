//! Unit tests of the reading of the process table, which must treat a process that ends during the read as ended.

use super::has_ended;
use rustix::io::Errno;

#[test]
fn a_status_read_that_finds_no_process_means_the_process_ended() {
    let vanished = std::io::Error::from_raw_os_error(Errno::SRCH.raw_os_error());

    assert!(
        has_ended(&vanished),
        "a process that ends while its status is read is gone, not a failure"
    );
}

#[test]
fn a_status_read_that_is_denied_is_still_a_failure() {
    let denied = std::io::Error::from_raw_os_error(Errno::ACCESS.raw_os_error());

    assert!(
        !has_ended(&denied),
        "a denied read says nothing about the process ending"
    );
}
