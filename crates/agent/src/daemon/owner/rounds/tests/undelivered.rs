//! A done lead waits for unfinished members and integrates finished branches before publication.

use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_core::protocol::{Client, Command, ControlRequest, Reply, StatusRequest, Target};
use agent_core::state::{ItemPhase, MergeMode};
use agent_core::status::TaskStatus;
use agent_runtime::history::Reader;

use super::rig::{ONE, Rig, investigator, normal};
use crate::client::Connection;

/// A held first lead run lets the member finish before publication is considered.
async fn team(lead: &'static str, member: &'static str) -> (Rig, Vec<TaskId>) {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", lead),
            normal("claude-1", member),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            &ONE.replace("1. First", "2. First").replace("1.1", "2.1"),
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;
    rig.status_is(&tasks[1], TaskStatus::Waiting).await;
    let tree = rig.worktree(&tasks[0]);
    rig.wait_for("the held lead", || tree.join(".fake-prompt-1").exists())
        .await;
    looks(&rig).await;
    read_lead_messages(&rig, &tasks[0]).await;
    std::fs::write(tree.join(".fake-release-1"), "").unwrap();
    (rig, tasks)
}

/// A held lead consumes the member's completion notice before reporting its own delivery.
async fn read_lead_messages(rig: &Rig, task: &TaskId) {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt as _;

    let state = rig.state();
    let team = state.find_task(task).unwrap().team.id();
    let mut child = tokio::process::Command::new(super::super::fixture::agentbus_binary())
        .args([
            "serve",
            "--agent",
            "inv-lead",
            "--task",
            task.as_str(),
            "--team",
            team.as_str(),
            "--dir",
        ])
        .arg(rig.home.root().join("bus"))
        .arg("--home")
        .arg(rig.home.root())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"read_messages\",\"arguments\":{}}}\n",
    ).await.unwrap();
    let output = child.wait_with_output().await.unwrap();
    assert!(output.status.success(), "{output:?}");
    let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["result"]["isError"], false, "{reply}");
}

/// Makes three requests between owner turns so pending publication decisions have been considered.
async fn looks(rig: &Rig) {
    for _ in 0..3 {
        let reply = Connection::connect(&rig.home.socket_file())
            .await
            .unwrap()
            .request(Client::Cli, Command::Status(StatusRequest { target: None }))
            .await
            .unwrap();
        assert!(matches!(reply, Reply::Teams { .. }), "{reply:?}");
    }
}

#[tokio::test]
async fn a_done_lead_waits_without_send_backs_for_an_undelivered_member_once_per_run() {
    let (mut rig, tasks) = team("clean-held-done:Finished,sleep", "clean-sleep").await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    looks(&rig).await;
    rig.stop().await.unwrap();

    let state = rig.state();
    assert_eq!(rig.github.calls("POST", "/repos/octo/example/pulls").len(), 0);
    assert_eq!(state.find_task(&tasks[0]).unwrap().member.runs().len(), 1);
    assert_eq!(state.escalations().sent_back(&tasks[0]), 0);
    assert!(!state.escalations().is_held(&tasks[0]));
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let waits: Vec<_> = logs
        .iter()
        .filter(|row| {
            row.event() == LogEvent::ChecksDecided
                && row.fields().get("outcome").and_then(|value| value.as_str()) == Some("waits_for_member")
        })
        .collect();
    assert_eq!(waits.len(), 1, "{waits:?}");
    assert_eq!(waits[0].task(), Some(&tasks[0]));
    assert_eq!(waits[0].fields().get("item"), Some(&serde_json::json!("2.1")));
    assert_eq!(
        waits[0].fields().get("member"),
        Some(&serde_json::json!(tasks[1].as_str()))
    );
}

#[tokio::test]
async fn a_new_lead_run_rearms_the_notice_for_the_same_undelivered_item() {
    let (mut rig, tasks) = team("clean-held-done:Finished,clean-done:Finished,sleep", "clean-sleep").await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    looks(&rig).await;
    assert_eq!(rig.state().escalations().sent_back(&tasks[0]), 0);
    let reply = Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Renew(ControlRequest {
                target: Target::Task(tasks[0].clone()),
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
    rig.state_where("the second lead run ended", |state| {
        let member = state.find_task(&tasks[0]).unwrap().member;
        member.status() == TaskStatus::Waiting && member.runs().len() == 2
    })
    .await;
    looks(&rig).await;
    rig.stop().await.unwrap();

    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    assert_eq!(
        logs.iter()
            .filter(|row| row.event() == LogEvent::ChecksDecided
                && row.fields().get("outcome").and_then(|value| value.as_str()) == Some("waits_for_member"))
            .count(),
        2
    );
}

#[tokio::test]
async fn a_done_member_on_an_unmerged_branch_is_told_to_the_lead_instead_of_no_commit() {
    let (mut rig, tasks) = team("clean-held-done:Finished,sleep", "work").await;
    let prompt = rig.prompt(&tasks[0], 2).await;
    rig.stop().await.unwrap();

    let state = rig.state();
    let item = state
        .find_task(&tasks[0])
        .unwrap()
        .team
        .item("2.1".parse().unwrap())
        .unwrap();
    let branch = match item.phase() {
        ItemPhase::InProgress { branch, .. } => branch,
        other => panic!("the item must await integration: {other:?}"),
    };
    assert!(prompt.contains(branch.as_str()), "{prompt}");
    assert!(!prompt.contains("no commit of its own"), "{prompt}");
    assert_eq!(state.escalations().sent_back(&tasks[0]), 1);
}

#[tokio::test]
async fn an_undelivered_member_can_finish_and_be_published_after_the_lead_integrates_it() {
    let (mut rig, tasks) = team("clean-held-done:Finished,integrate,sleep", "clean-sleep,work").await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    looks(&rig).await;
    assert_eq!(rig.state().escalations().sent_back(&tasks[0]), 0);

    let reply = Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Renew(ControlRequest {
                target: Target::Task(tasks[1].clone()),
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
    rig.item_where("2.1", "published after member delivery", |phase| {
        matches!(phase, ItemPhase::InReview { .. })
    })
    .await;
    rig.stop().await.unwrap();

    assert_eq!(rig.github.calls("POST", "/repos/octo/example/pulls").len(), 1);
    let pulls = rig.github.pulls();
    assert!(pulls[0].body.contains("2.1"), "{:?}", pulls[0]);
}
