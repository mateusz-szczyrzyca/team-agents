//! Investigations integration tests with the rig, real agentbus, and fake CLI.

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use agent_core::ids::{Clock, TeamId};
use agent_core::kinds::Role;
use agent_core::protocol::{Client, Command as Request, Reply, SwapRequest};
use agent_core::state::MergeMode;
use agent_core::state::State;
use agent_core::status::TaskStatus;

use super::rig::{ONE, Rig, investigator, normal};
use crate::client::Connection;

#[tokio::test]
async fn a_members_request_is_answered_by_the_free_investigator_and_the_member_is_woken() {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "sleep"),
            normal("claude-1", "inv-add:How to solve this problem?,done"),
            investigator("inv-r1", "inv-done:Here is the solution to your issue"),
            investigator("inv-r2", "inv-done:Here is the solution to your issue"),
        ],
        1,
        true,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;

    // Wait until investigator task is Done
    rig.state_where("investigator task is Done", |state| {
        let Some(team_st) = state.team(&team) else {
            return false;
        };
        team_st
            .reviewers()
            .iter()
            .any(|m| m.role() == Some(Role::Investigator) && m.status() == TaskStatus::Done)
    })
    .await;

    // Wait until member is woken and finishes (run 2)
    rig.wait_for("member ran again after being woken", || rig.runs(&tasks[1]) >= 2)
        .await;

    rig.stop().await.unwrap();

    let state = rig.state();
    let team_st = state.team(&team).unwrap();
    let inv_m = team_st
        .reviewers()
        .iter()
        .find(|m| m.role() == Some(Role::Investigator))
        .expect("investigator task");
    assert_eq!(inv_m.status(), TaskStatus::Done);

    let bus_state_text = std::fs::read_to_string(rig.home.root().join("bus/state.json")).unwrap();
    let bus_state: serde_json::Value = serde_json::from_str(&bus_state_text).unwrap();
    assert_eq!(bus_state["investigations"]["1"]["status"], "done");

    let inv_file_path = bus_state["investigations"]["1"]["file"].as_str().unwrap();
    let file_content = std::fs::read_to_string(inv_file_path).unwrap();
    assert!(
        file_content.contains("Here is the solution to your issue"),
        "{file_content}"
    );

    let messages = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap();
    assert!(messages.contains("Here is the solution to your issue"), "{messages}");
}

