use std::str::FromStr;

use crate::ids::TaskId;
use crate::state::{IdleCause, Member, Participant, Timestamp};
use crate::status::TaskStatus;

fn member() -> Member {
    Member::new(
        TaskId::from_str("task-20261211-140113-4jfi").unwrap(),
        Participant::Normal("claude-1".parse().unwrap()),
    )
}

#[test]
fn task_git_boundary_failure_transitions_terminal_and_waiting_tasks_and_clears_waits() {
    let now = Timestamp::from_str("2026-12-11T15:00:00Z").unwrap();

    // Waiting -> Failed (not allowed by ordinary transition table)
    let mut waiting = member();
    waiting.transition(TaskStatus::Running).unwrap();
    waiting.transition(TaskStatus::Waiting).unwrap();
    waiting.set_idle(Some(IdleCause::Sleeping));
    assert!(waiting.fail_git_boundary());
    assert_eq!(waiting.status(), TaskStatus::Failed);
    assert_eq!(waiting.idle(), None);
    assert_eq!(waiting.waiting_since(), None);
    // Already failed: idempotent no-op
    assert!(!waiting.fail_git_boundary());

    // Done -> Failed (not allowed by ordinary transition table)
    let mut done = member();
    done.transition(TaskStatus::Running).unwrap();
    done.transition(TaskStatus::Done).unwrap();
    assert!(done.fail_git_boundary());
    assert_eq!(done.status(), TaskStatus::Failed);

    // Queued with waiting_since -> Failed
    let mut queued = member();
    queued.start_waiting(now);
    assert!(queued.fail_git_boundary());
    assert_eq!(queued.status(), TaskStatus::Failed);
    assert_eq!(queued.waiting_since(), None);
}
