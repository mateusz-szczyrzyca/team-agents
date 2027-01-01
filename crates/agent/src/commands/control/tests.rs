//! The lines `agent stop`, `pause`, `unpause` and `resume` print for what the daemon answered.

use agent_core::ids::TaskId;
use agent_core::protocol::Reply;

use super::{ControlError, print_reached};

/// The task `n` of the tests.
fn task(n: u32) -> TaskId {
    format!("task-20261111-153001-a1b{n}").parse().unwrap()
}

#[test]
fn a_resume_that_stopped_a_task_again_prints_the_resumed_lines_and_then_the_line_of_that_task() {
    let reply = Reply::ResumedOutsideRound {
        tasks: vec![task(1), task(2)],
        outside: vec![task(2)],
    };
    let mut out = Vec::new();

    print_reached(reply, "Resumed", &mut out).unwrap();

    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!(
            "Resumed {}\nResumed {}\ntask {} has no open round: it was stopped again\n",
            task(1),
            task(2),
            task(2)
        )
    );
}

#[test]
fn an_applied_reply_prints_only_the_lines_of_the_tasks_it_reached() {
    let reply = Reply::Applied {
        tasks: vec![task(1), task(2)],
        entry: None,
    };
    let mut out = Vec::new();

    print_reached(reply, "Resumed", &mut out).unwrap();

    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!("Resumed {}\nResumed {}\n", task(1), task(2))
    );
}

#[test]
fn a_reply_of_another_kind_is_refused_with_its_name() {
    let mut out = Vec::new();

    let error = print_reached(Reply::Teams { teams: Vec::new() }, "Stopped", &mut out).unwrap_err();

    assert!(
        matches!(error, ControlError::UnexpectedReply { kind: "teams" }),
        "{error:?}"
    );
    assert_eq!(out, Vec::<u8>::new());
}
