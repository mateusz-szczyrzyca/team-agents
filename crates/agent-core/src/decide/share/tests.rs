use std::num::NonZeroU32;

use super::*;
use crate::config::Minutes;
use crate::state::fixtures::{agent, at, branch, item, member, normal, pr, review, task, team_id, worker};
use crate::state::{Crew, ItemPhase, MergeMode, ReturnReason, ReviewOutcome, State, TaskListText, Team, TeamMembers};
use crate::status::ReviewVerdict;
use crate::status::TaskStatus;
use crate::task_list::ShareId;

const LIST_WITH_SHARES: &str = "\
Coordinator: lead

Build the thing.

1. First feature
[ ] 1.1 Item with shares
    Share: first share
    Share: second share
";

fn share_id(text: &str) -> ShareId {
    text.parse().unwrap()
}

fn nz(n: u32) -> NonZeroU32 {
    NonZeroU32::new(n).unwrap()
}

fn test_team(members: Vec<crate::state::Member>, workers: Vec<crate::state::Member>) -> Team {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("lead")),
        members,
        workers,
    })
    .unwrap();
    Team::new(
        team_id(1),
        "team-agents".parse().unwrap(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(LIST_WITH_SHARES.to_owned()).unwrap(),
        crew,
    )
}

/// Moves item 1.1 of `team` from in progress to fixing, through a review that asked for changes.
fn to_fixing(team: &mut Team) {
    let reviews = vec![review(
        "inv-codex",
        21,
        ReviewOutcome::Submitted {
            verdict: ReviewVerdict::RequestChanges,
            at: at(0),
        },
    )];
    team.item_mut(item("1.1"))
        .unwrap()
        .advance(ItemPhase::InReview { pr: pr(1), reviews })
        .unwrap();
    team.item_mut(item("1.1"))
        .unwrap()
        .advance(ItemPhase::Fixing {
            assignee: agent("holder"),
            branch: branch("agents/holder/1-1"),
            pr: pr(1),
        })
        .unwrap();
}

fn make_in_progress(team: &mut Team, holder: &str) {
    team.item_mut(item("1.1"))
        .unwrap()
        .advance(ItemPhase::InProgress {
            assignee: agent(holder),
            branch: branch("agents/holder/1-1"),
        })
        .unwrap();
}

fn mins_ago(now: Timestamp, mins: i64) -> Timestamp {
    Timestamp::from_utc(now.as_utc() - time::Duration::minutes(mins)).unwrap()
}

type TableRow = (
    &'static str,
    Team,
    Vec<AgentName>,
    Option<Minutes>,
    Timestamp,
    Vec<ShareStep>,
);

