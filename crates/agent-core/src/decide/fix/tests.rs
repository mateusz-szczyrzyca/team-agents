use super::*;

#[test]
fn completed_fix_passes_require_commits_only_for_claimed_or_missing_fixes() {
    let cases = [
        (Progress::Committed, Budget::Available, Step::Verify),
        (Progress::Committed, Budget::Exhausted, Step::Verify),
        (Progress::Gating, Budget::Available, Step::WaitGate),
        (Progress::Gating, Budget::Exhausted, Step::WaitGate),
        (Progress::Unchanged(Answers::Accounted), Budget::Available, Step::Verify),
        (Progress::Unchanged(Answers::Accounted), Budget::Exhausted, Step::Verify),
        (
            Progress::Unchanged(Answers::Fixed),
            Budget::Available,
            Step::Correct(Hold::NoCommit),
        ),
        (
            Progress::Unchanged(Answers::Missing),
            Budget::Available,
            Step::Correct(Hold::NoCommit),
        ),
        (
            Progress::Unchanged(Answers::Fixed),
            Budget::Exhausted,
            Step::AskHuman(Hold::NoCommit),
        ),
        (
            Progress::Unchanged(Answers::Missing),
            Budget::Exhausted,
            Step::AskHuman(Hold::NoCommit),
        ),
        (Progress::StaleGate, Budget::Available, Step::Correct(Hold::StaleGate)),
        (Progress::StaleGate, Budget::Exhausted, Step::AskHuman(Hold::StaleGate)),
    ];
    for (progress, budget, expected) in cases {
        assert_eq!(fix_step(progress, budget), expected, "{progress:?}, {budget:?}");
    }
}

#[test]
fn described_on_an_unchanged_tip_verifies() {
    for budget in [Budget::Available, Budget::Exhausted] {
        assert_eq!(
            fix_step(Progress::Unchanged(Answers::Described), budget),
            Step::Verify,
            "{budget:?}"
        );
    }
}

fn time(text: &str) -> crate::state::Timestamp {
    text.parse().unwrap()
}

// Rule: a response is judged only when it was given in a run that started at or after the verdict: never a message that
// was given before the review, and never a run that merely ended after it.
#[test]
fn a_lead_run_is_judged_only_when_it_started_after_the_verdict() {
    let verdict = Some(time("2026-11-22T01:00:00Z"));
    let run = |started: &str, _ended: &str| Some(LeadRun::started_at(time(started)));
    let cases = [
        (None, verdict, Response::None, "no completed run"),
        (
            run("2026-11-22T00:10:00Z", "2026-11-22T00:50:00Z"),
            verdict,
            Response::BeforeVerdict,
            "a message given before the verdict",
        ),
        (
            run("2026-11-22T00:50:00Z", "2026-11-22T01:00:01Z"),
            verdict,
            Response::BeforeVerdict,
            "a run that started before the verdict and ended after it",
        ),
        (
            run("2026-11-22T01:00:00Z", "2026-11-22T01:20:00Z"),
            verdict,
            Response::AfterVerdict,
            "a run that started at the verdict",
        ),
        (
            run("2026-11-22T01:05:00Z", "2026-11-22T01:20:00Z"),
            verdict,
            Response::AfterVerdict,
            "a run after the verdict",
        ),
        (
            run("2026-11-22T01:05:00Z", "2026-11-22T01:20:00Z"),
            None,
            Response::AfterVerdict,
            "a pass that was never asked for has no verdict to come after",
        ),
    ];

    for (lead, verdict_at, want, name) in cases {
        assert_eq!(response_of(lead, verdict_at), want, "{name}");
    }
}

/// Item, holder, pull request and request time for one selection case.
type FixRequest<'a> = (&'a str, &'a str, u32, u32);

/// Requests and the expected selected item.
type FixCase<'a> = (&'a [FixRequest<'a>], Option<&'a str>);

/// A team with the supplied fix requests; direct item transitions keep the selection fixture independent of scheduling.
fn fixing_team(requests: &[FixRequest<'_>]) -> crate::state::Team {
    use crate::state::fixtures::{agent, at, item, pr, review, team};
    use crate::state::{ItemPhase, ReviewOutcome};
    let mut team = team(30);
    for &(id, holder, number, requested) in requests {
        let pull = pr(number);
        let mut progress = team.item_mut(item(id)).unwrap();
        progress
            .advance(ItemPhase::InProgress {
                assignee: agent(holder),
                branch: pull.branch.clone(),
            })
            .unwrap();
        let mut asked = review(
            "inv-opus",
            4,
            ReviewOutcome::Submitted {
                verdict: crate::status::ReviewVerdict::RequestChanges,
                at: at(requested + 1),
            },
        );
        asked.requested_at = at(requested);
        progress
            .advance(ItemPhase::InReview {
                pr: pull.clone(),
                reviews: vec![asked],
            })
            .unwrap();
        progress
            .advance(ItemPhase::Fixing {
                assignee: agent(holder),
                branch: pull.branch.clone(),
                pr: pull,
            })
            .unwrap();
    }
    team
}

#[test]
fn current_fix_picks_the_oldest_request_then_the_lower_pr() {
    let cases: &[FixCase<'_>] = &[
        (&[], None),
        (&[("1.2", "codex-1", 7, 20)], Some("1.2")),
        (&[("1.2", "codex-1", 7, 30), ("2.1", "codex-1", 9, 20)], Some("2.1")),
        (&[("1.2", "codex-1", 9, 20), ("2.1", "codex-1", 7, 20)], Some("2.1")),
        (&[("1.2", "worker-1", 1, 10), ("2.1", "codex-1", 9, 20)], Some("2.1")),
    ];
    for &(requests, expected) in cases {
        let team = fixing_team(requests);
        assert_eq!(
            current_fix(&team, "codex-1"),
            expected.map(|id| id.parse().unwrap()),
            "{requests:?}"
        );
    }
}

#[test]
fn current_fix_uses_base_gate_request_time_instead_of_the_original_approval() {
    use crate::state::fixtures::{agent, at, item, pr, review};
    use crate::state::{GateOutcome, GateResult, ItemPhase, ReviewOutcome};
    let mut team = fixing_team(&[("2.1", "codex-1", 9, 20)]);
    let pull = pr(7);
    let mut approval = review(
        "inv-opus",
        4,
        ReviewOutcome::Submitted {
            verdict: crate::status::ReviewVerdict::Approve,
            at: at(11),
        },
    );
    approval.requested_at = at(10);
    let mut progress = team.item_mut(item("1.2")).unwrap();
    progress
        .advance(ItemPhase::InProgress {
            assignee: agent("codex-1"),
            branch: pull.branch.clone(),
        })
        .unwrap();
    progress
        .advance(ItemPhase::InReview {
            pr: pull.clone(),
            reviews: vec![approval.clone()],
        })
        .unwrap();
    progress
        .advance(ItemPhase::Approved {
            pr: pull,
            reviews: vec![approval],
        })
        .unwrap();
    let result = progress.start_base_gate_fix(
        agent("codex-1"),
        "main".parse().unwrap(),
        GateResult {
            head: "a".repeat(40).parse().unwrap(),
            finished_at: at(29),
            outcome: GateOutcome::TimedOut,
            log: "/tmp/example-gate.log".parse().unwrap(),
            check: None,
        },
        at(30),
    );
    assert!(matches!(result, Ok(())), "approved gate fix: {result:?}");
    assert_eq!(current_fix(&team, "codex-1"), Some(item("2.1")));
}
