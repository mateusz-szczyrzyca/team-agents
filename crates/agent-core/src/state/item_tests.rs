//! The rejections of an item kept in its progress: the count, why each one came, and the fact the next run of the item
//! was started after it. A state written before this count loads with none.

use std::num::NonZeroU32;

use crate::decide::rejection::Rejections;
use crate::ids::AgentName;
use crate::ids::{BranchName, InvestigatorName, ItemId, TaskId};
use crate::state::checked::CheckedMut;
use crate::state::fixtures::{assert_refused, at};
use crate::state::{
    AdvanceError, Completion, InvalidAdvance, ItemPhase, ItemProgress, PhaseKind, PrNumber, PullRequest, Rejection,
    RejectionError, Review, ReviewOutcome, State, Timestamp,
};
use crate::status::ReviewVerdict;
use crate::task_list::ItemMark;

/// The item these tests count the rejections of.
fn item() -> ItemId {
    "1.1".parse().unwrap()
}

/// The member's task, which the lead returns the work to.
fn member_task() -> TaskId {
    "task-20261120-144101-r7q2".parse().unwrap()
}

/// An item a member works on, in progress on `branch`.
fn working() -> ItemProgress {
    let mut progress = ItemProgress::new(item(), ItemMark::Open);
    progress
        .advance(ItemPhase::InProgress {
            assignee: "codex-1".parse::<AgentName>().unwrap(),
            branch: "agents/codex-1/item-1-1".parse::<BranchName>().unwrap(),
        })
        .unwrap();
    progress
}

/// When the rejections of these tests happen: `seconds` after the fixture's epoch.
fn when(seconds: i64) -> Timestamp {
    let time = at(0)
        .as_utc()
        .checked_add(time::Duration::seconds(seconds))
        .expect("the time of a test fits a timestamp");
    Timestamp::from_utc(time).expect("the time of a test fits a timestamp")
}

#[test]
fn a_new_item_has_been_returned_no_time() {
    let progress = working();

    assert_eq!(progress.counted_rejections(5), Rejections::none(5));
}

#[test]
fn a_rejected_item_keeps_the_count_its_reasons_and_the_start_of_its_next_run_and_writes_them() {
    let mut progress = working();

    progress
        .record_rejection("the tests of the reader are missing".to_owned(), when(1))
        .unwrap();
    let next = progress
        .record_rejection("the count is not in the state".to_owned(), when(2))
        .unwrap();
    // The rejection before this one is what this one settles: the member had not started a run after it yet.
    assert_eq!(next, Some(when(1)));
    let started = progress
        .record_rejection("the status line is not shown".to_owned(), when(3))
        .unwrap();

    assert_eq!(started, Some(when(2)));
    let returned = progress.rejections().unwrap();
    assert_eq!(returned.len(), 3);
    assert_eq!(
        returned.first().map(Rejection::reason),
        Some("the tests of the reader are missing")
    );
    assert_eq!(
        returned.last().map(Rejection::reason),
        Some("the status line is not shown")
    );
    let written: serde_json::Value = serde_json::to_value(&progress).unwrap();
    let entries = written["rejections"].as_array().expect("the rejections are written");
    assert_eq!(entries.len(), 3, "{written}");
    assert_eq!(
        entries.first().map(|entry| entry["reason"].clone()),
        Some(serde_json::json!("the tests of the reader are missing"))
    );
    let run_of = |index: usize| {
        progress
            .rejections()
            .and_then(|recorded| recorded.get(index))
            .and_then(Rejection::counted_in)
    };
    assert_eq!(run_of(0), None, "the first rejection has no run that carries it yet");
    assert_eq!(run_of(1), None, "the second rejection has no run that carries it yet");
    assert_eq!(run_of(2), None, "the last rejection waits for the member's next run");
}

#[test]
fn a_rejection_of_an_item_that_left_its_phase_or_has_no_reason_is_refused() {
    let mut pending = ItemProgress::new(item(), ItemMark::Open);
    assert_eq!(
        pending.record_rejection("x".to_owned(), when(1)),
        Err(RejectionError::NotWorkedOn { item: item() })
    );

    let mut progress = working();
    assert_eq!(
        progress.record_rejection("   ".to_owned(), when(1)),
        Err(RejectionError::NoReason { item: item() })
    );
}

