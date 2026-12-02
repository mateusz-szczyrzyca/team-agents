//! Wire compatibility of the shares of a team in status replies (protocol eleven).

use crate::protocol::{Frame, Reply, ReplyFormat, RequestId, Response, SHARES_PROTOCOL_VERSION, TeamSummary};
use crate::state::fixtures::{at, team};
use crate::state::fixtures::{item, member, normal, team_id};
use crate::state::{Crew, MergeMode, TaskListText, Team, TeamMembers};
use crate::state::{ShareRecord, ShareState};
use crate::task_list::ShareId;

/// A task list whose item 1.1 has two share lines.
const LIST_WITH_TWO_SHARES: &str = "\
Coordinator: lead

Build the thing.

1. First feature
[ ] 1.1 Item with shares
    Share: first share
    Share: second share
";

/// The summary of team 1 with two shares of item 1.1: the first waiting, the second answered by member claude-1.
fn summary_with_shares() -> TeamSummary {
    let mut summary = TeamSummary::from(&team(1));
    let waiting: ShareId = "1.1#1".parse().unwrap();
    let answered: ShareId = "1.1#2".parse().unwrap();
    summary
        .shares
        .push(ShareRecord::new(waiting, ShareState::Waiting { since: at(1) }));
    summary.shares.push(ShareRecord::new(
        answered,
        ShareState::Answered {
            by: "claude-1".parse().unwrap(),
            at: at(2),
        },
    ));
    summary
}

#[test]
fn a_version_10_client_gets_no_shares_field() {
    let frame = Frame::Response(Response::ok(
        RequestId(1),
        Reply::Teams {
            teams: vec![summary_with_shares()],
        },
    ));
    for format in [
        ReplyFormat::Legacy,
        ReplyFormat::Split,
        ReplyFormat::Plan,
        ReplyFormat::Executor,
        ReplyFormat::Versions,
        ReplyFormat::FailedReason,
        ReplyFormat::Swap,
    ] {
        let line = frame.to_line_for(format).unwrap();
        let wire: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            wire.pointer("/result/reply/teams/0/shares"),
            None,
            "{format:?} must not carry the shares of a team"
        );
    }
}

#[test]
fn a_version_11_client_gets_the_shares_of_a_team() {
    let frame = Frame::Response(Response::ok(
        RequestId(1),
        Reply::Teams {
            teams: vec![summary_with_shares()],
        },
    ));
    let line = frame.to_line_for(ReplyFormat::Shares).unwrap();
    let wire: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(wire["protocol"], serde_json::json!(SHARES_PROTOCOL_VERSION));
    assert_eq!(
        wire.pointer("/result/reply/teams/0/shares/0/id"),
        Some(&serde_json::json!("1.1#1"))
    );
    assert_eq!(
        wire.pointer("/result/reply/teams/0/shares/1/id"),
        Some(&serde_json::json!("1.1#2"))
    );
    assert_eq!(Frame::from_line_negotiated(&line).unwrap(), frame);
}

#[test]
fn a_summary_of_a_team_carries_the_shares_the_team_records() {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("lead")),
        members: vec![member(2, normal("codex-1"))],
        workers: Vec::new(),
    })
    .unwrap();
    let mut team = Team::new(
        team_id(1),
        "team-agents".parse().unwrap(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(LIST_WITH_TWO_SHARES.to_owned()).unwrap(),
        crew,
    );
    team.open_shares(item("1.1"), at(1)).unwrap();

    let summary = TeamSummary::from(&team);

    assert_eq!(summary.shares, team.shares().to_vec());
    assert_eq!(summary.shares.len(), 2);
}

/// A team whose item 1.1 has two share lines, with both shares opened as the daemon opens them.
fn real_team_with_open_shares() -> Team {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("lead")),
        members: vec![member(2, normal("codex-1"))],
        workers: Vec::new(),
    })
    .unwrap();
    let mut team = Team::new(
        team_id(1),
        "team-agents".parse().unwrap(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(LIST_WITH_TWO_SHARES.to_owned()).unwrap(),
        crew,
    );
    team.open_shares(item("1.1"), at(1)).unwrap();
    team
}

#[test]
fn a_real_team_with_open_shares_reaches_a_version_11_client() {
    let team = real_team_with_open_shares();
    let frame = Frame::Response(Response::ok(
        RequestId(1),
        Reply::Teams {
            teams: vec![TeamSummary::from(&team)],
        },
    ));
    let line = frame.to_line_for(ReplyFormat::Shares).unwrap();
    let wire: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        wire.pointer("/result/reply/teams/0/shares/0/id"),
        Some(&serde_json::json!("1.1#1"))
    );
    assert_eq!(
        wire.pointer("/result/reply/teams/0/shares/1/id"),
        Some(&serde_json::json!("1.1#2"))
    );
    assert_eq!(Frame::from_line_negotiated(&line).unwrap(), frame);
}
