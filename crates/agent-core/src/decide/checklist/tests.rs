//! Tests of the checklist decision: each step of publication for each state of the checklist, and the title of a request.

use super::{ChecklistState, ChecklistStep, checklist_step, checklist_title};

// Rule: a repository without a checklist publishes at once, whatever the limit.
#[test]
fn off_publishes() {
    assert_eq!(checklist_step(ChecklistState::Off, 15), ChecklistStep::Publish);
}

// Rule: a limit of zero does not wait for the checklist.
#[test]
fn zero_minutes_publishes() {
    assert_eq!(checklist_step(ChecklistState::NotAsked, 0), ChecklistStep::Publish);
    assert_eq!(
        checklist_step(
            ChecklistState::Out {
                waited_minutes: Some(1)
            },
            0
        ),
        ChecklistStep::Publish
    );
}

// Rule: a pass that has no request yet asks a worker first.
#[test]
fn not_asked_asks() {
    assert_eq!(checklist_step(ChecklistState::NotAsked, 15), ChecklistStep::Ask);
}

// Rule: a request still out within the limit holds the round.
#[test]
fn out_within_the_limit_waits() {
    assert_eq!(
        checklist_step(
            ChecklistState::Out {
                waited_minutes: Some(14)
            },
            15
        ),
        ChecklistStep::Wait
    );
}

// Rule: at the limit and past it, the round goes on without the report.
#[test]
fn out_past_the_limit_publishes() {
    assert_eq!(
        checklist_step(
            ChecklistState::Out {
                waited_minutes: Some(15)
            },
            15
        ),
        ChecklistStep::Publish
    );
    assert_eq!(
        checklist_step(
            ChecklistState::Out {
                waited_minutes: Some(40)
            },
            15
        ),
        ChecklistStep::Publish
    );
}

// Rule: a request whose age is unknown does not hold the round.
#[test]
fn out_of_unknown_age_publishes() {
    assert_eq!(
        checklist_step(ChecklistState::Out { waited_minutes: None }, 15),
        ChecklistStep::Publish
    );
}

// Rule: a request that ended lets the round go on, with or without a report.
#[test]
fn ended_publishes() {
    assert_eq!(checklist_step(ChecklistState::Ended, 15), ChecklistStep::Publish);
}

// Rule: the title names the items and the stage, and never the head commit.
#[test]
fn the_title_names_the_items_and_the_pass_but_not_the_head() {
    assert_eq!(
        checklist_title("1.1, 1.2", "fix pass 1"),
        "Checklist before the review of 1.1, 1.2, fix pass 1"
    );
    assert_eq!(
        checklist_title("1.1", "first round"),
        "Checklist before the review of 1.1, first round"
    );
}