#[test]
fn a_rejection_that_names_the_same_time_twice_is_refused() {
    let mut progress = working();
    progress
        .record_rejection("the branch is not gated".to_owned(), when(1))
        .unwrap();

    assert_eq!(
        progress.record_rejection("the branch is not gated".to_owned(), when(1)),
        Err(RejectionError::AlreadyCounted {
            item: item(),
            at: when(1)
        })
    );
}

#[test]
fn a_rejection_whose_next_run_started_before_it_is_refused() {
    let mut progress = working();
    progress.record_rejection("one".to_owned(), when(2)).unwrap();
    progress.record_rejection("two".to_owned(), when(3)).unwrap();

    assert_eq!(
        progress.next_run_started(NonZeroU32::new(2).unwrap(), when(1)),
        Err(RejectionError::RunBeforeRejection {
            item: item(),
            run_started_at: when(1),
            counted: when(2),
        })
    );
}

#[test]
fn a_rejection_is_counted_when_the_next_run_of_the_item_starts_and_only_once() {
    let mut progress = working();
    progress
        .record_rejection("the count is not saved".to_owned(), when(1))
        .unwrap();
    progress
        .record_rejection("the count is not shown".to_owned(), when(2))
        .unwrap();

    assert_eq!(progress.counted_rejections(5), Rejections::none(5));
    assert_eq!(progress.next_run_started(NonZeroU32::new(37).unwrap(), when(2)), Ok(2));
    assert_eq!(progress.counted_rejections(5).get(), 2);
    // The same run does not close a rejection twice.
    assert_eq!(progress.next_run_started(NonZeroU32::new(37).unwrap(), when(3)), Ok(0));
}

#[test]
fn an_item_whose_first_reason_is_counted_is_refused_when_read() {
    let mut written = serde_json::to_value(working()).unwrap();
    written["rejections"] = serde_json::json!([{"at": "2026-11-22T00:00:01Z", "reason": "x", "counted_in": 37}]);

    assert_refused::<ItemProgress>(&written);
}

#[test]
fn a_state_written_before_the_count_loads_and_counts_from_zero() {
    let state = State::from_json(include_str!("../../tests/fixtures/state-before-renewals.json"))
        .expect("a state of main loads");
    let found = state
        .find_task(&member_task())
        .expect("the task of the fixture is in the state");
    let team_id = found.team.id().clone();
    let team = state.team(&team_id).expect("the team of the fixture is in the state");

    assert!(!team.items().is_empty(), "the fixture has an item in progress");
    for progress in team.items() {
        assert_eq!(progress.counted_rejections(5), Rejections::none(5));
        assert_eq!(progress.rejections(), None);
    }
}

#[test]
fn complete_merged_by_human_refuses_pending_in_progress_approved_done() {
    let pr = PullRequest {
        number: PrNumber::new(NonZeroU32::new(7).unwrap()),
        branch: "agents/codex-1/item-1-1".parse().unwrap(),
        opened_at: when(1),
    };
    let approved_reviews = vec![
        Review {
            reviewer: "inv-1".parse::<InvestigatorName>().unwrap(),
            task: "task-20261120-144102-r7q2".parse().unwrap(),
            requested_at: when(1),
            outcome: ReviewOutcome::Submitted {
                verdict: ReviewVerdict::Approve,
                at: when(2),
            },
        },
        Review {
            reviewer: "inv-2".parse::<InvestigatorName>().unwrap(),
            task: "task-20261120-144103-r7q2".parse().unwrap(),
            requested_at: when(1),
            outcome: ReviewOutcome::Submitted {
                verdict: ReviewVerdict::Approve,
                at: when(2),
            },
        },
    ];

    let mut approved = working();
    approved
        .advance(ItemPhase::InReview {
            pr: pr.clone(),
            reviews: approved_reviews.clone(),
        })
        .unwrap();
    approved
        .advance(ItemPhase::Approved {
            pr: pr.clone(),
            reviews: approved_reviews.clone(),
        })
        .unwrap();

    let mut done = working();
    done.advance(ItemPhase::InReview {
        pr: pr.clone(),
        reviews: approved_reviews.clone(),
    })
    .unwrap();
    done.advance(ItemPhase::Approved {
        pr: pr.clone(),
        reviews: approved_reviews,
    })
    .unwrap();
    done.advance(ItemPhase::Done {
        completion: Completion::Merged {
            pr: pr.clone(),
            at: when(5),
            merged_head: None,
            merge_commit: None,
        },
    })
    .unwrap();

    let cases = [
        (ItemProgress::new(item(), ItemMark::Open), PhaseKind::Pending),
        (working(), PhaseKind::InProgress),
        (approved, PhaseKind::Approved),
        (done, PhaseKind::Done),
    ];

    for (mut progress, kind) in cases {
        let mut handle = CheckedMut::new(&mut progress);
        let err = handle
            .complete_merged_by_human(&pr, when(10))
            .expect_err("non-review/fixing phase must be refused");
        assert_eq!(
            err,
            AdvanceError::Transition(InvalidAdvance {
                item: item(),
                from: kind,
                to: PhaseKind::Done,
            })
        );
    }
}