#[tokio::test]
async fn a_solo_request_is_answered_by_the_free_investigator_and_the_solo_is_woken() {
    let mut rig = Rig::new(
        &[
            normal("claude-solo", "inv-add:How to solve this problem?,done"),
            investigator("inv-r1", "inv-done:Here is the answer for the solo task"),
            investigator("inv-r2", "inv-done:Here is the answer for the solo task"),
        ],
        1,
        true,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-solo"], ONE, MergeMode::Autopilot, None).await;

    rig.state_where("investigator task is Done", |state| {
        let Some(team_st) = state.team(&team) else {
            return false;
        };
        team_st
            .reviewers()
            .iter()
            .any(|m| m.role() == Some(Role::Investigator) && m.status() == TaskStatus::Done)
    })
    .await;
    rig.wait_for("solo ran again after being woken", || rig.runs(&tasks[0]) >= 2)
        .await;

    rig.stop().await.unwrap();

    let bus_state_text = std::fs::read_to_string(rig.home.root().join("bus/state.json")).unwrap();
    let bus_state: serde_json::Value = serde_json::from_str(&bus_state_text).unwrap();
    assert_eq!(bus_state["investigations"]["1"]["status"], "done");
    let messages = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap();
    assert!(messages.contains("Here is the answer for the solo task"), "{messages}");
}

#[tokio::test]
async fn the_investigators_worktree_is_detached_at_the_requesters_tip() {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "sleep"),
            normal("claude-1", "inv-add:Where is the bug?"),
            investigator("inv-r1", "hold"),
            investigator("inv-r2", "hold"),
        ],
        1,
        true,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;

    let inv_task = rig
        .state_where("investigator task is running", |state| {
            let Some(team_st) = state.team(&team) else {
                return false;
            };
            team_st
                .reviewers()
                .iter()
                .any(|m| m.role() == Some(Role::Investigator) && m.status() == TaskStatus::Running)
        })
        .await
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .find(|m| m.role() == Some(Role::Investigator))
        .unwrap()
        .task()
        .clone();

    let requester_tip = super::rig::git(&rig.worktree(&tasks[1]), &["rev-parse", "HEAD"]);
    let inv_tip = super::rig::git(&rig.worktree(&inv_task), &["rev-parse", "HEAD"]);
    assert_eq!(inv_tip, requester_tip);

    let symbolic = Command::new("git")
        .args(["symbolic-ref", "HEAD"])
        .current_dir(rig.worktree(&inv_task))
        .output()
        .unwrap();
    assert!(!symbolic.status.success(), "HEAD should be detached");

    std::fs::write(rig.worktree(&inv_task).join(".fake-continue"), "").unwrap();
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn nothing_of_the_investigation_is_pushed() {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "sleep"),
            normal("claude-1", "inv-add:Check safety,done"),
            investigator("inv-r1", "inv-done:Everything is safe"),
            investigator("inv-r2", "inv-done:Everything is safe"),
        ],
        1,
        true,
    )
    .await;
    rig.start().await;
    let (team, _) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;

    rig.state_where("investigator task is Done", |state| {
        let Some(team_st) = state.team(&team) else {
            return false;
        };
        team_st
            .reviewers()
            .iter()
            .any(|m| m.role() == Some(Role::Investigator) && m.status() == TaskStatus::Done)
    })
    .await;

    rig.stop().await.unwrap();

    let branches = super::rig::git(
        &rig.origin,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads/*"],
    );
    assert_eq!(branches.trim(), "main");
    assert!(
        rig.github.pulls().is_empty(),
        "no pull request should be opened for investigation"
    );
}

#[tokio::test]
async fn a_request_waits_while_no_investigator_is_free() {
    let mut rig = Rig::new(
        &[
            normal("claude-solo", "work"),
            normal("claude-lead", "sleep"),
            normal("claude-1", "inv-add:Help me,sleep"),
            investigator("inv-r1", "inv-review-hold,inv-done:Resolved"),
            investigator("inv-r2", "inv-review-hold,inv-done:Resolved"),
        ],
        1,
        true,
    )
    .await;
    rig.start().await;

    // Start claude-solo which opens a PR and triggers review by inv-r1 and inv-r2
    let (review_team, _) = rig.run(&["claude-solo"], ONE, MergeMode::Autopilot, None).await;

    // Wait until both reviewers are running in review_team
    rig.state_where("both reviewers are running", |state| {
        let Some(team_st) = state.team(&review_team) else {
            return false;
        };
        let running_count = team_st
            .reviewers()
            .iter()
            .filter(|m| m.status() == TaskStatus::Running)
            .count();
        running_count == 2
    })
    .await;

    // Now start team with claude-lead and claude-1 which asks for an investigation
    let (team, _) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::NoMerge,
            Some("claude-lead"),
        )
        .await;

    rig.wait_for("request queued while investigators review", || {
        bus_state(&rig)["investigations"]["1"]["status"] == "queued"
    })
    .await;

    let state = rig.state();
    let team_st = state.team(&team).unwrap();
    assert!(
        !team_st.reviewers().iter().any(|m| m.role() == Some(Role::Investigator)),
        "no investigator task should be added while every investigator is busy"
    );

    let bus_state_text = std::fs::read_to_string(rig.home.root().join("bus/state.json")).unwrap();
    let bus_state: serde_json::Value = serde_json::from_str(&bus_state_text).unwrap();
    assert_eq!(bus_state["investigations"]["1"]["status"], "queued");

    // Release reviewers in review_team
    let review_team_st = state.team(&review_team).unwrap();
    for reviewer in review_team_st.reviewers() {
        std::fs::write(rig.worktree(reviewer.task()).join(".fake-continue"), "").unwrap();
    }

    // After review finishes, an investigator becomes free and investigation request is served
    rig.state_where("investigation task is created after reviewer is free", |state| {
        let Some(team_st) = state.team(&team) else {
            return false;
        };
        team_st.reviewers().iter().any(|m| m.role() == Some(Role::Investigator))
    })
    .await;

    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_request_of_another_team_is_left_to_that_team() {
    let mut state = super::super::fixture::pair_state();
    let foreign_task = crate::fixtures::task(4);
    let foreign_team = agent_core::state::Team::new(
        crate::fixtures::team_id(1),
        crate::fixtures::repo(),
        crate::fixtures::at(0),
        MergeMode::NoMerge,
        agent_core::state::TaskListText::new("Foreign team's work.\n".to_owned()).unwrap(),
        agent_core::state::Crew::solo(agent_core::state::Member::new(
            foreign_task.clone(),
            crate::fixtures::normal("other-agent"),
        ))
        .unwrap(),
    );
    state.insert_team(foreign_team).unwrap();
    let bus_bin = super::super::fixture::agentbus_binary();
    let daemon = super::super::fixture::Daemon::new(&state, Some(bus_bin));
    let bus_dir = daemon.home.root().join("bus");
    std::fs::create_dir_all(&bus_dir).unwrap();
    let status = Command::new(bus_bin)
        .args([
            "inv-add",
            "--dir",
            bus_dir.to_str().unwrap(),
            "--from-agent",
            "other-agent",
            "--from-task",
            foreign_task.as_str(),
            "--repo",
            "example",
            "--branch",
            "main",
            "--tasks-dir",
            daemon.home.tasks_dir().to_str().unwrap(),
            "--question",
            "Foreign question",
            "--kind",
            "",
        ])
        .status()
        .unwrap();
    assert!(status.success());

    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.serve_investigations(&crate::fixtures::team_id(0)).await.unwrap();

    let bus_state_text = std::fs::read_to_string(bus_dir.join("state.json")).unwrap();
    let bus_state: serde_json::Value = serde_json::from_str(&bus_state_text).unwrap();
    assert_eq!(bus_state["investigations"]["1"]["status"], "queued");
}

#[tokio::test]
async fn the_least_recently_used_of_two_investigators_answers() {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "sleep"),
            normal("claude-1", "inv-add:First question,inv-add:Second question,done"),
            investigator("inv-r1", "inv-done:Answer from r1,inv-done:Answer from r1"),
            investigator("inv-r2", "inv-done:Answer from r2,inv-done:Answer from r2"),
        ],
        1,
        true,
    )
    .await;
    rig.start().await;

    let (team, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::NoMerge,
            Some("claude-lead"),
        )
        .await;

    // First investigation served and done
    let first_investigator = rig
        .state_where("first investigator done", |state| {
            let Some(team_st) = state.team(&team) else {
                return false;
            };
            team_st
                .reviewers()
                .iter()
                .any(|m| m.role() == Some(Role::Investigator) && m.status() == TaskStatus::Done)
        })
        .await
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .find(|m| m.role() == Some(Role::Investigator))
        .unwrap()
        .agent()
        .clone();

    // Member wakes up for run 2, asks second question, and sleeps
    rig.wait_for("member asks second question", || rig.runs(&tasks[1]) >= 2)
        .await;

    // Second investigation assigned: must be the other (least recently used) investigator
    let second_investigator = rig
        .state_where("second investigator assigned", |state| {
            let Some(team_st) = state.team(&team) else {
                return false;
            };
            team_st
                .reviewers()
                .iter()
                .filter(|m| m.role() == Some(Role::Investigator))
                .count()
                >= 2
        })
        .await
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .rfind(|m| m.role() == Some(Role::Investigator))
        .unwrap()
        .agent()
        .clone();

    assert_ne!(
        first_investigator, second_investigator,
        "the other (LRU) investigator must be chosen for the second request"
    );

    rig.stop().await.unwrap();
}

/// Reads the real bus state after a complete atomic save.
fn bus_state(rig: &Rig) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(rig.home.root().join("bus/state.json")).unwrap()).unwrap()
}

/// Provokes the three investigation events through real queued requests.
pub(super) async fn record_investigation_events(observed: &mut std::collections::BTreeSet<agent_core::log::LogEvent>) {
    use agent_core::log::{LogEvent, LogLevel};
    use agent_runtime::history::Reader;

    let mut rig = Rig::new(
        &[
            normal("claude-lead", "sleep"),
            normal("claude-1", "inv-add:Unknown request,sleep"),
            investigator("inv-r1", "inv-done:Resolved"),
            investigator("inv-r2", "inv-done:Resolved"),
        ],
        1,
        true,
    )
    .await;
    // Model a newer bus response at the process boundary; persisted bus state stays valid.
    let wrapper = rig.home.root().join("future-kind-bus");
    let script = r#"#!/usr/bin/env bash
set -euo pipefail
real=REAL_BUS
if [[ "$1" == inv-next ]]; then
    output=$("$real" "$@")
    if [[ "$output" == *'Unknown request'* ]]; then
        printf '{"kind":"future-kind",%s\n' "${output#\{}"
    else
        printf '%s\n' "$output"
    fi
else
    exec "$real" "$@"
fi
"#
    .replace("REAL_BUS", &format!("{:?}", super::super::fixture::agentbus_binary()));
    std::fs::write(&wrapper, script).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    let config = config.replace(
        &format!(r#"agentbus = "{}""#, super::super::fixture::agentbus_binary().display()),
        &format!(r#"agentbus = "{}""#, wrapper.display()),
    );
    std::fs::write(rig.home.config_file(), config).unwrap();
    rig.start().await;
    let (team, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::NoMerge,
            Some("claude-lead"),
        )
        .await;
    rig.wait_for("unknown kind failed", || {
        matches!(
            bus_state(&rig)["investigations"]["1"]["status"].as_str(),
            Some("failed" | "done")
        )
    })
    .await;
    assert_eq!(bus_state(&rig)["investigations"]["1"]["status"], "failed");
    assert_eq!(rig.state().team(&team).unwrap().reviewers().len(), 0);
    let branch = super::rig::git(&rig.worktree(&tasks[1]), &["symbolic-ref", "--short", "HEAD"]);
    let output = Command::new(super::super::fixture::agentbus_binary())
        .args(["inv-add", "--dir"])
        .arg(rig.home.root().join("bus"))
        .args([
            "--from-agent",
            "claude-1",
            "--from-task",
            tasks[1].as_str(),
            "--repo",
            "example",
            "--branch",
            branch.trim(),
            "--tasks-dir",
        ])
        .arg(rig.home.tasks_dir())
        .args(["--question", "Known request", "--kind", ""])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    rig.wait_for("known request answered", || {
        bus_state(&rig)["investigations"]["2"]["status"] == "done"
    })
    .await;
    rig.stop().await.unwrap();
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    for (event, level, id) in [
        (LogEvent::InvestigationKindUnknown, LogLevel::Warn, "1"),
        (LogEvent::InvestigationStarted, LogLevel::Info, "2"),
        (LogEvent::InvestigationAnswered, LogLevel::Info, "2"),
    ] {
        let rows: Vec<_> = logs.iter().filter(|row| row.event() == event).collect();
        assert_eq!(rows.len(), 1, "{event:?}: {rows:?}");
        assert_eq!(rows[0].level(), level);
        assert_eq!(rows[0].team(), Some(&team));
        assert_eq!(rows[0].fields()["id"], id);
        observed.insert(event);
    }
}

#[tokio::test]
async fn an_unknown_kind_is_failed_once_without_starting_an_investigator() {
    let mut observed = std::collections::BTreeSet::new();
    record_investigation_events(&mut observed).await;
    assert_eq!(observed.len(), 3);
}

#[tokio::test]
async fn the_whole_unicode_answer_is_delivered_once_with_a_200_character_summary() {
    let first_line = "é".repeat(201);
    let scenario = r"inv-done:\n\nééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééééé\nRun git status\nKeep all details";
    let answer = format!("\n\n{first_line}\nRun git status\nKeep all details\nSTATUS: DONE");
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "sleep"),
            normal("claude-1", "inv-add:Give exact commands,done"),
            investigator("inv-r1", scenario),
            investigator("inv-r2", scenario),
        ],
        1,
        true,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;
    rig.state_where("the completed answer has been delivered", |state| {
        state.team(&team).is_some_and(|team| {
            team.reviewers()
                .iter()
                .any(|member| member.role() == Some(Role::Investigator) && member.status() == TaskStatus::Done)
        })
    })
    .await;
    rig.wait_for("the answer wakes the member", || rig.runs(&tasks[1]) == 2)
        .await;
    rig.stop().await.unwrap();

    let bus = bus_state(&rig);
    let request = &bus["investigations"]["1"];
    assert_eq!(request["status"], "done");
    assert_eq!(request["summary"], "é".repeat(200));
    let file = request["file"].as_str().unwrap();
    let record = std::fs::read_to_string(file).unwrap();
    let (recorded_answer, audit) = record.rsplit_once("\n- ").unwrap();
    assert_eq!(recorded_answer, answer);
    assert_eq!(audit.lines().count(), 1);
    assert_eq!(audit.get(19..), Some(": status → done\n"));
    let messages = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap();
    let direct: Vec<serde_json::Value> = messages
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|message| message["kind"] == "chat" && message["task"] == tasks[1].as_str())
        .collect();
    assert_eq!(direct.len(), 1);
    let sent = &direct[0];
    let state = rig.state();
    let investigator = state
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .find(|member| member.role() == Some(Role::Investigator))
        .unwrap();
    let name = investigator.agent().name();
    assert_eq!(sent["from"], name);
    assert_eq!(sent["to"], "claude-1");
    assert_eq!(sent["team"], team.as_str());
    assert_eq!(
        sent["text"],
        format!(
            "# INVESTIGATION ANSWER (1)\n\nInvestigator {name} answered your investigation request:\n\n{answer}\n\nThe full answer is in `{file}`."
        )
    );
}

/// Checks reassignment, attempt privacy and provider refusal handling through the whole daemon.
async fn check_failed_attempt_is_reassigned(scenario: &'static str, expected_end: &str) {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "sleep"),
            normal("claude-1", "inv-add:Retry this request,sleep"),
            investigator("inv-r1", scenario),
            investigator("inv-r2", scenario),
        ],
        1,
        true,
    )
    .await;
    if expected_end == "hung" {
        let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
        std::fs::write(
            rig.home.config_file(),
            format!("{config}\n[investigations]\nanswer_minutes = 1440\n"),
        )
        .unwrap();
    }
    rig.start().await;
    let (team, _) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::NoMerge,
            Some("claude-lead"),
        )
        .await;
    rig.state_where("replacement answer delivered", |_| {
        bus_state(&rig)["investigations"]["1"]["status"] == "done"
    })
    .await;
    rig.stop().await.unwrap();
    let state = rig.state();
    let team = state.team(&team).unwrap();
    let attempts: Vec<_> = team
        .reviewers()
        .iter()
        .filter(|m| m.role() == Some(Role::Investigator))
        .collect();
    assert_eq!(attempts.len(), 2);
    assert_ne!(attempts[0].agent(), attempts[1].agent());
    assert_eq!(attempts[0].status(), TaskStatus::Failed);
    assert_eq!(attempts[1].status(), TaskStatus::Done);
    assert_eq!(team.investigations()[0].failed_with.len(), 1);
    let request = &bus_state(&rig)["investigations"]["1"];
    let file = std::fs::read_to_string(request["file"].as_str().unwrap()).unwrap();
    assert!(file.contains("Complete commands"), "{file}");
    if matches!(expected_end, "failed" | "sleeping" | "no_status") {
        assert!(file.contains("## Unfinished answer of"), "{file}");
        assert!(file.contains("Private résumé"), "{file}");
    }
    let messages = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap();
    assert!(!messages.contains("Private résumé"), "{messages}");
    for attempt in &attempts {
        assert_eq!(rig.runs(attempt.task()), 1, "no retry in the same task");
    }
}

#[tokio::test]
async fn a_reported_failure_requeues_to_another_investigator() {
    check_failed_attempt_is_reassigned("inv-retry:failed", "failed").await;
}
#[tokio::test]
async fn a_sleeping_answer_requeues_to_another_investigator() {
    check_failed_attempt_is_reassigned("inv-retry:sleeping", "sleeping").await;
}
#[tokio::test]
async fn a_cut_off_answer_is_kept_private_and_requeued_to_another_investigator() {
    check_failed_attempt_is_reassigned("inv-retry:nostatus", "no_status").await;
}
#[tokio::test]
async fn a_quota_refusal_requeues_to_another_investigator_without_pausing() {
    check_failed_attempt_is_reassigned("inv-retry:quota", "quota").await;
}
#[tokio::test]
async fn a_rate_refusal_requeues_to_another_investigator_without_pausing() {
    check_failed_attempt_is_reassigned("inv-retry:rate", "rate").await;
}
#[tokio::test]
async fn a_turn_limit_requeues_to_another_investigator() {
    check_failed_attempt_is_reassigned("inv-retry:turn", "turn").await;
}
#[tokio::test]
async fn a_hung_attempt_requeues_to_another_investigator() {
    check_failed_attempt_is_reassigned("inv-retry:hung", "hung").await;
}

/// Produces both failure events by exhausting the two distinct investigators.
pub(super) async fn record_investigation_failure_events(
    observed: &mut std::collections::BTreeSet<agent_core::log::LogEvent>,
) {
    use agent_core::log::{LogEvent, LogLevel};
    use agent_runtime::history::Reader;
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "sleep"),
            normal("claude-1", "inv-add:Both attempts fail,sleep"),
            investigator("inv-r1", "inv-fail"),
            investigator("inv-r2", "inv-fail"),
        ],
        1,
        true,
    )
    .await;
    rig.start().await;
    let (team, _) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::NoMerge,
            Some("claude-lead"),
        )
        .await;
    rig.wait_for("second failure recorded", || {
        bus_state(&rig)["investigations"]["1"]["status"] == "failed"
    })
    .await;
    rig.wait_for("failure notice delivered", || {
        std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl"))
            .unwrap()
            .contains("decide yourself")
    })
    .await;
    rig.stop().await.unwrap();
    let messages = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap();
    assert!(messages.contains("questions file"), "{messages}");
    assert!(!messages.contains("Private résumé"), "{messages}");
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    for event in [LogEvent::InvestigationRequeued, LogEvent::InvestigationFailed] {
        let rows: Vec<_> = logs.iter().filter(|row| row.event() == event).collect();
        assert_eq!(rows.len(), 1, "{event:?}: {rows:?}");
        assert_eq!(rows[0].level(), LogLevel::Info);
        assert_eq!(rows[0].team(), Some(&team));
        assert_eq!(rows[0].fields()["id"], "1");
        assert!(rows[0].fields()["reason"].as_str().is_some());
        if event == LogEvent::InvestigationRequeued {
            assert!(rows[0].fields()["investigator"].as_str().is_some());
        }
        observed.insert(event);
    }
}
#[tokio::test]
async fn a_second_failure_sends_a_decision_notice_and_records_both_events() {
    let mut observed = std::collections::BTreeSet::new();
    record_investigation_failure_events(&mut observed).await;
    assert_eq!(observed.len(), 2);
}

#[tokio::test]
async fn a_split_request_gives_the_investigator_the_split_prompt_with_the_item() {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "inv-split,sleep"),
            normal("claude-1", "sleep"),
            investigator("inv-r1", "hold"),
            investigator("inv-r2", "hold"),
        ],
        1,
        true,
    )
    .await;
    rig.start().await;
    let (team, _) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;
    let state = rig
        .state_where("split investigator running", |state| {
            state.team(&team).is_some_and(|t| {
                t.reviewers()
                    .iter()
                    .any(|m| m.role() == Some(Role::Investigator) && m.status() == TaskStatus::Running)
            })
        })
        .await;
    let task = state
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .find(|m| m.role() == Some(Role::Investigator))
        .unwrap()
        .task();
    let prompt = rig.prompt(task, 1).await;
    rig.stop().await.unwrap();
    for text in [
        "1.1",
        "Do the first thing in the repository.",
        "the first thing works",
        "run the first thing",
        "1500",
        "Propose a complete split",
        "```json",
        "part a depends on nothing",
    ] {
        assert!(prompt.contains(text), "missing {text:?}: {prompt}");
    }
}

#[tokio::test]
async fn a_split_answer_reaches_the_coordinator_and_writes_no_proposal_file() {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "inv-split,sleep"),
            normal("claude-1", "sleep"),
            investigator("inv-r1", "inv-done:Complete split proposal"),
            investigator("inv-r2", "inv-done:Complete split proposal"),
        ],
        1,
        true,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;
    rig.state_where("split investigator done", |state| {
        state.team(&team).is_some_and(|t| {
            t.reviewers()
                .iter()
                .any(|m| m.role() == Some(Role::Investigator) && m.status() == TaskStatus::Done)
        })
    })
    .await;
    rig.wait_for("coordinator receives split answer", || rig.runs(&tasks[0]) >= 2)
        .await;
    rig.stop().await.unwrap();
    let bus: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(rig.home.root().join("bus/state.json")).unwrap()).unwrap();
    assert_eq!(bus["investigations"]["1"]["status"], "done");
    let messages = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap();
    assert!(messages.contains("Complete split proposal"), "{messages}");
    assert!(!rig.worktree(&tasks[0]).join("split-proposal-1.1.json").exists());
    assert!(
        !rig.home
            .root()
            .join("tasks")
            .join(tasks[0].as_str())
            .join("split-proposal-1.1.json")
            .exists()
    );
}

#[tokio::test]
async fn a_split_request_records_a_task_allocation() {
    use agent_core::state::ActivityRequest;
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "inv-split,sleep"),
            normal("claude-1", "sleep"),
            investigator("inv-r1", "hold"),
            investigator("inv-r2", "hold"),
        ],
        1,
        true,
    )
    .await;
    rig.start().await;
    let (team, _) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;
    rig.state_where("split investigator running", |state| {
        state.team(&team).is_some_and(|t| {
            t.reviewers()
                .iter()
                .any(|m| m.role() == Some(Role::Investigator) && m.status() == TaskStatus::Running)
        })
    })
    .await;
    rig.stop().await.unwrap();
    let state = rig.state();
    let team = state.team(&team).unwrap();
    let task = team
        .reviewers()
        .iter()
        .find(|m| m.role() == Some(Role::Investigator))
        .unwrap()
        .task();
    let requests: Vec<_> = team
        .activities()
        .iter()
        .filter(|a| a.task() == task)
        .map(agent_core::state::Activity::request)
        .collect();
    assert_eq!(requests, vec![&ActivityRequest::TaskAllocation]);
}

#[tokio::test]
async fn a_split_completion_reports_the_task_allocation() {
    use agent_core::state::{ActivityEnd, ActivityOutcome, ActivityRequest};
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "inv-split,sleep"),
            normal("claude-1", "sleep"),
            investigator("inv-r1", "inv-done:Complete split proposal"),
            investigator("inv-r2", "inv-done:Complete split proposal"),
        ],
        1,
        true,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;
    rig.wait_for("coordinator receives completed allocation", || rig.runs(&tasks[0]) >= 2)
        .await;
    rig.stop().await.unwrap();
    let state = rig.state();
    let team = state.team(&team).unwrap();
    let investigator = team
        .reviewers()
        .iter()
        .find(|m| m.role() == Some(Role::Investigator))
        .unwrap();
    assert_eq!(investigator.status(), TaskStatus::Done);
    let activity = team
        .activities()
        .iter()
        .find(|a| a.task() == investigator.task())
        .unwrap();
    assert_eq!(activity.request(), &ActivityRequest::TaskAllocation);
    assert!(
        matches!(
            activity.outcome(),
            ActivityOutcome::Finished {
                end: ActivityEnd::Reported,
                ..
            }
        ),
        "{:?}",
        activity.outcome()
    );
}

#[tokio::test]
async fn the_conflict_investigators_worktree_is_at_the_pull_requests_tip() {
    use super::rig::git;
    use agent_core::state::ItemPhase;
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "integrate,integrate,inv-conflict,sleep"),
            normal("claude-other", "work"),
            investigator("inv-r1", "verify:VERDICT: APPROVE\\nSUMMARY: fine,hold"),
            investigator("inv-r2", "verify:VERDICT: APPROVE\\nSUMMARY: fine,hold"),
        ],
        1,
        true,
    )
    .await;
    rig.github.answer_merges(super::fake_github::MergeAnswer::Refuse(405));
    rig.start().await;
    let (team, tasks) = rig
        .run(
            &["claude-lead", "claude-other"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;
    let state = rig
        .item_where("1.1", "pull request open", |phase| {
            matches!(phase, ItemPhase::Approved { .. })
        })
        .await;
    let ItemPhase::Approved { pr, .. } = state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap().phase()
    else {
        panic!("pull request");
    };
    let branch = pr.branch.as_str().to_owned();
    let number = pr.number.to_string();
    // A separate clone leaves the daemon's remote-tracking ref stale until it fetches.
    let remote_writer = tempfile::tempdir().unwrap();
    git(
        remote_writer.path(),
        &["clone", "-q", rig.origin.to_str().unwrap(), "writer"],
    );
    let writer = remote_writer.path().join("writer");
    git(&writer, &["checkout", "-q", &branch]);
    git(&writer, &["commit", "--allow-empty", "-q", "-m", "Advance PR remotely"]);
    let expected = git(&writer, &["rev-parse", "HEAD"]);
    git(&writer, &["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")]);
    assert_ne!(
        git(&rig.repo, &["rev-parse", &format!("refs/remotes/origin/{branch}")]),
        expected,
        "only a fetch should expose the new remote tip to the daemon"
    );
    std::fs::write(rig.worktree(&tasks[0]).join(".fake-conflict-ready"), "").unwrap();
    let state = rig
        .state_where("conflict investigator running", |state| {
            state.team(&team).is_some_and(|team| {
                team.reviewers()
                    .iter()
                    .any(|m| m.role() == Some(Role::Investigator) && m.status() == TaskStatus::Running)
            })
        })
        .await;
    let task = state
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .find(|m| m.role() == Some(Role::Investigator))
        .unwrap()
        .task();
    let actual = git(&rig.worktree(task), &["rev-parse", "HEAD"]);
    let symbolic = Command::new("git")
        .args(["symbolic-ref", "HEAD"])
        .current_dir(rig.worktree(task))
        .output()
        .unwrap();
    let prompt = rig.prompt(task, 1).await;
    rig.stop().await.unwrap();
    assert_eq!(actual, expected);
    assert!(!symbolic.status.success(), "investigator must be detached");
    for text in [
        "1.1",
        &number,
        &branch,
        "origin/main",
        "Resolve this merge conflict",
        "never push",
        "resolved hunks",
        "version",
    ] {
        assert!(prompt.contains(text), "missing {text:?}: {prompt}");
    }
}

#[tokio::test]
async fn a_conflict_request_without_a_pull_request_fails_and_tells_the_lead() {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "inv-conflict,sleep"),
            normal("claude-1", "sleep"),
            investigator("inv-r1", "hold"),
            investigator("inv-r2", "hold"),
        ],
        1,
        true,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;
    std::fs::write(rig.worktree(&tasks[0]).join(".fake-conflict-ready"), "").unwrap();
    let bus_file = rig.home.root().join("bus/state.json");
    rig.wait_for("conflict request handled", || {
        let text = std::fs::read_to_string(&bus_file).unwrap();
        let state: serde_json::Value = serde_json::from_str(&text).unwrap();
        matches!(
            state["investigations"]["1"]["status"].as_str(),
            Some("running" | "failed")
        )
    })
    .await;
    rig.stop().await.unwrap();
    let state: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(bus_file).unwrap()).unwrap();
    assert_eq!(state["investigations"]["1"]["status"], "failed");
    let messages = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap();
    let messages: Vec<serde_json::Value> = messages
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let notices: Vec<_> = messages
        .iter()
        .filter(|message| {
            message["text"]
                .as_str()
                .is_some_and(|text| text.starts_with("Investigation #1 failed:"))
        })
        .collect();
    assert_eq!(notices.len(), 1, "{messages:?}");
    let notice = notices[0];
    assert_eq!(notice["to"], "claude-lead");
    assert_eq!(notice["task"], tasks[0].as_str());
    assert_eq!(notice["kind"], "chat");
    assert_eq!(
        notice["text"],
        "Investigation #1 failed: the item has no open pull request.\n\nYou must decide yourself, or ask the human in your questions file."
    );
}

/// Lets a run of `rig` go without output for as long as a test takes: an investigator that waits is not taken for hung.
fn patient(rig: &Rig) {
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    assert!(config.contains("hang_minutes = 1\n"), "{config}");
    std::fs::write(
        rig.home.config_file(),
        config.replace("hang_minutes = 1\n", "hang_minutes = 100000\n"),
    )
    .unwrap();
}

/// Whether an investigator task of `team` is at work in `state`.
fn investigator_works(state: &State, team: &TeamId) -> bool {
    state.team(team).is_some_and(|team| {
        team.reviewers()
            .iter()
            .any(|m| m.role() == Some(Role::Investigator) && m.status() == TaskStatus::Running)
    })
}

// Rule: an investigation that fails is told to the solo task that asked for it, and that wakes it.
#[tokio::test]
async fn a_failed_investigation_wakes_the_solo_that_asked() {
    let mut rig = Rig::new(
        &[
            normal("claude-solo", "inv-add:How to solve this problem?,done"),
            investigator("inv-r1", "fail"),
            investigator("inv-r2", "fail"),
        ],
        1,
        true,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-solo"], ONE, MergeMode::Autopilot, None).await;

    rig.wait_for("solo ran again after its investigation failed", || {
        rig.runs(&tasks[0]) >= 2
    })
    .await;
    rig.stop().await.unwrap();

    let bus_state_text = std::fs::read_to_string(rig.home.root().join("bus/state.json")).unwrap();
    let bus_state: serde_json::Value = serde_json::from_str(&bus_state_text).unwrap();
    assert_eq!(bus_state["investigations"]["1"]["status"], "failed");
}

// Rule: a solo task that sleeps while the investigation it asked for goes on is not woken as a team where nobody works;
// the answer wakes it.
#[tokio::test]
async fn a_solo_waiting_for_its_investigation_is_not_woken_as_asleep() {
    let mut rig = Rig::new(
        &[
            normal("claude-solo", "inv-add:How to solve this problem?,done"),
            investigator("inv-r1", "hold-done:Here is the late answer"),
            investigator("inv-r2", "hold-done:Here is the late answer"),
        ],
        1,
        true,
    )
    .await;
    patient(&rig);
    rig.wake_sleeping_teams();
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        format!("{config}\n[investigations]\nanswer_minutes = 1440\n"),
    )
    .unwrap();
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-solo"], ONE, MergeMode::Autopilot, None).await;
    rig.state_where("the solo sleeps while its investigator works", |state| {
        investigator_works(state, &team)
            && state
                .find_task(&tasks[0])
                .is_some_and(|f| f.member.status() == TaskStatus::Waiting)
    })
    .await;

    let asked = rig.clock_of().now();
    rig.wait_for("ten minutes of the clock passed", || {
        rig.clock_of().now() > asked + time::Duration::minutes(10)
    })
    .await;
    assert_eq!(rig.runs(&tasks[0]), 1, "woken while its investigation went on");

    std::fs::write(rig.home.root().join("fake-continue"), "").unwrap();
    let woken = rig.prompt(&tasks[0], 2).await;
    rig.stop().await.unwrap();
    assert!(!woken.contains("NOBODY IN YOUR TEAM IS WORKING"), "{woken}");
    assert!(woken.contains("# A MESSAGE WOKE YOU UP"), "{woken}");
}

// Rule: the answer to an investigation of a solo task that was swapped to another agent while it waited goes to the agent
// that holds the task now.
#[tokio::test]
async fn an_answer_after_a_swap_goes_to_the_new_holder() {
    let mut rig = Rig::new(
        &[
            normal("claude-solo", "inv-add:How to solve this problem?,sleep"),
            normal("glm-1", "sleep"),
            investigator("inv-r1", "hold-done:Here is the answer for the new holder"),
            investigator("inv-r2", "hold-done:Here is the answer for the new holder"),
        ],
        1,
        true,
    )
    .await;
    patient(&rig);
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-solo"], ONE, MergeMode::Autopilot, None).await;
    let task = &tasks[0];
    rig.state_where("the solo sleeps while its investigator works", |state| {
        investigator_works(state, &team)
            && state
                .find_task(task)
                .is_some_and(|f| f.member.status() == TaskStatus::Waiting)
    })
    .await;

    let reply = Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Request::Swap(SwapRequest {
                task: task.clone(),
                agent: "glm-1".parse().unwrap(),
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![task.clone()],
            entry: None,
        }
    );
    rig.state_where("glm-1 holds the solo task", |state| {
        state
            .find_task(task)
            .is_some_and(|f| f.member.agent().name() == "glm-1")
    })
    .await;

    std::fs::write(rig.home.root().join("fake-continue"), "").unwrap();
    let messages_file = rig.home.root().join("bus/messages.jsonl");
    rig.wait_for("the answer to the task is on the bus", || {
        std::fs::read_to_string(&messages_file).is_ok_and(|text| answer_to_the_task(&text).is_some())
    })
    .await;
    rig.stop().await.unwrap();

    let answer = answer_to_the_task(&std::fs::read_to_string(&messages_file).unwrap()).unwrap();
    assert_eq!(answer["to"], "glm-1", "{answer}");
}

/// The message of the harness that brings the answer of the investigation to the task that asked, not the bus's own
/// announcement of its end to everybody.
fn answer_to_the_task(messages: &str) -> Option<serde_json::Value> {
    messages
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|message| {
            message["to"] != "all"
                && message["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("Here is the answer for the new holder"))
        })
}

/// Puts on the bus a request of `task` (agent `claude-1`) that names `branch` as the requester's branch.
fn request_naming_branch(rig: &Rig, task: &agent_core::ids::TaskId, branch: &str) {
    let output = Command::new(super::super::fixture::agentbus_binary())
        .args(["inv-add", "--dir"])
        .arg(rig.home.root().join("bus"))
        .args([
            "--from-agent",
            "claude-1",
            "--from-task",
            task.as_str(),
            "--repo",
            "example",
            "--branch",
            branch,
            "--tasks-dir",
        ])
        .arg(rig.home.tasks_dir())
        .args(["--question", "Where is the bug?", "--kind", ""])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

// Rule: the investigator starts at the branch the requester has out, not at a branch name the bus kept from before a
// per-item rename; a name that no longer exists does not stop the daemon (live 07.12: the daemon crash-looped).
#[tokio::test]
async fn a_request_naming_a_branch_that_is_gone_starts_at_the_requesters_branch() {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "sleep"),
            normal("claude-1", "sleep"),
            investigator("inv-r1", "hold"),
            investigator("inv-r2", "hold"),
        ],
        1,
        true,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::NoMerge,
            Some("claude-lead"),
        )
        .await;
    rig.state_where("the member sleeps", |state| {
        state
            .find_task(&tasks[1])
            .is_some_and(|found| found.member.status() == TaskStatus::Waiting)
    })
    .await;

    request_naming_branch(&rig, &tasks[1], "agents/claude-1/renamed-away");

    let inv_task = rig
        .state_where("investigator task is running", |state| {
            state.team(&team).is_some_and(|team_st| {
                team_st
                    .reviewers()
                    .iter()
                    .any(|m| m.role() == Some(Role::Investigator) && m.status() == TaskStatus::Running)
            })
        })
        .await
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .find(|m| m.role() == Some(Role::Investigator))
        .unwrap()
        .task()
        .clone();
    let requester_tip = super::rig::git(&rig.worktree(&tasks[1]), &["rev-parse", "HEAD"]);
    let inv_tip = super::rig::git(&rig.worktree(&inv_task), &["rev-parse", "HEAD"]);
    assert_eq!(inv_tip, requester_tip);

    std::fs::write(rig.worktree(&inv_task).join(".fake-continue"), "").unwrap();
    rig.stop().await.unwrap();
}

// Rule: when neither the requester's worktree nor the bus names a branch with a commit, that one investigation fails
// with a reason and the daemon goes on.
#[tokio::test]
async fn a_request_whose_branch_cannot_be_resolved_fails_and_the_daemon_goes_on() {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "sleep"),
            normal("claude-1", "sleep"),
            investigator("inv-r1", "inv-done:Resolved"),
            investigator("inv-r2", "inv-done:Resolved"),
        ],
        1,
        true,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::NoMerge,
            Some("claude-lead"),
        )
        .await;
    rig.state_where("the member sleeps", |state| {
        state
            .find_task(&tasks[1])
            .is_some_and(|found| found.member.status() == TaskStatus::Waiting)
    })
    .await;
    super::rig::git(&rig.worktree(&tasks[1]), &["checkout", "--quiet", "--detach"]);

    request_naming_branch(&rig, &tasks[1], "agents/claude-1/renamed-away");

    rig.wait_for("the investigation failed", || {
        bus_state(&rig)["investigations"]["1"]["status"] == "failed"
    })
    .await;
    assert_eq!(rig.state().team(&team).unwrap().reviewers().len(), 0);
    // A daemon whose owner failed ends with that error; one that went on stops cleanly.
    rig.stop().await.unwrap();
}

// Rule: a held investigation keeps its requester asleep until its configured answer deadline expires.
#[tokio::test]
async fn a_waiting_member_is_woken_when_its_investigation_runs_out_of_time() {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "hold"),
            normal("claude-1", "inv-add:How to solve this problem?,hold"),
            investigator("inv-r1", "hold-done:Here is the late answer"),
            investigator("inv-r2", "hold-done:Here is the late answer"),
        ],
        1,
        true,
    )
    .await;
    patient(&rig);
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        format!("{config}\n[investigations]\nanswer_minutes = 1440\n"),
    )
    .unwrap();
    rig.start().await;
    let (team, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;
    let state = rig
        .state_where("the member sleeps while its investigator works", |state| {
            investigator_works(state, &team)
                && state.find_task(&tasks[1]).unwrap().member.status() == TaskStatus::Waiting
        })
        .await;
    let started = state.team(&team).unwrap().investigations()[0].started;
    for _ in 0..time::Duration::hours(12).whole_seconds() {
        let _advanced = rig.clock_of().now();
    }
    let asked = rig.clock_of().now();
    rig.wait_for("ten minutes after half the answer period", || {
        rig.clock_of().now() > asked + time::Duration::minutes(10)
    })
    .await;
    assert!(rig.clock_of().now() < started.as_utc() + time::Duration::minutes(1440));
    assert_eq!(bus_state(&rig)["investigations"]["1"]["status"], "running");
    assert_eq!(rig.runs(&tasks[1]), 1);

    rig.advance_history_days(1);
    let prompt = rig.prompt(&tasks[1], 2).await;
    rig.wait_for("the expired investigation is failed", || {
        bus_state(&rig)["investigations"]["1"]["status"] == "failed"
    })
    .await;
    rig.wait_for("the member starts its second run", || rig.runs(&tasks[1]) == 2)
        .await;
    rig.stop().await.unwrap();

    let messages = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap();
    let notices: Vec<serde_json::Value> = messages
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|message| {
            message["text"]
                .as_str()
                .unwrap()
                .starts_with("Investigation #1 failed:")
        })
        .collect();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0]["to"], "claude-1");
    assert_eq!(notices[0]["task"], tasks[1].as_str());
    assert_eq!(
        notices[0]["text"],
        "Investigation #1 failed: no answer in 1440 minutes.\n\nYou must decide yourself, or ask the human in your questions file."
    );
    assert!(prompt.contains("# YOU HAVE BEEN WOKEN UP"), "{prompt}");
    assert_eq!(rig.runs(&tasks[1]), 2);
}
