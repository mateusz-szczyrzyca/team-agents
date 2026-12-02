//! The shares of a team: the state file, the round trip and the table of transitions.

use super::*;
use crate::ids::ItemId;
use crate::state::fixtures::{agent, at, repo, task, team, team_id};
use crate::state::{MergeMode, State, TaskListText, Team};

/// A team whose only item, `1.1`, has the share lines `lines`.
fn team_with(lines: &str) -> Team {
    let list = TaskListText::new(format!("1. F\n[ ] 1.1 T\n{lines}")).unwrap();
    Team::new(
        team_id(1),
        repo(),
        at(0),
        MergeMode::Autopilot,
        list,
        team(1).crew().clone(),
    )
}

/// The item `1.1` of the teams of [`team_with`].
fn item() -> ItemId {
    "1.1".parse().unwrap()
}

/// The share `1.1#n`.
fn share(n: u16) -> ShareId {
    format!("1.1#{n}").parse().unwrap()
}

/// The states a share can be in, to start a table row from.
#[derive(Debug, Clone, Copy)]
enum Start {
    /// Opened and not given.
    Waiting,
    /// Given and not reminded.
    GivenOpen,
    /// Given and reminded once.
    GivenReminded,
    /// Answered.
    Answered,
    /// Returned to the holder.
    Returned,
    /// Dropped.
    Dropped,
}

impl Start {
    /// The kind of the state a row starts from.
    const fn kind(self) -> ShareKind {
        match self {
            Self::Waiting => ShareKind::Waiting,
            Self::GivenOpen | Self::GivenReminded => ShareKind::Given,
            Self::Answered => ShareKind::Answered,
            Self::Returned => ShareKind::Returned,
            Self::Dropped => ShareKind::Dropped,
        }
    }
}

/// A transition method of a team, applied to share `1.1#1`, at `now`.
type Op = fn(&mut Team, ShareId, Timestamp) -> Result<(), ShareError>;

/// Gives the share to `codex-1` in task 2.
fn give(team: &mut Team, id: ShareId, now: Timestamp) -> Result<(), ShareError> {
    team.give_share(id, agent("codex-1"), task(2), now)
}

/// Marks the share as reminded.
fn remind(team: &mut Team, id: ShareId, _now: Timestamp) -> Result<(), ShareError> {
    team.remind_share(id)
}

/// Records the answer of `codex-1`.
fn answer(team: &mut Team, id: ShareId, now: Timestamp) -> Result<(), ShareError> {
    team.answer_share(id, agent("codex-1"), now)
}

/// Returns the share to the holder, because no member was free.
fn give_back(team: &mut Team, id: ShareId, now: Timestamp) -> Result<(), ShareError> {
    team.return_share(id, ReturnReason::NoFreeMember, now)
}

/// Puts the given share back to waiting.
fn requeue(team: &mut Team, id: ShareId, now: Timestamp) -> Result<(), ShareError> {
    team.requeue_share(id, now)
}

/// Drops the share.
fn drop_it(team: &mut Team, id: ShareId, now: Timestamp) -> Result<(), ShareError> {
    team.drop_share(id, now)
}

/// A team whose share `1.1#1` is in `start`.
fn team_in(start: Start) -> Team {
    let mut team = team_with("    Share: one\n");
    team.open_shares(item(), at(1)).unwrap();
    let id = share(1);
    match start {
        Start::Waiting => {}
        Start::GivenOpen => give(&mut team, id, at(2)).unwrap(),
        Start::GivenReminded => {
            give(&mut team, id, at(2)).unwrap();
            remind(&mut team, id, at(2)).unwrap();
        }
        Start::Answered => {
            give(&mut team, id, at(2)).unwrap();
            answer(&mut team, id, at(2)).unwrap();
        }
        Start::Returned => give_back(&mut team, id, at(2)).unwrap(),
        Start::Dropped => drop_it(&mut team, id, at(2)).unwrap(),
    }
    team
}

#[test]
fn a_state_from_before_shares_loads_with_none() {
    let old = include_str!("../../../tests/fixtures/state-before-shares.json");
    let state = State::from_json(old).unwrap();
    assert_eq!(state.teams()[0].shares(), &[] as &[ShareRecord]);
}

#[test]
fn a_state_with_shares_from_before_the_owed_answers_loads_without_them() {
    let old = include_str!("../../../tests/fixtures/state-shares-before-owed-answers.json");
    let state = State::from_json(old).unwrap();
    let team = &state.teams()[0];
    assert_eq!(team.shares().len(), 2, "both records of item 1.2 are read");
    assert!(matches!(team.shares()[0].state, ShareState::Waiting { .. }));
    assert!(matches!(
        team.shares()[1].state,
        ShareState::Returned {
            why: ReturnReason::NoFreeMember,
            ..
        }
    ));
    assert!(
        team.owed_share_answers().is_empty(),
        "a state from before the owed answers owes none"
    );
}

