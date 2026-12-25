//! Unit tests of the decisions of a rebuild that the process tests cannot reach: a git that cannot start or does not
//! end is a failure, not a refusal.

use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::ExitStatus;

use super::{Halt, RebuildError, merge_halt};
use super::{MAX_PASSES, may_start_over};

/// The exit status of a program that ended with `code`.
fn exited_with(code: i32) -> ExitStatus {
    ExitStatus::from_raw(code << 8)
}

#[test]
fn a_merge_that_git_ends_unsuccessfully_refuses_the_clone() {
    let error = RebuildError::Ended {
        step: "git merge --ff-only origin/main".to_owned(),
        status: exited_with(128),
        stderr: "fatal: Not possible to fast-forward".to_owned(),
    };
    match merge_halt(Path::new("/clone"), error) {
        Halt::Refused(text) => assert!(
            text.contains("cannot be fast-forwarded"),
            "the refusal says why: {text}"
        ),
        _ => panic!("an unsuccessful merge is a refusal"),
    }
}

#[test]
fn a_merge_that_git_cannot_start_fails_the_rebuild() {
    let error = RebuildError::Spawn {
        step: "git merge --ff-only origin/main".to_owned(),
        source: std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"),
    };
    assert!(
        matches!(
            merge_halt(Path::new("/clone"), error),
            Halt::Failed(RebuildError::Spawn { .. })
        ),
        "a git that cannot start is a failure, not a refusal"
    );
}

#[test]
fn a_merge_that_does_not_end_in_time_fails_the_rebuild() {
    let error = RebuildError::Hung {
        step: "git merge --ff-only origin/main".to_owned(),
        seconds: 120,
    };
    assert!(
        matches!(
            merge_halt(Path::new("/clone"), error),
            Halt::Failed(RebuildError::Hung { .. })
        ),
        "a git that does not end is a failure, not a refusal"
    );
}

#[test]
fn a_rebuild_starts_over_only_while_it_has_passes_left() {
    assert!(may_start_over(1), "the first pass may be followed by a start-over");
    assert!(may_start_over(MAX_PASSES - 1), "the last start-over is allowed");
    assert!(
        !may_start_over(MAX_PASSES),
        "a rebuild that used all its passes is refused"
    );
}
