//! Equivalent commits carry member items into publications and finish already-merged work.

use std::path::Path;

use agent_core::ids::{TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::protocol::{Client, Command, ControlRequest, Reply, StatusRequest, Target};
use agent_core::state::{Completion, ItemPhase, MergeMode, RoundEnd};
use agent_core::status::TaskStatus;
use agent_runtime::history::Reader;

use super::rig::{PARALLEL, Rig, git, investigator, normal, open_store};
use crate::client::Connection;

/// Commits a distinct patch while the fake CLI holds its run for the test.
fn commit(tree: &Path, file: &str) -> String {
    std::fs::write(tree.join(file), format!("{file}\n")).unwrap();
    git(tree, &["add", file]);
    git(tree, &["commit", "-q", "-m", file]);
    git(tree, &["rev-parse", "HEAD"])
}

/// A held coordinator lets the test choose exactly what the first publication contains.
async fn team(member: &'static str) -> (Rig, TeamId, Vec<TaskId>) {
    let mut rig = Rig::new(
        &[
            investigator(
                "inv-lead",
                "clean-sleep,clean-held-done:First,clean-held-done:Second,sleep",
            ),
            normal("claude-1", member),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            &PARALLEL.replace("    Do one.", "    Do one.\nTier: investigator"),
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;
    for task in &tasks {
        rig.status_is(task, TaskStatus::Waiting).await;
    }
    rig.stop().await.unwrap();
    // Existing teams can have the coordinator's first item on the integration branch.
    // Restore that persisted assignment to reproduce the publication that lost member items.
    let branch = format!("agents/inv-lead/{}", tasks[0]);
    git(&rig.worktree(&tasks[0]), &["branch", "-m", &branch]);
    let store = open_store(&rig).await;
    let mut state = store.load().await.unwrap();
    state
        .team_mut(&team)
        .unwrap()
        .item_mut("1.1".parse().unwrap())
        .unwrap()
        .reassign("inv-lead".parse().unwrap(), branch.parse().unwrap())
        .unwrap();
    store.save(&state).await.unwrap();
    drop(store);
    rig.start().await;
    for task in &tasks {
        if task == &tasks[1] && member == "clean-sleep" {
            continue;
        }
        let reply = Connection::connect(&rig.home.socket_file())
            .await
            .unwrap()
            .request(
                Client::Cli,
                Command::Renew(ControlRequest {
                    target: Target::Task(task.clone()),
                }),
            )
            .await
            .unwrap();
        assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
        let tree = rig.worktree(task);
        rig.wait_for("the held delivery prompt", || tree.join(".fake-prompt-2").exists())
            .await;
    }
    (rig, team, tasks)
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

/// Forces owner turns before inspecting an idle publication decision.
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
async fn a_publication_lists_a_members_equivalent_commit_with_the_leads_item() {
    let (mut rig, team, tasks) = team("clean-sleep,clean-held-done:Member,sleep").await;
    let lead = rig.worktree(&tasks[0]);
    let member = rig.worktree(&tasks[1]);
    let member_tip = commit(&member, "member-work.txt");
    commit(&lead, "lead-work.txt");
    git(&lead, &["cherry-pick", &member_tip]);
    assert_ne!(git(&lead, &["rev-parse", "HEAD"]), member_tip);
    std::fs::write(member.join(".fake-release-2"), "").unwrap();
    rig.status_is(&tasks[1], TaskStatus::Waiting).await;
    looks(&rig).await;
    read_lead_messages(&rig, &tasks[0]).await;
    std::fs::write(lead.join(".fake-release-2"), "").unwrap();
    let state = rig
        .state_where("both items in the same publication", |state| {
            matches!(
                state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap().phase(),
                ItemPhase::InReview { .. }
            )
        })
        .await;
    rig.stop().await.unwrap();
    let found = state.team(&team).unwrap();
    for id in ["1.1", "2.1"] {
        assert!(
            matches!(found.item(id.parse().unwrap()).unwrap().phase(), ItemPhase::InReview { pr, .. } if pr.number.get().get() == 1),
            "{id}: {:?}",
            found.item(id.parse().unwrap()).unwrap().phase()
        );
    }
    assert_eq!(rig.github.pulls().len(), 1);
    let pull = &rig.github.pulls()[0];
    assert!(pull.body.contains("1.1"), "{}", pull.body);
    assert!(pull.body.contains("2.1"), "{}", pull.body);
}

