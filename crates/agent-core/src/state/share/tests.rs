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
fn a_team_with_shares_round_trips() {
    let mut team = team_with(
        "    Share: one\n    Share: two\n    Share: three\n    Share: four\n    Share: five\n    Share: six\n",
    );
    team.open_shares(item(), at(1)).unwrap();
    give(&mut team, share(2), at(2)).unwrap();
    give(&mut team, share(3), at(2)).unwrap();
    remind(&mut team, share(3), at(3)).unwrap();
    give(&mut team, share(4), at(2)).unwrap();
    answer(&mut team, share(4), at(3)).unwrap();
    give_back(&mut team, share(5), at(2)).unwrap();
    drop_it(&mut team, share(6), at(2)).unwrap();
    assert_eq!(team.shares().len(), 6);

    let json = serde_json::to_string(&team).unwrap();
    for name in ["waiting", "given", "answered", "returned", "dropped"] {
        assert!(json.contains(&format!("\"state\":\"{name}\"")), "{name} in {json}");
    }
    assert!(json.contains("\"reminded\":true"));
    let back: Team = serde_json::from_str(&json).unwrap();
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
        let actual = ops.map(|op| {
            let mut team = team_in(start);
            match op(&mut team, share(1), at(3)) {
                Ok(()) => true,
                Err(ShareError::Transition { from, .. }) if from == start.kind() => false,
                other => panic!("from {start:?}: {other:?}"),
            }
        });
        assert_eq!(actual, expected, "from {start:?}");
    }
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