#[test]
fn a_team_with_shares_round_trips() {
    let mut team = team_with(
        "    Share: one\n    Share: two\n    Share: three\n    Share: four\n    Share: five\n    Share: six\n    Share: seven\n    Share: eight\n    Share: nine\n",
    );
    team.open_shares(item(), at(1)).unwrap();
    team.give_share(share(2), agent("agent-2"), task(2), at(2)).unwrap();
    team.give_share(share(3), agent("agent-3"), task(3), at(3)).unwrap();
    team.remind_share(share(3)).unwrap();
    team.give_share(share(4), agent("agent-4"), task(4), at(4)).unwrap();
    team.answer_share(share(4), agent("agent-4"), at(5)).unwrap();
    team.return_share(share(5), ReturnReason::NoFreeMember, at(6)).unwrap();
    team.give_share(share(6), agent("agent-6"), task(6), at(6)).unwrap();
    team.return_share(share(6), ReturnReason::NotAnswered, at(7)).unwrap();
    team.give_share(share(7), agent("agent-7"), task(7), at(7)).unwrap();
    team.return_share(share(7), ReturnReason::MemberGone, at(8)).unwrap();
    team.give_share(share(8), agent("agent-8"), task(8), at(8)).unwrap();
    team.requeue_share(share(8), at(9)).unwrap();
    team.drop_share(share(9), at(10)).unwrap();

    let expected = vec![
        ShareRecord::new(share(1), ShareState::Waiting { since: at(1) }),
        ShareRecord::new(
            share(2),
            ShareState::Given {
                to: agent("agent-2"),
                task: task(2),
                at: at(2),
                reminded: false,
            },
        ),
        ShareRecord::new(
            share(3),
            ShareState::Given {
                to: agent("agent-3"),
                task: task(3),
                at: at(3),
                reminded: true,
            },
        ),
        ShareRecord::new(
            share(4),
            ShareState::Answered {
                by: agent("agent-4"),
                at: at(5),
            },
        ),
        ShareRecord::new(
            share(5),
            ShareState::Returned {
                at: at(6),
                why: ReturnReason::NoFreeMember,
            },
        ),
        ShareRecord::new(
            share(6),
            ShareState::Returned {
                at: at(7),
                why: ReturnReason::NotAnswered,
            },
        ),
        ShareRecord::new(
            share(7),
            ShareState::Returned {
                at: at(8),
                why: ReturnReason::MemberGone,
            },
        ),
        ShareRecord::new(share(8), ShareState::Waiting { since: at(9) }),
        ShareRecord::new(share(9), ShareState::Dropped { at: at(10) }),
    ];
    assert_eq!(team.shares(), &expected[..]);

    let json = serde_json::to_string(&team).unwrap();
    for name in ["waiting", "given", "answered", "returned", "dropped"] {
        assert!(json.contains(&format!("\"state\":\"{name}\"")), "{name} in {json}");
    }
    for reason in ["no_free_member", "not_answered", "member_gone"] {
        assert!(json.contains(&format!("\"why\":\"{reason}\"")), "{reason} in {json}");
    }
    assert!(json.contains("\"reminded\":true"));
    assert!(json.contains("\"reminded\":false"));
    let back: Team = serde_json::from_str(&json).unwrap();
    assert_eq!(back.shares(), &expected[..]);
    assert_eq!(back, team);
}

