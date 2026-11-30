use std::num::NonZeroU32;

use super::*;
use crate::config::Minutes;
use crate::state::fixtures::{agent, at, branch, item, member, normal, pr, task, team_id, worker};
use crate::state::{Crew, ItemPhase, MergeMode, ReturnReason, TaskListText, Team, TeamMembers};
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
    team.open_shares(item("1.1"), at(0)).unwrap();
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
    team.open_shares(item("1.1"), at(0)).unwrap();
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
    team.open_shares(item("1.1"), at(0)).unwrap();
    rows.push(("a member Running -> not given", team, vec![], period_60, now, vec![]));

    rows
}

fn rows_availability(now: Timestamp, period_60: Option<Minutes>) -> Vec<TableRow> {
    let mut rows = Vec::new();

    // 5: a member with a share given -> not given a second
    let mut team = test_team(vec![member(2, normal("holder")), member(3, normal("member-1"))], vec![]);
    make_in_progress(&mut team, "holder");
    team.open_shares(item("1.1"), at(0)).unwrap();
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
    team.open_shares(item("1.1"), at(0)).unwrap();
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
    team.add_reviewer(member(4, crate::state::fixtures::inv("reviewer-1")))
        .unwrap();
    team.open_shares(item("1.1"), at(0)).unwrap();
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
    team.open_shares(item("1.1"), at(0)).unwrap();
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
    team.open_shares(item("1.1"), at(0)).unwrap();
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
    team.open_shares(item("1.1"), at(0)).unwrap();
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
    team.open_shares(item("1.1"), at(0)).unwrap();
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
    team.open_shares(item("1.1"), at(0)).unwrap();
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

#[test]
fn share_steps_table() {
    let now = at(86400); // 24 hours in
    let period_60 = Some(Minutes::literal(nz(60)));

    let mut rows = rows_dispatch(now, period_60);
    rows.extend(rows_availability(now, period_60));
    rows.extend(rows_deadlines(now, period_60));
    rows.extend(rows_lifecycle(now, period_60));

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
