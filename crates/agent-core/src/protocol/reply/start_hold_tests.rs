//! The start hold of a team in the summary of a team and on the wire.

use super::*;
use crate::protocol::{Frame, ReplyFormat, RequestId, Response};
use crate::state::fixtures::{at, team};
use crate::state::{StageCheckOutcome, StartHold, StartHoldCheck};

/// The hold of the sample team: the check `board` failed and is tried again ten minutes after it was held.
fn hold() -> StartHold {
    StartHold {
        checks: vec![StartHoldCheck {
            name: "board".parse().unwrap(),
            outcome: StageCheckOutcome::Failed,
        }],
        commit: "26b65de7e4076596768ca96b48a7f94799c93874".parse().unwrap(),
        since: at(0),
        next_try: at(600),
    }
}

/// The sample team held by [`hold`].
fn held_team() -> Team {
    let mut team = team(1);
    team.record_start_hold(hold());
    team
}

#[test]
fn a_summary_of_a_held_team_carries_its_start_hold() {
    let summary = TeamSummary::from(&held_team());

    let value = serde_json::to_value(&summary).unwrap();

    assert_eq!(value["start_hold"]["checks"][0]["name"], "board");
    assert_eq!(value["start_hold"]["checks"][0]["outcome"], "failed");
    assert_eq!(
        value["start_hold"]["commit"],
        "26b65de7e4076596768ca96b48a7f94799c93874"
    );
    assert_eq!(value["start_hold"]["since"], "2026-11-11T19:15:00Z");
    assert_eq!(value["start_hold"]["next_try"], "2026-11-11T19:25:00Z");
    assert_eq!(serde_json::from_value::<TeamSummary>(value).unwrap(), summary);
}

#[test]
fn a_summary_without_start_hold_is_read_as_one_without_a_hold() {
    let mut value = serde_json::to_value(TeamSummary::from(&team(1))).unwrap();
    value.as_object_mut().unwrap().remove("start_hold");

    let summary: TeamSummary = serde_json::from_value(value).unwrap();

    assert_eq!(summary, TeamSummary::from(&team(1)));
    assert!(
        serde_json::to_value(&summary).unwrap().get("start_hold").is_none(),
        "{summary:?}"
    );
}

#[test]
fn a_summary_without_a_hold_does_not_write_the_field() {
    let value = serde_json::to_value(TeamSummary::from(&team(1))).unwrap();

    assert!(value.get("start_hold").is_none(), "{value}");
}

#[test]
fn only_the_current_format_carries_the_start_hold() {
    let frame = Frame::Response(Response::ok(
        RequestId(1),
        Reply::Teams {
            teams: vec![TeamSummary::from(&held_team())],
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
        ReplyFormat::Shares,
        ReplyFormat::Resume,
    ] {
        let wire: serde_json::Value = serde_json::from_str(&frame.to_line_for(format).unwrap()).unwrap();
        assert_eq!(
            wire.pointer("/result/reply/teams/0/start_hold"),
            None,
            "{format:?} must not carry the start hold"
        );
    }

    let wire: serde_json::Value = serde_json::from_str(&frame.to_line_for(ReplyFormat::IdleCause).unwrap()).unwrap();
    assert_eq!(
        wire.pointer("/result/reply/teams/0/start_hold/checks/0/name"),
        Some(&serde_json::json!("board"))
    );
}

#[test]
fn only_the_idle_cause_format_carries_acceptance_and_stage_results() {
    use crate::config::{AbsolutePath, StageName};
    use crate::state::fixtures::round_id;
    use crate::state::{Acceptance, StageCheckRecord, StageCheckResult};

    let mut team = team(1);
    team.record_acceptance(Acceptance::Failed {
        commit: "26b65de7e4076596768ca96b48a7f94799c93874".parse().unwrap(),
        checks: vec!["board".parse().unwrap()],
        since: at(0),
        next_look: at(600),
    });
    team.open_round(round_id(1), Some("1.2".parse().unwrap()), at(0))
        .unwrap();
    let round = team.round(&round_id(1)).unwrap();
    let record = StageCheckRecord::new(
        StageName::BeforePrMerged,
        "build-pdf".parse().unwrap(),
        "26b65de7e4076596768ca96b48a7f94799c93874".parse().unwrap(),
        StageCheckResult::Passed,
        AbsolutePath::try_from("/home/you/agents/tasks/one/stage-1.log".to_owned()).unwrap(),
        at(10),
    );
    let detail = RoundDetail::new(&team, round, Vec::new()).with_stages(std::slice::from_ref(&record));
    let teams_frame = Frame::Response(Response::ok(
        RequestId(1),
        Reply::Teams {
            teams: vec![TeamSummary::from(&team)],
        },
    ));
    let round_frame = Frame::Response(Response::ok(
        RequestId(2),
        Reply::Round {
            round: Box::new(detail),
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
        ReplyFormat::Shares,
        ReplyFormat::Resume,
    ] {
        let teams: serde_json::Value = serde_json::from_str(&teams_frame.to_line_for(format).unwrap()).unwrap();
        assert_eq!(
            teams.pointer("/result/reply/teams/0/acceptance"),
            None,
            "{format:?} must not carry acceptance"
        );
        let round: serde_json::Value = serde_json::from_str(&round_frame.to_line_for(format).unwrap()).unwrap();
        assert_eq!(
            round.pointer("/result/reply/round/stages"),
            None,
            "{format:?} must not carry stages"
        );
    }

    let teams: serde_json::Value =
        serde_json::from_str(&teams_frame.to_line_for(ReplyFormat::IdleCause).unwrap()).unwrap();
    assert_eq!(
        teams.pointer("/result/reply/teams/0/acceptance/state"),
        Some(&serde_json::json!("failed"))
    );
    let round: serde_json::Value =
        serde_json::from_str(&round_frame.to_line_for(ReplyFormat::IdleCause).unwrap()).unwrap();
    assert_eq!(
        round.pointer("/result/reply/round/stages/0/check"),
        Some(&serde_json::json!("build-pdf"))
    );
}