#[test]
fn the_table_of_share_transitions_is_as_documented() {
    let ops: [Op; 6] = [give, remind, answer, give_back, requeue, drop_it];
    // One row for each state a share can start from; the columns are give, remind, answer, return, requeue and drop.
    let table = [
        (Start::Waiting, [true, false, false, true, false, true]),
        (Start::GivenOpen, [false, true, true, true, true, false]),
        (Start::GivenReminded, [false, false, true, true, true, false]),
        (Start::Answered, [false; 6]),
        (Start::Returned, [false; 6]),
        (Start::Dropped, [false; 6]),
    ];
    for (start, expected) in table {
        for (i, &allowed) in expected.iter().enumerate() {
            let mut team = team_in(start);
            let before = team.shares()[0].clone();
            let op = ops[i];
            let res = op(&mut team, share(1), at(3));
            if allowed {
                assert!(res.is_ok(), "from {start:?} op {i} expected Ok, got {res:?}");
                let expected_state = match i {
                    0 => ShareState::Given {
                        to: agent("codex-1"),
                        task: task(2),
                        at: at(3),
                        reminded: false,
                    },
                    1 => ShareState::Given {
                        to: agent("codex-1"),
                        task: task(2),
                        at: at(2),
                        reminded: true,
                    },
                    2 => ShareState::Answered {
                        by: agent("codex-1"),
                        at: at(3),
                    },
                    3 => ShareState::Returned {
                        at: at(3),
                        why: ReturnReason::NoFreeMember,
                    },
                    4 => ShareState::Waiting { since: at(3) },
                    _ => ShareState::Dropped { at: at(3) },
                };
                assert_eq!(
                    team.shares()[0].state(),
                    &expected_state,
                    "from {start:?} op {i} state mismatch"
                );
            } else {
                assert_eq!(
                    res,
                    Err(ShareError::Transition {
                        id: share(1),
                        from: start.kind(),
                    }),
                    "from {start:?} op {i}"
                );
                assert_eq!(
                    team.shares()[0],
                    before,
                    "refused op {i} from {start:?} mutated the share"
                );
            }
        }
    }
}

#[test]
fn each_allowed_transition_pins_its_produced_state_and_fields() {
    // 1. give_share from Waiting pins to, task, at, reminded=false
    let mut team = team_with("    Share: one\n");
    team.open_shares(item(), at(10)).unwrap();
    team.give_share(share(1), agent("gemini-2"), task(42), at(20)).unwrap();
    assert_eq!(
        team.shares()[0].state(),
        &ShareState::Given {
            to: agent("gemini-2"),
            task: task(42),
            at: at(20),
            reminded: false,
        }
    );

    // 2. remind_share from Given pins original to, task, at and sets reminded=true
    team.remind_share(share(1)).unwrap();
    assert_eq!(
        team.shares()[0].state(),
        &ShareState::Given {
            to: agent("gemini-2"),
            task: task(42),
            at: at(20),
            reminded: true,
        }
    );

    // 3. answer_share from Given pins by and at
    team.answer_share(share(1), agent("haiku-9"), at(30)).unwrap();
    assert_eq!(
        team.shares()[0].state(),
        &ShareState::Answered {
            by: agent("haiku-9"),
            at: at(30),
        }
    );

    // 4. return_share pins why (all 3 variants) and at
    // a) ReturnReason::NoFreeMember from Waiting
    let mut team_a = team_with("    Share: one\n");
    team_a.open_shares(item(), at(5)).unwrap();
    team_a
        .return_share(share(1), ReturnReason::NoFreeMember, at(15))
        .unwrap();
    assert_eq!(
        team_a.shares()[0].state(),
        &ShareState::Returned {
            at: at(15),
            why: ReturnReason::NoFreeMember,
        }
    );

    // b) ReturnReason::NotAnswered from Given
    let mut team_b = team_with("    Share: one\n");
    team_b.open_shares(item(), at(5)).unwrap();
    team_b.give_share(share(1), agent("agent-b"), task(11), at(10)).unwrap();
    team_b
        .return_share(share(1), ReturnReason::NotAnswered, at(25))
        .unwrap();
    assert_eq!(
        team_b.shares()[0].state(),
        &ShareState::Returned {
            at: at(25),
            why: ReturnReason::NotAnswered,
        }
    );

    // c) ReturnReason::MemberGone from Given
    let mut team_c = team_with("    Share: one\n");
    team_c.open_shares(item(), at(5)).unwrap();
    team_c.give_share(share(1), agent("agent-c"), task(12), at(10)).unwrap();
    team_c.return_share(share(1), ReturnReason::MemberGone, at(35)).unwrap();
    assert_eq!(
        team_c.shares()[0].state(),
        &ShareState::Returned {
            at: at(35),
            why: ReturnReason::MemberGone,
        }
    );

    // 5. requeue_share from Given pins since=now
    let mut team_d = team_with("    Share: one\n");
    team_d.open_shares(item(), at(5)).unwrap();
    team_d.give_share(share(1), agent("agent-d"), task(13), at(10)).unwrap();
    team_d.requeue_share(share(1), at(40)).unwrap();
    assert_eq!(team_d.shares()[0].state(), &ShareState::Waiting { since: at(40) });

    // 6. drop_share from Waiting pins at
    let mut team_e = team_with("    Share: one\n");
    team_e.open_shares(item(), at(5)).unwrap();
    team_e.drop_share(share(1), at(50)).unwrap();
    assert_eq!(team_e.shares()[0].state(), &ShareState::Dropped { at: at(50) });
}