#[test]
fn complete_merged_by_human_keeps_the_recorded_pr_in_review_and_fixing() {
    let pr = PullRequest {
        number: PrNumber::new(NonZeroU32::new(7).unwrap()),
        branch: "agents/codex-1/item-1-1".parse().unwrap(),
        opened_at: when(1),
    };
    let mut in_review = working();
    in_review
        .advance(ItemPhase::InReview {
            pr: pr.clone(),
            reviews: vec![Review {
                reviewer: "inv-1".parse().unwrap(),
                task: "task-20261120-144102-r7q2".parse().unwrap(),
                requested_at: when(1),
                outcome: ReviewOutcome::Submitted {
                    verdict: ReviewVerdict::RequestChanges,
                    at: when(2),
                },
            }],
        })
        .unwrap();
    let mut fixing = in_review.clone();
    fixing
        .advance(ItemPhase::Fixing {
            assignee: "codex-1".parse().unwrap(),
            branch: pr.branch.clone(),
            pr: pr.clone(),
        })
        .unwrap();
    let mismatches = [
        PullRequest {
            number: PrNumber::new(NonZeroU32::new(8).unwrap()),
            ..pr.clone()
        },
        PullRequest {
            branch: "agents/codex-1/another-item".parse().unwrap(),
            ..pr.clone()
        },
        PullRequest {
            opened_at: when(3),
            ..pr.clone()
        },
    ];

    for original in [in_review, fixing] {
        for other in &mismatches {
            let mut progress = original.clone();
            let before = progress.clone();
            assert_eq!(
                CheckedMut::new(&mut progress).complete_merged_by_human(other, when(10)),
                Err(AdvanceError::ReviewPassNotKept { item: item() }),
                "phase {:?}, supplied PR {other:?}",
                original.phase()
            );
            assert_eq!(progress, before, "a refused PR must leave the item unchanged");
        }
        let mut progress = original;
        CheckedMut::new(&mut progress)
            .complete_merged_by_human(&pr, when(10))
            .unwrap();
        assert_eq!(
            progress.phase(),
            &ItemPhase::Done {
                completion: Completion::Merged {
                    pr: pr.clone(),
                    at: when(10),
                    merged_head: None,
                    merge_commit: None
                }
            }
        );
    }
}

#[test]
fn a_pending_item_can_complete_with_a_named_merged_pr_without_starting_work() {
    let pr = PullRequest {
        number: PrNumber::new(NonZeroU32::new(7).unwrap()),
        branch: "agents/codex-1/item-1-1".parse().unwrap(),
        opened_at: when(1),
    };
    let mut progress = ItemProgress::new(item(), ItemMark::Open);
    CheckedMut::new(&mut progress)
        .complete_unstarted_with_pr(&pr, when(5))
        .unwrap();
    assert_eq!(
        progress.phase(),
        &ItemPhase::Done {
            completion: Completion::Merged {
                pr,
                at: when(5),
                merged_head: None,
                merge_commit: None
            },
        }
    );
    let text = serde_json::to_string(&progress).unwrap();
    let restored: ItemProgress = serde_json::from_str(&text).unwrap();
    assert_eq!(restored, progress);
}

#[test]
fn completing_an_unstarted_item_refuses_to_overwrite_working_or_finished_items() {
    let pr = PullRequest {
        number: PrNumber::new(NonZeroU32::new(7).unwrap()),
        branch: "agents/codex-1/item-1-1".parse().unwrap(),
        opened_at: when(1),
    };
    for mut progress in [working(), ItemProgress::new(item(), ItemMark::Done)] {
        let before = progress.clone();
        let err = CheckedMut::new(&mut progress)
            .complete_unstarted_with_pr(&pr, when(5))
            .unwrap_err();
        assert_eq!(
            err,
            AdvanceError::Transition(InvalidAdvance {
                item: item(),
                from: before.phase().kind(),
                to: PhaseKind::Done,
            })
        );
        assert_eq!(progress, before);
    }
}
