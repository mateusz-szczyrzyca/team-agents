//! `agent status --json`: the teams as JSON, with the description of each.

use agent_core::protocol::TeamSummary;
use clap::Parser;

use super::*;
use crate::commands::status::render_json;
use crate::fixtures::team_state;

/// The sample team with the description `desc`.
fn summary(desc: Option<&str>) -> TeamSummary {
    let mut summary = TeamSummary::from(&team_state().teams()[0]);
    summary.short_desc = desc.map(str::to_owned);
    summary
}

#[test]
fn the_flag_is_taken_alone_with_a_team_or_a_task_and_not_with_another_view() {
    let team = "team-20261111-153000-t5m8";

    for args in [
        vec!["agent", "status", "--json"],
        vec!["agent", "status", team, "--json"],
    ] {
        assert!(Cli::try_parse_from(&args).is_ok(), "{args:?}");
    }
    for args in [
        vec!["agent", "status", "--json", "--running"],
        vec!["agent", "status", "--json", "--investigators"],
    ] {
        let refused = Cli::try_parse_from(&args).unwrap_err();
        assert_eq!(refused.kind(), clap::error::ErrorKind::ArgumentConflict, "{args:?}");
    }
}

#[test]
fn the_json_is_an_array_with_a_team_each_and_its_description() {
    let text = render_json(&[summary(Some("Fix the typo in the README")), summary(None)]).unwrap();

    let value: serde_json::Value = serde_json::from_str(&text).unwrap();

    assert!(text.ends_with('\n'), "{text:?}");
    assert_eq!(value.as_array().map(Vec::len), Some(2));
    assert_eq!(value[0]["short_desc"], "Fix the typo in the README");
    assert_eq!(value[0]["id"], "team-20261111-153000-t5m8");
    assert!(value[1].get("short_desc").is_none(), "{value}");
}

#[test]
fn no_teams_are_an_empty_array() {
    assert_eq!(render_json(&[]).unwrap(), "[]\n");
}

#[test]
fn the_json_of_the_teams_reads_back_as_the_teams() {
    let teams = vec![summary(Some("Żółć w powiadomieniach")), summary(None)];

    let read: Vec<TeamSummary> = serde_json::from_str(&render_json(&teams).unwrap()).unwrap();

    assert_eq!(read, teams);
}

#[tokio::test]
async fn the_command_prints_what_the_daemon_lists_as_json() {
    use agent_core::protocol::{Frame, Reply, Response};

    use crate::testing::{Answer, FakeDaemon};

    let dir = tempfile::tempdir().unwrap();
    let teams = vec![summary(None)];
    let listed = teams.clone();
    let _daemon = FakeDaemon::serve(&dir.path().join("agent.sock"), move |request| {
        let reply = Reply::Teams { teams: listed.clone() };
        Answer::Lines(vec![
            Frame::Response(Response::ok(request.id, reply)).to_line().unwrap(),
        ])
    });
    let environment = Environment::new(Some(std::ffi::OsString::from(dir.path())));
    let mut out = Vec::new();

    execute(
        &environment,
        Command::Status(StatusArgs {
            devices: false,
            target: None,
            running: false,
            task: false,
            investigators: false,
            accounts: false,
            json: true,
        }),
        &mut out,
    )
    .await
    .unwrap();

    let read: Vec<TeamSummary> = serde_json::from_slice(&out).unwrap();
    assert_eq!(read, teams);
}

#[tokio::test]
async fn the_json_status_carries_an_accepting_team_over_the_negotiated_protocol() {
    use crate::client::Connection;
    use crate::fixtures::{at, team_id};
    use agent_core::protocol::{Frame, Reply, Request, Response};
    use agent_core::state::Acceptance;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let mut state = team_state();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .record_acceptance(Acceptance::Checking {
            commit: "26b65de7e4076596768ca96b48a7f94799c93874".parse().unwrap(),
            since: at(0),
        });
    let listed = TeamSummary::from(&state.teams()[0]);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        let mut line = String::new();
        while reader.read_line(&mut line).await.unwrap() != 0 {
            let (request, format) = Request::from_line_negotiated(&line).unwrap();
            let reply = Reply::Teams {
                teams: vec![listed.clone()],
            };
            let response = Frame::Response(Response::ok(request.id, reply))
                .to_line_for(format)
                .unwrap();
            write.write_all(response.as_bytes()).await.unwrap();
            line.clear();
        }
    });
    let mut connection = Connection::connect(&path).await.unwrap();
    let mut out = Vec::new();

    status_json(&mut connection, None, &mut out).await.unwrap();

    drop(connection);
    server.await.unwrap();
    let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(value[0]["acceptance"]["state"], "checking");
}