#[test]
fn all_share_transitions_are_accessible_through_checked_mut_team_and_state_team_mut() {
    let mut state = State::new();
    let team = team_with("    Share: one\n    Share: two\n    Share: three\n    Share: four\n");
    let tid = team.id().clone();
    state.insert_team(team).unwrap();

    let mut team_mut = state.team_mut(&tid).unwrap();
    team_mut.open_shares(item(), at(1)).unwrap();
    team_mut.give_share(share(1), agent("codex-1"), task(1), at(2)).unwrap();
    team_mut.remind_share(share(1)).unwrap();
    team_mut.requeue_share(share(1), at(3)).unwrap();
    team_mut.give_share(share(1), agent("codex-2"), task(2), at(4)).unwrap();
    team_mut.answer_share(share(1), agent("codex-2"), at(5)).unwrap();

    team_mut.give_share(share(2), agent("codex-3"), task(3), at(2)).unwrap();
    team_mut
        .return_share(share(2), ReturnReason::NotAnswered, at(6))
        .unwrap();

    team_mut.drop_share(share(3), at(2)).unwrap();
    team_mut
        .return_share(share(4), ReturnReason::NoFreeMember, at(3))
        .unwrap();

    assert_eq!(
        state.teams()[0].shares(),
        &[
            ShareRecord::new(
                share(1),
                ShareState::Answered {
                    by: agent("codex-2"),
                    at: at(5),
                },
            ),
            ShareRecord::new(
                share(2),
                ShareState::Returned {
                    at: at(6),
                    why: ReturnReason::NotAnswered,
                },
            ),
            ShareRecord::new(share(3), ShareState::Dropped { at: at(2) }),
            ShareRecord::new(
                share(4),
                ShareState::Returned {
                    at: at(3),
                    why: ReturnReason::NoFreeMember,
                },
            ),
        ]
    );
}

#[test]
fn a_share_the_team_does_not_record_is_unknown() {
    let mut team = team_with("    Share: one\n");
    assert_eq!(
        team.answer_share(share(1), agent("codex-1"), at(2)),
        Err(ShareError::Unknown { id: share(1) })
    );
}

#[test]
fn open_shares_adds_each_share_once() {
    let mut team = team_with("    Share: one\n    Share: two\n");
    team.open_shares(item(), at(1)).unwrap();
    team.open_shares(item(), at(5)).unwrap();
    let ids: Vec<ShareId> = team.shares().iter().map(ShareRecord::id).collect();
    assert_eq!(ids, [share(1), share(2)]);
    assert!(
        team.shares()
            .iter()
            .all(|record| record.state() == &ShareState::Waiting { since: at(1) })
    );
}

#[test]
fn a_missing_file_ask_is_kept_per_share_and_survives_a_save() {
    let mut team = team_with("    Share: one\n    Share: two\n");
    team.open_shares(item(), at(1)).unwrap();
    assert_eq!(team.mark_share_file_asked(share(1)), Ok(true));
    assert_eq!(team.mark_share_file_asked(share(1)), Ok(false));
    let saved: Team = serde_json::from_str(&serde_json::to_string(&team).unwrap()).unwrap();
    assert!(saved.share_file_asked(share(1)));
    assert!(!saved.share_file_asked(share(2)));
}

#[test]
fn a_file_ask_for_an_unknown_share_is_refused() {
    let mut team = team_with("    Share: one\n");
    assert_eq!(
        team.mark_share_file_asked(share(2)),
        Err(ShareError::Unknown { id: share(2) })
    );
}

#[test]
fn an_owed_answer_survives_a_save_until_it_is_settled() {
    let mut team = team_with("    Share: one\n");
    team.open_shares(item(), at(1)).unwrap();
    team.owe_share_answer(share(1), agent("claude-1"), "the answer".to_owned())
        .unwrap();
    let mut saved: Team = serde_json::from_str(&serde_json::to_string(&team).unwrap()).unwrap();
    assert_eq!(saved.owed_share_answers().len(), 1);
    assert_eq!(saved.owed_share_answers()[0].text(), "the answer");
    assert!(saved.settle_share_answer(share(1)));
    assert!(!saved.settle_share_answer(share(1)));
    let after: Team = serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
    assert_eq!(after.owed_share_answers(), &[] as &[OwedAnswer]);
}

#[test]
fn an_answer_is_owed_only_for_a_share_the_team_records() {
    let mut team = team_with("    Share: one\n");
    assert_eq!(
        team.owe_share_answer(share(1), agent("claude-1"), "text".to_owned()),
        Err(ShareError::Unknown { id: share(1) })
    );
}
