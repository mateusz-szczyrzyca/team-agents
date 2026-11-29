//! Reopening preserves stopped work and refuses completed or superseded rounds atomically.

use super::*;
use crate::state::fixtures::{at, drive, pr, round_id, team};

/// Two items, one in review and one in progress.
fn working() -> Team {
    working_at(PhaseKind::InProgress)
}

/// Construct the working item directly in the requested phase.
fn working_at(phase: PhaseKind) -> Team {
    let mut team = team(1);
    team.open_round(round_id(1), Some("1.2".parse().unwrap()), at(1))
        .unwrap();
    drive(&mut team, "1.2", PhaseKind::InReview);
    team.open_round(round_id(2), Some("2.1".parse().unwrap()), at(2))
        .unwrap();
    drive(&mut team, "2.1", phase);
    team
}

/// A working item whose round was abandoned by a stop.
fn stopped() -> Team {
    let mut team = working();
    team.close_round(&round_id(2), at(30), RoundEnd::Abandoned).unwrap();
    team
}

#[test]
fn an_abandoned_round_of_an_item_in_progress_is_reopened() {
    let mut team = stopped();
    let before = team.round(&round_id(2)).unwrap().clone();
    let progress = team.item("2.1".parse().unwrap()).unwrap().clone();
    assert_eq!(team.reopen_round(&round_id(2), at(40)), Ok(()));
    let reopened = team.round(&round_id(2)).unwrap();
    assert!(reopened.is_open());
    assert_eq!(reopened.id(), before.id());
    assert_eq!(reopened.opened_at(), before.opened_at());
    assert_eq!(reopened.item(), before.item());
    assert_eq!(team.item("2.1".parse().unwrap()), Some(&progress));
    assert_eq!(team.rounds().len(), 2);
    assert_eq!(
        serde_json::from_str::<Team>(&serde_json::to_string(&team).unwrap()).unwrap(),
        team
    );
}

#[test]
fn a_round_closed_by_a_delivery_is_not_reopened() {
    let mut team = working();
    team.deliver_round(&round_id(2), pr(7).number).unwrap();
    team.end_delivery(&round_id(2), at(40)).unwrap();
    let before = team.clone();
    assert_eq!(
        team.reopen_round(&round_id(2), at(50)),
        Err(ReopenRoundError::DeliveryClosed { round: round_id(2) })
    );
    assert_eq!(team, before);
}

#[test]
fn a_merged_round_is_not_reopened() {
    let mut team = working_at(PhaseKind::Done);
    team.close_round(&round_id(2), at(60), RoundEnd::Merged).unwrap();
    let before = team.clone();
    assert_eq!(
        team.reopen_round(&round_id(2), at(70)),
        Err(ReopenRoundError::NotAbandoned { round: round_id(2) })
    );
    assert_eq!(team, before);
}

#[test]
fn an_older_round_of_the_item_is_not_reopened() {
    let mut team = stopped();
    team.rounds
        .push(Round::opened(round_id(3), Some("2.1".parse().unwrap()), at(40)));
    let before = team.clone();
    assert_eq!(
        team.reopen_round(&round_id(2), at(50)),
        Err(ReopenRoundError::NotLatest { round: round_id(2) })
    );
    assert_eq!(team, before);
}

#[test]
fn a_round_of_a_done_item_is_not_reopened() {
    let mut team = working_at(PhaseKind::Done);
    team.close_round(&round_id(2), at(60), RoundEnd::Abandoned).unwrap();
    let before = team.clone();
    assert_eq!(
        team.reopen_round(&round_id(2), at(70)),
        Err(ReopenRoundError::NotWorking { round: round_id(2) })
    );
    assert_eq!(team, before);
}