#[tokio::test]
async fn the_json_status_of_a_round_carries_its_stage_results_over_the_negotiated_protocol() {
    use crate::client::Connection;
    use crate::fixtures::{at, team_id};
    use agent_core::config::{AbsolutePath, StageName};
    use agent_core::ids::RoundId;
    use agent_core::protocol::{Frame, Reply, Request, Response, RoundDetail, Target};
    use agent_core::state::{StageCheckRecord, StageCheckResult};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let mut state = team_state();
    let round: RoundId = "round-20261111-153001-q1w2".parse().unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .open_round(round.clone(), Some("1.1".parse().unwrap()), at(10))
        .unwrap();
    let team = state.teams()[0].clone();
    let record = StageCheckRecord::new(
        StageName::BeforePrMerged,
        "build-pdf".parse().unwrap(),
        "2222222222222222222222222222222222222222".parse().unwrap(),
        StageCheckResult::Passed,
        AbsolutePath::try_from("/home/you/agents/tasks/one/stage-1.log".to_owned()).unwrap(),
        at(20),
    );
    let detail =
        RoundDetail::new(&team, team.round(&round).unwrap(), Vec::new()).with_stages(std::slice::from_ref(&record));
    let expected_round = round.clone();
    let round_text = expected_round.as_str().to_owned();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        let mut line = String::new();
        while reader.read_line(&mut line).await.unwrap() != 0 {
            let (request, format) = Request::from_line_negotiated(&line).unwrap();
            let reply = match &request.command {
                agent_core::protocol::Command::Status(_) => Reply::Teams {
                    teams: vec![TeamSummary::from(&team)],
                },
                agent_core::protocol::Command::Show(show) => {
                    let Target::Round(id) = &show.target else {
                        panic!("only rounds are shown: {show:?}");
                    };
                    assert_eq!(*id, expected_round);
                    Reply::Round {
                        round: Box::new(detail.clone()),
                    }
                }
                other => panic!("the status asks for teams and rounds only: {other:?}"),
            };
            let response = Frame::Response(Response::ok(request.id, reply))
                .to_line_for(format)
                .unwrap();
            write.write_all(response.as_bytes()).await.unwrap();
            line.clear();
        }
    });
    let mut connection = Connection::connect(&path).await.unwrap();
    let mut out = Vec::new();

    status_json(&mut connection, Some(Target::Round(round)), &mut out)
        .await
        .unwrap();

    drop(connection);
    server.await.unwrap();
    let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
    let teams = value.as_array().expect("a round JSON status stays an array of teams");
    assert_eq!(teams.len(), 1);
    let rounds = teams[0]["rounds"].as_array().expect("the team lists its rounds");
    let entry = rounds
        .iter()
        .find(|entry| entry["id"] == round_text)
        .expect("the round is listed");
    assert_eq!(entry["stages"][0]["check"], "build-pdf");
    assert!(teams[0].get("stages").is_none(), "{value}");
}

#[tokio::test]
async fn the_json_status_of_a_round_without_stage_records_is_the_plain_team_array() {
    use crate::client::Connection;
    use crate::fixtures::{at, team_id};
    use agent_core::ids::RoundId;
    use agent_core::protocol::{Frame, Reply, Request, Response, RoundDetail, Target};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let mut state = team_state();
    let round: RoundId = "round-20261111-153001-q1w2".parse().unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .open_round(round.clone(), Some("1.1".parse().unwrap()), at(10))
        .unwrap();
    let team = state.teams()[0].clone();
    let summary = TeamSummary::from(&team);
    let expected = render_json(std::slice::from_ref(&summary)).unwrap();
    let detail = RoundDetail::new(&team, team.round(&round).unwrap(), Vec::new());
    let expected_round = round.clone();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read);
        let mut line = String::new();
        while reader.read_line(&mut line).await.unwrap() != 0 {
            let (request, format) = Request::from_line_negotiated(&line).unwrap();
            let reply = match &request.command {
                agent_core::protocol::Command::Status(_) => Reply::Teams {
                    teams: vec![summary.clone()],
                },
                agent_core::protocol::Command::Show(show) => {
                    let Target::Round(id) = &show.target else {
                        panic!("only rounds are shown: {show:?}");
                    };
                    assert_eq!(*id, expected_round);
                    Reply::Round {
                        round: Box::new(detail.clone()),
                    }
                }
                other => panic!("the status asks for teams and rounds only: {other:?}"),
            };
            let response = Frame::Response(Response::ok(request.id, reply))
                .to_line_for(format)
                .unwrap();
            write.write_all(response.as_bytes()).await.unwrap();
            line.clear();
        }
    });
    let mut connection = Connection::connect(&path).await.unwrap();
    let mut out = Vec::new();

    status_json(&mut connection, Some(Target::Round(round)), &mut out)
        .await
        .unwrap();

    drop(connection);
    server.await.unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), expected);
}

