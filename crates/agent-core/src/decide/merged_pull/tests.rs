use super::*;
use crate::ids::{AgentName, BranchName};
use crate::state::{Completion, ItemPhase, PrNumber, PullRequest, Timestamp};
use std::num::NonZeroU32;

fn sample_pr() -> PullRequest {
    PullRequest {
        number: PrNumber::new(NonZeroU32::new(42).unwrap()),
        branch: "feature".parse::<BranchName>().expect("valid branch"),
        opened_at: "2026-11-28T00:00:00Z".parse::<Timestamp>().expect("valid timestamp"),
    }
}

#[test]
fn merged_step_table() {
    struct Case {
        name: &'static str,
        phase: ItemPhase,
        seen: PullSeen,
        expected: MergedStep,
    }

    let cases = [
        Case {
            name: "InReview + Merged -> Complete",
            phase: ItemPhase::InReview {
                pr: sample_pr(),
                reviews: Vec::new(),
            },
            seen: PullSeen::Merged,
            expected: MergedStep::Complete,
        },
        Case {
            name: "Fixing + Merged -> Complete",
            phase: ItemPhase::Fixing {
                assignee: "agent-1".parse::<AgentName>().expect("valid agent"),
                branch: "feature".parse::<BranchName>().expect("valid branch"),
                pr: sample_pr(),
            },
            seen: PullSeen::Merged,
            expected: MergedStep::Complete,
        },
        Case {
            name: "Approved + Merged -> Leave",
            phase: ItemPhase::Approved {
                pr: sample_pr(),
                reviews: Vec::new(),
            },
            seen: PullSeen::Merged,
            expected: MergedStep::Leave,
        },
        Case {
            name: "InReview + Open -> Leave",
            phase: ItemPhase::InReview {
                pr: sample_pr(),
                reviews: Vec::new(),
            },
            seen: PullSeen::Open,
            expected: MergedStep::Leave,
        },
        Case {
            name: "Fixing + Closed -> Leave",
            phase: ItemPhase::Fixing {
                assignee: "agent-1".parse::<AgentName>().expect("valid agent"),
                branch: "feature".parse::<BranchName>().expect("valid branch"),
                pr: sample_pr(),
            },
            seen: PullSeen::Closed,
            expected: MergedStep::Leave,
        },
        Case {
            name: "Done + Merged -> Leave",
            phase: ItemPhase::Done {
                completion: Completion::Merged {
                    pr: sample_pr(),
                    at: "2026-11-28T01:00:00Z".parse::<Timestamp>().expect("valid timestamp"),
                    merged_head: None,
                    merge_commit: None,
                },
            },
            seen: PullSeen::Merged,
            expected: MergedStep::Leave,
        },
    ];

    for case in cases {
        assert_eq!(
            merged_step(&case.phase, case.seen),
            case.expected,
            "case failed: {}",
            case.name
        );
    }
}