#[test]
fn reopening_refuses_missing_open_pending_and_early_rounds_without_mutation() {
    let mut team = stopped();
    for (id, at, expected) in [
        (
            round_id(9),
            at(40),
            ReopenRoundError::NoSuchRound { round: round_id(9) },
        ),
        (
            round_id(1),
            at(40),
            ReopenRoundError::NotAbandoned { round: round_id(1) },
        ),
        (
            round_id(2),
            at(0),
            ReopenRoundError::BeforeOpening(ClosedBeforeOpened {
                round: round_id(2),
                opened_at: at(2),
                at: at(0),
            }),
        ),
    ] {
        let before = team.clone();
        assert_eq!(team.reopen_round(&id, at), Err(expected));
        assert_eq!(team, before);
    }
    team.item_mut("2.1".parse().unwrap())
        .unwrap()
        .advance(ItemPhase::Pending)
        .unwrap();
    let before = team.clone();
    assert_eq!(
        team.reopen_round(&round_id(2), at(40)),
        Err(ReopenRoundError::NotWorking { round: round_id(2) })
    );
    assert_eq!(team, before);
}

#[test]
fn reopening_preserves_review_and_approval_and_refuses_a_second_reopening() {
    for phase in [PhaseKind::InProgress, PhaseKind::InReview, PhaseKind::Approved] {
        let mut team = working_at(phase);
        team.close_round(&round_id(2), at(60), RoundEnd::Abandoned).unwrap();
        let progress = team.item("2.1".parse().unwrap()).unwrap().clone();
        team.reopen_round(&round_id(2), at(70)).unwrap();
        assert_eq!(team.item("2.1".parse().unwrap()), Some(&progress));
        let before = team.clone();
        assert_eq!(
            team.reopen_round(&round_id(2), at(70)),
            Err(ReopenRoundError::NotAbandoned { round: round_id(2) })
        );
        assert_eq!(team, before);
    }
    let mut team = working_at(PhaseKind::Approved);
    team.close_round(&round_id(2), at(60), RoundEnd::Approved).unwrap();
    let before = team.clone();
    assert_eq!(
        team.reopen_round(&round_id(2), at(70)),
        Err(ReopenRoundError::NotAbandoned { round: round_id(2) })
    );
    assert_eq!(team, before);
}

#[test]
fn reopenable_selection_agrees_with_reopening_and_excludes_completed_deliveries() {
    let mut team = stopped();
    assert_eq!(
        team.reopenable_rounds().map(Round::id).collect::<Vec<_>>(),
        vec![&round_id(2)]
    );
    team.reopen_round(&round_id(2), at(40)).unwrap();
    assert_eq!(team.reopenable_rounds().count(), 0);
    team.deliver_round(&round_id(2), pr(7).number).unwrap();
    team.end_delivery(&round_id(2), at(60)).unwrap();
    assert_eq!(team.reopenable_rounds().count(), 0);
}

/// The item named `s`.
fn item(s: &str) -> ItemId {
    s.parse().unwrap()
}

#[test]
fn a_resume_reopens_the_items_in_review_or_approved_and_its_own_work() {
    let team = working_at(PhaseKind::Approved);
    assert_eq!(team.resume_scope("codex-1"), vec![item("1.2"), item("2.1")]);
}

#[test]
fn a_resume_does_not_reopen_the_work_of_another_stopped_agent() {
    let team = working_at(PhaseKind::InProgress);
    assert_eq!(team.resume_scope("codex-2"), vec![item("1.2")]);
}

#[test]
fn reopen_eligible_reopens_only_the_rounds_of_the_listed_items() {
    let mut team = working();
    team.close_round(&round_id(1), at(31), RoundEnd::Abandoned).unwrap();
    team.close_round(&round_id(2), at(30), RoundEnd::Abandoned).unwrap();
    assert_eq!(team.reopen_eligible(&[item("2.1")], at(40)).unwrap(), vec![round_id(2)]);
    assert!(team.round(&round_id(2)).unwrap().is_open());
    assert!(!team.round(&round_id(1)).unwrap().is_open());
}

#[test]
fn reopen_eligible_refuses_all_rounds_when_one_cannot_reopen_in_time() {
    let mut team = working();
    team.close_round(&round_id(1), at(31), RoundEnd::Abandoned).unwrap();
    team.close_round(&round_id(2), at(30), RoundEnd::Abandoned).unwrap();
    let before = team.clone();
    let err = team
        .reopen_eligible(&[item("1.2"), item("2.1")], at(1))
        .expect_err("round 2 opened at 2 cannot reopen at 1, though round 1 could");
    assert!(matches!(err, ReopenRoundError::BeforeOpening(_)));
    assert_eq!(team, before);
}