#[test]
fn a_status_reply_without_the_new_fields_still_reads() {
    use agent_core::protocol::RoundDetail;
    use agent_core::state::Acceptance;

    use crate::fixtures::{at, team_id};

    let mut state = team_state();
    let round: agent_core::ids::RoundId = "round-20261111-153001-q1w2".parse().unwrap();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.record_acceptance(Acceptance::Failed {
            commit: "26b65de7e4076596768ca96b48a7f94799c93874".parse().unwrap(),
            checks: vec!["docs-build".parse().unwrap()],
            since: at(0),
            next_look: at(600),
        });
        team.open_round(round.clone(), Some("1.1".parse().unwrap()), at(10))
            .unwrap();
    }
    let team = state.teams()[0].clone();

    let mut wire = serde_json::to_value(TeamSummary::from(&team)).unwrap();
    assert!(wire.get("acceptance").is_some(), "{wire}");
    wire.as_object_mut().unwrap().remove("acceptance");
    let read: TeamSummary = serde_json::from_value(wire).unwrap();
    assert!(serde_json::to_value(&read).unwrap().get("acceptance").is_none());

    let detail = RoundDetail::new(&team, team.round(&round).unwrap(), Vec::new());
    let mut wire = serde_json::to_value(&detail).unwrap();
    wire["stages"] = serde_json::json!([{
        "stage": "before_pr_merged",
        "check": "build-pdf",
        "commit": "2222222222222222222222222222222222222222",
        "outcome": "passed",
        "exit_code": 0,
        "log": "/home/you/agents/tasks/one/stage-1.log",
        "finished_at": "2026-11-11T19:15:20Z"
    }]);
    let read: RoundDetail = serde_json::from_value(wire.clone()).unwrap();
    assert!(serde_json::to_value(&read).unwrap().get("stages").is_some());
    wire.as_object_mut().unwrap().remove("stages");
    let old: RoundDetail = serde_json::from_value(wire).unwrap();
    assert!(serde_json::to_value(&old).unwrap().get("stages").is_none());
}

#[test]
fn the_json_is_byte_for_byte_what_it_was_before_local_times() {
    let text = render_json(&[summary(Some("Fix the typo in the README"))]).unwrap();

    assert_eq!(
        text,
        "[{\"id\":\"team-20261111-153000-t5m8\",\"repo\":\"team-agents\",\"short_desc\":\"Fix the typo in the README\",\"created_at\":\"2026-11-11T19:15:00Z\",\"merge\":\"autopilot\",\"items\":{\"pending\":2,\"in_progress\":0,\"in_review\":0,\"approved\":0,\"done\":0},\"members\":[{\"task\":\"task-20261111-153001-k3x9\",\"agent\":{\"tier\":\"investigator\",\"name\":\"inv-opus\"},\"role\":\"coordinator\",\"status\":\"queued\"},{\"task\":\"task-20261111-153002-k3x9\",\"agent\":{\"tier\":\"normal\",\"name\":\"claude-1\"},\"role\":\"member\",\"status\":\"queued\"},{\"task\":\"task-20261111-153003-k3x9\",\"agent\":{\"tier\":\"worker\",\"name\":\"glm-1\"},\"role\":\"worker\",\"status\":\"queued\"},{\"task\":\"task-20261111-153004-k3x9\",\"agent\":{\"tier\":\"investigator\",\"name\":\"inv-codex\"},\"role\":\"reviewer\",\"status\":\"queued\"}],\"activities\":[{\"investigator\":\"inv-opus\",\"task\":\"task-20261111-153001-k3x9\",\"rounds\":[],\"request\":{\"kind\":\"team_member\"},\"asked_at\":\"2026-11-11T19:15:00Z\",\"outcome\":{\"status\":\"working\"}}]}]\n"
    );
}