fn rows_dispatch(now: Timestamp, period_60: Option<Minutes>) -> Vec<TableRow> {
    let mut rows = Vec::new();

    // 1: in progress, no records -> Open
    let mut team = test_team(vec![member(2, normal("holder"))], vec![]);
    make_in_progress(&mut team, "holder");
    rows.push((
        "in progress, no records -> Open",
        team,
        vec![],
        period_60,
        now,
        vec![ShareStep::Open { item: item("1.1") }],
    ));

    // 2: two waiting shares, two free members -> two Give in roster order
    let mut team = test_team(
        vec![
            member(2, normal("holder")),
            member(3, normal("member-1")),
            member(4, normal("member-2")),
        ],
        vec![],
    );
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), now).unwrap();
    rows.push((
        "two waiting shares, two free members -> two Give in roster order",
        team,
        vec![],
        period_60,
        now,
        vec![
            ShareStep::Give {
                id: share_id("1.1#1"),
                to: agent("member-1"),
                task: task(3),
            },
            ShareStep::Give {
                id: share_id("1.1#2"),
                to: agent("member-2"),
                task: task(4),
            },
        ],
    ));

    // 3: the holder is the only member -> nothing (it waits)
    let mut team = test_team(vec![member(2, normal("holder"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), now).unwrap();
    rows.push((
        "the holder is the only member -> nothing (it waits)",
        team,
        vec![],
        period_60,
        now,
        vec![],
    ));

    // 4: a member Running -> not given
    let mut team = test_team(vec![member(2, normal("holder")), member(3, normal("member-1"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.find_mut(&task(3))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    team.open_shares(item("1.1"), now).unwrap();
    rows.push(("a member Running -> not given", team, vec![], period_60, now, vec![]));

    rows
}

fn rows_availability(now: Timestamp, period_60: Option<Minutes>) -> Vec<TableRow> {
    let mut rows = Vec::new();

    // 5: a member with a share given -> not given a second
    let mut team = test_team(vec![member(2, normal("holder")), member(3, normal("member-1"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), now).unwrap();
    team.give_share(share_id("1.1#1"), agent("member-1"), task(3), now)
        .unwrap();
    rows.push((
        "a member with a share given -> not given a second",
        team,
        vec![],
        period_60,
        now,
        vec![],
    ));

    // 6: a refused member -> not given
    let mut team = test_team(vec![member(2, normal("holder")), member(3, normal("member-1"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), now).unwrap();
    rows.push((
        "a refused member -> not given",
        team,
        vec![agent("member-1")],
        period_60,
        now,
        vec![],
    ));

    // 7: a coordinator, a worker and a reviewer -> never given
    let mut team = test_team(vec![member(2, normal("holder"))], vec![member(3, worker("worker-1"))]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), now).unwrap();
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state
        .add_reviewer(&team_id(1), member(4, crate::state::fixtures::inv("reviewer-1")))
        .unwrap();
    let team = state.team(&team_id(1)).unwrap().clone();
    rows.push((
        "a coordinator, a worker and a reviewer -> never given",
        team,
        vec![],
        period_60,
        now,
        vec![],
    ));

    rows
}

fn rows_deadlines(now: Timestamp, period_60: Option<Minutes>) -> Vec<TableRow> {
    let mut rows = Vec::new();

    // 8: given 61 minutes ago, not reminded -> Remind
    let mut team = test_team(vec![member(2, normal("holder")), member(3, normal("member-1"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), now).unwrap();
    team.give_share(share_id("1.1#1"), agent("member-1"), task(3), mins_ago(now, 61))
        .unwrap();
    rows.push((
        "given 61 minutes ago, not reminded -> Remind",
        team,
        vec![],
        period_60,
        now,
        vec![ShareStep::Remind { id: share_id("1.1#1") }],
    ));

    // 9: given 121 minutes ago -> Return { NotAnswered }
    let mut team = test_team(vec![member(2, normal("holder")), member(3, normal("member-1"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), now).unwrap();
    team.give_share(share_id("1.1#1"), agent("member-1"), task(3), mins_ago(now, 121))
        .unwrap();
    team.remind_share(share_id("1.1#1")).unwrap();
    rows.push((
        "given 121 minutes ago -> Return { NotAnswered }",
        team,
        vec![],
        period_60,
        now,
        vec![ShareStep::Return {
            id: share_id("1.1#1"),
            why: ReturnReason::NotAnswered,
        }],
    ));

    // 10: given to a failed member -> Requeue
    let mut team = test_team(vec![member(2, normal("holder")), member(3, normal("member-1"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), now).unwrap();
    team.give_share(share_id("1.1#1"), agent("member-1"), task(3), now)
        .unwrap();
    team.find_mut(&task(3))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    team.find_mut(&task(3))
        .unwrap()
        .1
        .transition(TaskStatus::Failed)
        .unwrap();
    rows.push((
        "given to a failed member -> Requeue",
        team,
        vec![],
        period_60,
        now,
        vec![ShareStep::Requeue { id: share_id("1.1#1") }],
    ));

    rows
}

fn rows_lifecycle(now: Timestamp, period_60: Option<Minutes>) -> Vec<TableRow> {
    let mut rows = Vec::new();

    // 11: waiting 61 minutes -> Return { NoFreeMember }
    let mut team = test_team(vec![member(2, normal("holder"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), mins_ago(now, 61)).unwrap();
    rows.push((
        "waiting 61 minutes -> Return { NoFreeMember }",
        team,
        vec![],
        period_60,
        now,
        vec![
            ShareStep::Return {
                id: share_id("1.1#1"),
                why: ReturnReason::NoFreeMember,
            },
            ShareStep::Return {
                id: share_id("1.1#2"),
                why: ReturnReason::NoFreeMember,
            },
        ],
    ));

    // 12: the item InReview with a waiting share -> Drop
    let mut team = test_team(vec![member(2, normal("holder"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), now).unwrap();
    team.item_mut(item("1.1"))
        .unwrap()
        .advance(ItemPhase::InReview {
            pr: pr(1),
            reviews: Vec::new(),
        })
        .unwrap();
    rows.push((
        "the item InReview with a waiting share -> Drop",
        team,
        vec![],
        period_60,
        now,
        vec![
            ShareStep::Drop { id: share_id("1.1#1") },
            ShareStep::Drop { id: share_id("1.1#2") },
        ],
    ));

    // 13: period None with a share given 10 hours ago -> nothing
    let mut team = test_team(vec![member(2, normal("holder")), member(3, normal("member-1"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), now).unwrap();
    team.give_share(share_id("1.1#1"), agent("member-1"), task(3), mins_ago(now, 600))
        .unwrap();
    rows.push((
        "period None with a share given 10 hours ago -> nothing",
        team,
        vec![],
        None,
        now,
        vec![],
    ));

    rows
}

/// Rows that pin the rules' conditions and the period boundaries (exactly one period, two periods, one minute less).
fn rows_edges(now: Timestamp, period_60: Option<Minutes>) -> Vec<TableRow> {
    let mut rows = Vec::new();

    // 14: in progress, item without Share lines -> nothing
    let list = "Coordinator: lead\n\nBuild the thing.\n\n1. First feature\n[ ] 1.2 Item without shares\n";
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("lead")),
        members: vec![member(2, normal("holder"))],
        workers: vec![],
    })
    .unwrap();
    let mut team = Team::new(
        team_id(1),
        "team-agents".parse().unwrap(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(list.to_owned()).unwrap(),
        crew,
    );
    team.item_mut(item("1.2"))
        .unwrap()
        .advance(ItemPhase::InProgress {
            assignee: agent("holder"),
            branch: branch("agents/holder/1-2"),
        })
        .unwrap();
    rows.push((
        "in progress, item without Share lines -> nothing",
        team,
        vec![],
        period_60,
        now,
        vec![],
    ));

    // 15: fixing, no records -> Open
    let mut team = test_team(vec![member(2, normal("holder"))], vec![]);
    make_in_progress(&mut team, "holder");
    to_fixing(&mut team);
    rows.push((
        "fixing, no records -> Open",
        team,
        vec![],
        period_60,
        now,
        vec![ShareStep::Open { item: item("1.1") }],
    ));

    // 16: fixing, waiting share, free member -> Give
    let mut team = test_team(vec![member(2, normal("holder")), member(3, normal("member-1"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), now).unwrap();
    to_fixing(&mut team);
    rows.push((
        "fixing, waiting share, free member -> Give",
        team,
        vec![],
        period_60,
        now,
        vec![ShareStep::Give {
            id: share_id("1.1#1"),
            to: agent("member-1"),
            task: task(3),
        }],
    ));

    rows
}

/// Table rows 17 and 18: a share already reminded, and a share given to a stopped member.
fn rows_reminded_and_stopped(now: Timestamp, period_60: Option<Minutes>) -> Vec<TableRow> {
    let mut rows = Vec::new();

    // 17: given 61 minutes ago and already reminded -> nothing
    let mut team = test_team(vec![member(2, normal("holder")), member(3, normal("member-1"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), now).unwrap();
    team.give_share(share_id("1.1#1"), agent("member-1"), task(3), mins_ago(now, 61))
        .unwrap();
    team.remind_share(share_id("1.1#1")).unwrap();
    rows.push((
        "given 61 minutes ago and already reminded -> nothing",
        team,
        vec![],
        period_60,
        now,
        vec![],
    ));

    // 18: given to a stopped member -> Requeue
    let mut team = test_team(vec![member(2, normal("holder")), member(3, normal("member-1"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), now).unwrap();
    team.give_share(share_id("1.1#1"), agent("member-1"), task(3), now)
        .unwrap();
    team.find_mut(&task(3))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();
    rows.push((
        "given to a stopped member -> Requeue",
        team,
        vec![],
        period_60,
        now,
        vec![ShareStep::Requeue { id: share_id("1.1#1") }],
    ));

    rows
}

/// Table rows 19 to 21: the exact boundaries of the one- and two-period comparisons.
fn rows_boundaries(now: Timestamp, period_60: Option<Minutes>) -> Vec<TableRow> {
    let mut rows = Vec::new();

    // 19: waiting exactly 60 minutes -> Return { NoFreeMember }; 59 minutes -> nothing
    let mut team = test_team(vec![member(2, normal("holder"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), mins_ago(now, 60)).unwrap();
    rows.push((
        "waiting exactly 60 minutes -> Return { NoFreeMember }",
        team,
        vec![],
        period_60,
        now,
        vec![
            ShareStep::Return {
                id: share_id("1.1#1"),
                why: ReturnReason::NoFreeMember,
            },
            ShareStep::Return {
                id: share_id("1.1#2"),
                why: ReturnReason::NoFreeMember,
            },
        ],
    ));

    let mut team = test_team(vec![member(2, normal("holder"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), mins_ago(now, 59)).unwrap();
    rows.push(("waiting 59 minutes -> nothing", team, vec![], period_60, now, vec![]));

    // 20: given exactly 60 minutes ago, not reminded -> Remind; 59 minutes -> nothing
    let mut team = test_team(vec![member(2, normal("holder")), member(3, normal("member-1"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), now).unwrap();
    team.give_share(share_id("1.1#1"), agent("member-1"), task(3), mins_ago(now, 60))
        .unwrap();
    rows.push((
        "given exactly 60 minutes ago, not reminded -> Remind",
        team,
        vec![],
        period_60,
        now,
        vec![ShareStep::Remind { id: share_id("1.1#1") }],
    ));

    let mut team = test_team(vec![member(2, normal("holder")), member(3, normal("member-1"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), now).unwrap();
    team.give_share(share_id("1.1#1"), agent("member-1"), task(3), mins_ago(now, 59))
        .unwrap();
    rows.push((
        "given 59 minutes ago, not reminded -> nothing",
        team,
        vec![],
        period_60,
        now,
        vec![],
    ));

    // 21: given 119 minutes ago and reminded -> nothing; exactly 120 minutes and reminded -> Return { NotAnswered }
    let mut team = test_team(vec![member(2, normal("holder")), member(3, normal("member-1"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), now).unwrap();
    team.give_share(share_id("1.1#1"), agent("member-1"), task(3), mins_ago(now, 119))
        .unwrap();
    team.remind_share(share_id("1.1#1")).unwrap();
    rows.push((
        "given 119 minutes ago and reminded -> nothing",
        team,
        vec![],
        period_60,
        now,
        vec![],
    ));

    let mut team = test_team(vec![member(2, normal("holder")), member(3, normal("member-1"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), now).unwrap();
    team.give_share(share_id("1.1#1"), agent("member-1"), task(3), mins_ago(now, 120))
        .unwrap();
    team.remind_share(share_id("1.1#1")).unwrap();
    rows.push((
        "given exactly 120 minutes ago and reminded -> Return { NotAnswered }",
        team,
        vec![],
        period_60,
        now,
        vec![ShareStep::Return {
            id: share_id("1.1#1"),
            why: ReturnReason::NotAnswered,
        }],
    ));

    rows
}

#[test]
fn share_steps_table() {
    let now = at(86400); // 24 hours in
    let period_60 = Some(Minutes::literal(nz(60)));

    let mut rows = rows_dispatch(now, period_60);
    rows.extend(rows_availability(now, period_60));
    rows.extend(rows_deadlines(now, period_60));
    rows.extend(rows_lifecycle(now, period_60));
    rows.extend(rows_edges(now, period_60));
    rows.extend(rows_reminded_and_stopped(now, period_60));
    rows.extend(rows_boundaries(now, period_60));

    for (name, team, refused, period, at_time, expected) in rows {
        let actual = share_steps(&team, &refused, period, at_time);
        assert_eq!(actual, expected, "failed table case: {name}");
    }
}

#[test]
fn is_free_member_checks_status_busyness_and_refusal() {
    let mut team = test_team(vec![member(2, normal("holder")), member(3, normal("member-1"))], vec![]);
    make_in_progress(&mut team, "holder");

    let (_, holder) = team.find(&task(2)).unwrap();
    let (_, member_1) = team.find(&task(3)).unwrap();

    // Holder is busy with item in progress
    assert!(!is_free_member(holder, &team, &[]));

    // Member 1 is free (waiting, not busy, not refused)
    assert!(is_free_member(member_1, &team, &[]));

    // Refused member is not free
    assert!(!is_free_member(member_1, &team, &[agent("member-1")]));

    // Running member is not free
    team.find_mut(&task(3))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    let (_, running) = team.find(&task(3)).unwrap();
    assert!(!is_free_member(running, &team, &[]));
}

#[test]
fn a_member_stopped_outside_a_round_is_free() {
    use crate::state::{IdleCause, StopCause};

    let mut team = test_team(vec![member(2, normal("member-1"))], vec![]);
    let mut stopped = team.find_mut(&task(2)).unwrap().1;
    stopped.transition(TaskStatus::Stopped).unwrap();
    stopped.set_idle(Some(IdleCause::Stopped(StopCause::OutsideRound)));

    let stopped = team.find(&task(2)).unwrap().1;
    assert!(is_free_member(stopped, &team, &[]));
    assert!(!is_free_member(stopped, &team, &[agent("member-1")]));
}

#[test]
fn a_member_stopped_by_the_human_is_not_free() {
    use crate::state::{IdleCause, StopCause};

    for cause in [
        None,
        Some(StopCause::Human),
        Some(StopCause::RoundOverdue),
        Some(StopCause::Swap),
        Some(StopCause::LeadShift),
        Some(StopCause::CommitCut),
        Some(StopCause::SilentOpinion),
        Some(StopCause::Investigation),
    ] {
        let mut team = test_team(vec![member(2, normal("member-1"))], vec![]);
        let mut stopped = team.find_mut(&task(2)).unwrap().1;
        stopped.transition(TaskStatus::Stopped).unwrap();
        stopped.set_idle(cause.map(IdleCause::Stopped));

        assert!(!is_free_member(team.find(&task(2)).unwrap().1, &team, &[]), "{cause:?}");
    }
}

#[test]
fn a_member_stopped_outside_a_round_with_an_item_is_not_free() {
    use crate::state::{IdleCause, StopCause};

    let mut team = test_team(vec![member(2, normal("holder"))], vec![]);
    make_in_progress(&mut team, "holder");
    let mut stopped = team.find_mut(&task(2)).unwrap().1;
    stopped.transition(TaskStatus::Stopped).unwrap();
    stopped.set_idle(Some(IdleCause::Stopped(StopCause::OutsideRound)));

    assert!(!is_free_member(team.find(&task(2)).unwrap().1, &team, &[]));
    to_fixing(&mut team);
    assert!(!is_free_member(team.find(&task(2)).unwrap().1, &team, &[]));
}

#[test]
fn share_steps_give_a_waiting_share_to_a_member_stopped_outside_a_round() {
    use crate::state::{IdleCause, StopCause};

    let mut team = test_team(vec![member(2, normal("holder")), member(3, normal("member-1"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), at(0)).unwrap();
    let mut stopped = team.find_mut(&task(3)).unwrap().1;
    stopped.transition(TaskStatus::Stopped).unwrap();
    stopped.set_idle(Some(IdleCause::Stopped(StopCause::OutsideRound)));

    assert_eq!(
        share_steps(&team, &[], None, at(1)),
        vec![ShareStep::Give {
            id: share_id("1.1#1"),
            to: agent("member-1"),
            task: task(3),
        }]
    );
}
