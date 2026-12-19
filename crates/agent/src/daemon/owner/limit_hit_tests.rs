//! Unit tests for [`super::apply_limit_hit_notice`].

use std::num::NonZeroU32;
use std::path::PathBuf;

use agent_core::cgroup::RunLimitHit;

use super::apply_limit_hit_notice;
use crate::daemon::notice::Notice;

#[test]
fn apply_limit_hit_notice_replaces_failure_notices_and_adds_process_limit_notice_on_clean_exit() {
    let memory_hit = Some(RunLimitHit::Memory { limit_mib: 64 });
    let process_hit = Some(RunLimitHit::Processes { limit_tasks: 32 });

    // Signal failure with memory OOM replaces NoStatus with RunLimitHit.
    assert_eq!(
        apply_limit_hit_notice(Some(Notice::NoStatus { exit: None }), memory_hit),
        Some(Notice::RunLimitHit {
            reason: "the run went over its memory limit of 64 MiB".to_owned(),
        })
    );

    // Non-terminal retry (notice = None) with memory hit does not emit premature notice.
    assert_eq!(apply_limit_hit_notice(None, memory_hit), None);

    // Clean exit (notice = None) with pids limit hit still notifies about the process limit.
    assert_eq!(
        apply_limit_hit_notice(None, process_hit),
        Some(Notice::RunLimitHit {
            reason: "the run reached its limit of 32 processes".to_owned(),
        })
    );

    // STATUS: FAILED with pids limit hit keeps Notice::Failed and appends the limit-hit sentence.
    assert_eq!(
        apply_limit_hit_notice(
            Some(Notice::Failed {
                message: "fork failed".to_owned(),
            }),
            process_hit,
        ),
        Some(Notice::Failed {
            message: "fork failed\n\nthe run reached its limit of 32 processes".to_owned(),
        })
    );

    // Questions notice is never overwritten by a limit hit.
    let questions = Some(Notice::Questions {
        number: NonZeroU32::new(1).expect("nz"),
        file: PathBuf::from("questions-1.md"),
    });
    assert_eq!(apply_limit_hit_notice(questions.clone(), process_hit), questions);

    // No limit hit leaves any notice unchanged.
    assert_eq!(
        apply_limit_hit_notice(Some(Notice::NoStatus { exit: None }), None),
        Some(Notice::NoStatus { exit: None })
    );
}
