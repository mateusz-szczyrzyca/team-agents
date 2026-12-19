//! Security checker membership stays separate from a pass's reviewers.

use super::super::ReviewerProblem;
use crate::kinds::Role;
use crate::state::fixtures::{inv, member, normal, task, team};

#[test]
fn a_security_checker_has_its_role_and_can_be_found_by_task() {
    let mut team = team(1);
    assert_eq!(team.add_security_checker(member(8, inv("inv-security"))), Ok(()));
    assert_eq!(team.reviewers().len(), 1);
    assert_eq!(team.reviewers()[0].role(), Some(Role::Security));
    assert_eq!(
        team.find(&task(8)).map(|(role, member)| (role, member.agent().name())),
        Some((Role::Security, "inv-security"))
    );
    assert_eq!(team.find_mut(&task(8)).map(|(role, _)| role), Some(Role::Security));
    let wire = serde_json::to_value(&team).unwrap();
    assert_eq!(serde_json::from_value::<crate::state::Team>(wire).unwrap(), team);
}

#[test]
fn a_security_checker_must_be_an_outside_investigator_with_a_unique_task_and_name() {
    for (checker, problem) in [
        (
            member(8, normal("codex-2")),
            ReviewerProblem::NotInvestigator {
                agent: normal("codex-2"),
            },
        ),
        (
            member(8, inv("inv-opus")),
            ReviewerProblem::InCrew { agent: inv("inv-opus") },
        ),
        (
            member(2, inv("inv-security")),
            ReviewerProblem::DuplicateTask { task: task(2) },
        ),
    ] {
        let mut team = team(1);
        let before = team.clone();
        assert_eq!(team.add_security_checker(checker), Err(problem));
        assert_eq!(team, before);
    }
    let mut team = team(1);
    team.add_security_checker(member(8, inv("inv-security"))).unwrap();
    let before = team.clone();
    assert_eq!(
        team.add_security_checker(member(9, inv("inv-security"))),
        Err(ReviewerProblem::DuplicateName {
            agent: inv("inv-security")
        })
    );
    assert_eq!(team, before);
}

#[test]
fn a_security_checker_is_not_counted_as_a_reviewer() {
    use crate::decide::round::{RoundAction, RoundEvent, RoundPolicy, RoundState};
    use crate::state::MergeMode;
    use crate::state::fixtures::{at, drive, item, pr, review};
    use crate::state::{ItemPhase, PhaseKind, ReviewOutcome};
    use crate::status::ReviewVerdict;

    let mut team = team(1);
    team.add_reviewer(member(21, inv("inv-codex"))).unwrap();
    team.add_reviewer(member(22, inv("inv-gemini"))).unwrap();
    drive(&mut team, "1.2", PhaseKind::InReview);
    {
        let mut progress = team.item_mut(item("1.2")).unwrap();
        progress
            .ask_reviews(vec![
                review("inv-codex", 21, ReviewOutcome::Pending),
                review("inv-gemini", 22, ReviewOutcome::Pending),
            ])
            .unwrap();
        progress
            .submit_review(&task(21), ReviewVerdict::Approve, at(40))
            .unwrap();
        progress
            .submit_review(&task(22), ReviewVerdict::Approve, at(40))
            .unwrap();
    }
    let before = team.item(item("1.2")).unwrap().clone();
    assert_eq!(team.add_security_checker(member(8, inv("inv-security"))), Ok(()));
    assert_eq!(
        team.reviewers()
            .iter()
            .map(|member| (member.task(), member.role()))
            .collect::<Vec<_>>(),
        vec![(&task(21), None), (&task(22), None), (&task(8), Some(Role::Security))]
    );
    let after = team.item(item("1.2")).unwrap();
    assert_eq!(after, &before);
    let ItemPhase::InReview { reviews, .. } = after.phase() else {
        panic!("review pass")
    };
    assert_eq!(reviews.len(), 2);
    let mut round = RoundState::InReview {
        pr: pr(7).number,
        passes: 0,
        approvals: Vec::new(),
        changes: Vec::new(),
    };
    let policy = RoundPolicy {
        merge: MergeMode::Autopilot,
        fix_passes: 3,
    };
    for (index, review) in reviews.iter().enumerate() {
        let result = round
            .transition(
                &RoundEvent::ReviewSubmitted {
                    reviewer: review.reviewer.clone(),
                    verdict: ReviewVerdict::Approve,
                },
                policy,
            )
            .unwrap();
        if index == 1 {
            assert_eq!(result.action, RoundAction::Merge);
        }
        round = result.state;
    }
    assert_eq!(round, RoundState::Approved { pr: pr(7).number });
}

#[test]
fn a_security_checker_and_reviewer_can_share_a_name_in_either_order() {
    for security_first in [false, true] {
        let mut team = team(1);
        if security_first {
            assert_eq!(team.add_security_checker(member(8, inv("inv-shared"))), Ok(()));
            assert_eq!(team.add_reviewer(member(9, inv("inv-shared"))), Ok(()));
        } else {
            assert_eq!(team.add_reviewer(member(8, inv("inv-shared"))), Ok(()));
            assert_eq!(team.add_security_checker(member(9, inv("inv-shared"))), Ok(()));
        }
        assert_eq!(team.reviewers().len(), 2);
        let wire = serde_json::to_value(&team).unwrap();
        assert_eq!(serde_json::from_value::<crate::state::Team>(wire).unwrap(), team);
    }
}

#[test]
fn sharing_a_security_name_does_not_allow_duplicate_ordinary_reviewers() {
    let mut team = team(1);
    team.add_reviewer(member(8, inv("inv-shared"))).unwrap();
    let before = team.clone();
    assert_eq!(
        team.add_reviewer(member(9, inv("inv-shared")).with_role(Role::Reviewer)),
        Err(ReviewerProblem::DuplicateName {
            agent: inv("inv-shared")
        })
    );
    assert_eq!(team, before);
}
