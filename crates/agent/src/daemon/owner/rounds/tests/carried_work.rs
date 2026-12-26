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

/// Like [`team`], with the coordinator's runs given by `lead`.
async fn team_led_by(lead: &'static str, member: &'static str) -> (Rig, TeamId, Vec<TaskId>) {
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

/// Publishes only the lead's work, then puts the member's equivalent patch into the merged base.
async fn in_base(done: bool, extra: bool) -> (Rig, TeamId, Vec<TaskId>) {
    let (rig, team, tasks) = team(if done {
        "clean-sleep,clean-held-done:Member,sleep"
    } else {
        "clean-sleep"
    })
    .await;
    let lead = rig.worktree(&tasks[0]);
    let member = rig.worktree(&tasks[1]);
    if !done {
        rig.status_is(&tasks[1], TaskStatus::Waiting).await;
    }
    let member_tip = commit(&member, "member-work.txt");
    if extra {
        commit(&member, "unpublished-work.txt");
    }
    commit(&lead, "lead-work.txt");
    looks(&rig).await;
    read_lead_messages(&rig, &tasks[0]).await;
    std::fs::write(lead.join(".fake-release-2"), "").unwrap();
    rig.item_where("1.1", "the lead's first pull request", |phase| {
        matches!(phase, ItemPhase::InReview { .. })
    })
    .await;
    assert!(matches!(
        rig.state()
            .team(&team)
            .unwrap()
            .item("2.1".parse().unwrap())
            .unwrap()
            .phase(),
        ItemPhase::InProgress { .. }
    ));
    rig.github.merged_by_a_human(1);
    rig.item_where("1.1", "the lead's merge", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    // A separate clone avoids racing the daemon's fetch on shared remote-tracking refs.
    let merged = tempfile::tempdir().unwrap();
    let origin = git(&rig.repo, &["remote", "get-url", "origin"]);
    git(
        merged.path(),
        &["clone", "--no-local", "-q", rig.repo.to_str().unwrap(), "."],
    );
    git(merged.path(), &["config", "user.name", "Test Agent"]);
    git(merged.path(), &["config", "user.email", "agent@example.com"]);
    git(merged.path(), &["remote", "set-url", "origin", &origin]);
    git(merged.path(), &["fetch", "-q", "origin", "main"]);
    git(merged.path(), &["reset", "--hard", "origin/main"]);
    git(merged.path(), &["cherry-pick", &member_tip]);
    assert_ne!(git(merged.path(), &["rev-parse", "HEAD"]), member_tip);
    git(merged.path(), &["push", "-q", "origin", "HEAD:main"]);
    if done {
        std::fs::write(member.join(".fake-release-2"), "").unwrap();
        rig.status_is(&tasks[1], TaskStatus::Waiting).await;
    }
    if !done {
        rig.status_is(&tasks[0], TaskStatus::Waiting).await;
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
    }
    rig.wait_for("the lead's post-merge run", || lead.join(".fake-prompt-3").exists())
        .await;
    looks(&rig).await;
    read_lead_messages(&rig, &tasks[0]).await;
    std::fs::write(lead.join(".fake-release-3"), "").unwrap();
    rig.state_where("the lead's second run to end", |state| {
        let member = state.find_task(&tasks[0]).unwrap().member;
        member.runs().len() >= 3 && member.status() != TaskStatus::Running
    })
    .await;
    looks(&rig).await;
    (rig, team, tasks)
}

#[tokio::test]
async fn a_done_members_equivalent_work_in_base_closes_with_the_teams_merged_pr() {
    let (mut rig, team, tasks) = in_base(true, false).await;
    let state = rig.state();
    rig.stop().await.unwrap();
    let found = state.team(&team).unwrap();
    let item = found.item("2.1".parse().unwrap()).unwrap();
    assert!(
        matches!(item.phase(), ItemPhase::Done { completion: Completion::Merged { pr, .. } } if pr.number.get().get() == 1),
        "{:?}",
        item.phase()
    );
    let round = found.round_of(item.id()).unwrap();
    assert_eq!(round.ended(), Some(RoundEnd::Merged));
    assert_eq!(round.delivered_by().unwrap().number.get().get(), 1);
    assert_eq!(state.escalations().sent_back(&tasks[0]), 0);
    assert_eq!(found.find(&tasks[0]).unwrap().1.runs().len(), 3);
    assert_eq!(rig.github.pulls().len(), 1);
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    assert!(logs.iter().any(|row| row.event() == LogEvent::RoundChanged
        && row.fields().get("change") == Some(&serde_json::json!("delivered_in_base"))
        && row.fields().get("item") == Some(&serde_json::json!("2.1"))
        && row.fields().get("pr") == Some(&serde_json::json!(1))));
}

/// Publishes only item 1.1, optionally merging the working member's exact branch commits first.
async fn same_commits_in_merged_pr(carry: bool) -> (Rig, TeamId, Vec<TaskId>) {
    let (mut rig, team, tasks) = team("clean-sleep,clean-held-done:Member,sleep").await;
    let lead = rig.worktree(&tasks[0]);
    let member = rig.worktree(&tasks[1]);
    commit(&lead, "lead-work.txt");
    if carry {
        let tip = commit(&member, "member-work.txt");
        git(&lead, &["merge", "--no-ff", "-m", "Merge member work", &tip]);
    }
    looks(&rig).await;
    read_lead_messages(&rig, &tasks[0]).await;
    std::fs::write(lead.join(".fake-release-2"), "").unwrap();
    rig.item_where("1.1", "the lead's first pull request", |phase| {
        matches!(phase, ItemPhase::InReview { .. })
    })
    .await;
    let state = rig.state();
    let phase = state.team(&team).unwrap().item("2.1".parse().unwrap()).unwrap().phase();
    assert!(matches!(phase, ItemPhase::InProgress { .. }), "{phase:?}");
    rig.github.merged_by_a_human(1);
    rig.item_where("1.1", "the lead's merge", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    // Shutdown waits for the current owner turn, including post-merge fetching and carried-item completion.
    rig.stop().await.unwrap();
    (rig, team, tasks)
}

#[tokio::test]
async fn same_commits_carried_by_a_merged_pr_close_the_other_item_without_another_round() {
    let (rig, team, tasks) = same_commits_in_merged_pr(true).await;
    let state = rig.state();
    let found = state.team(&team).unwrap();
    let item = found.item("2.1".parse().unwrap()).unwrap();
    assert!(
        matches!(item.phase(), ItemPhase::Done { completion: Completion::Merged { pr, .. } } if pr.number.get().get() == 1),
        "{:?}",
        item.phase()
    );
    let rounds: Vec<_> = found
        .rounds()
        .iter()
        .filter(|round| round.item() == Some(item.id()))
        .collect();
    assert_eq!(rounds.len(), 1);
    assert_eq!(rounds[0].ended(), Some(RoundEnd::Merged));
    assert_eq!(rounds[0].delivered_by().unwrap().number.get().get(), 1);
    assert_eq!(rig.github.pulls().len(), 1);
    assert_eq!(state.escalations().sent_back(&tasks[0]), 0);
}

#[tokio::test]
async fn same_commits_at_an_untouched_fork_point_leave_the_other_item_in_progress() {
    let (rig, team, tasks) = same_commits_in_merged_pr(false).await;
    let state = rig.state();
    let found = state.team(&team).unwrap();
    let item = found.item("2.1".parse().unwrap()).unwrap();
    assert!(matches!(item.phase(), ItemPhase::InProgress { .. }));
    let round = found.round_of(item.id()).unwrap();
    assert!(round.is_open());
    assert_eq!(round.delivered_by(), None);
    assert_eq!(rig.github.pulls().len(), 1);
    assert_eq!(state.escalations().sent_back(&tasks[0]), 0);
}

#[tokio::test]
async fn a_sleeping_members_equivalent_work_in_base_stays_open_without_send_backs() {
    let (mut rig, team, tasks) = in_base(false, false).await;
    let state = rig.state();
    rig.stop().await.unwrap();
    let found = state.team(&team).unwrap();
    let round = found.round_of("2.1".parse().unwrap()).unwrap();
    assert!(round.is_open());
    assert_eq!(round.delivered_by(), None);
    assert!(matches!(
        found.item("2.1".parse().unwrap()).unwrap().phase(),
        ItemPhase::InProgress { .. }
    ));
    assert_eq!(state.escalations().sent_back(&tasks[0]), 0);
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    assert!(logs.iter().any(|row| row.event() == LogEvent::ChecksDecided
        && row.fields().get("outcome") == Some(&serde_json::json!("waits_for_member"))));
}

#[tokio::test]
async fn a_done_member_with_one_own_commit_is_not_closed_as_in_base() {
    let (mut rig, team, _) = in_base(true, true).await;
    let state = rig.state();
    rig.stop().await.unwrap();
    let found = state.team(&team).unwrap();
    let round = found.round_of("2.1".parse().unwrap()).unwrap();
    assert!(round.is_open());
    assert_eq!(round.delivered_by(), None);
    assert!(matches!(
        found.item("2.1".parse().unwrap()).unwrap().phase(),
        ItemPhase::InProgress { .. }
    ));
}

/// Asks the daemon for `command` and expects it applied.
async fn applied(rig: &Rig, command: Command) {
    let reply = Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(Client::Cli, command)
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
}

// Rule: a member's item whose round a stop of the team abandoned is not closed as already in the base: the lead that
// alone is resumed ends DONE, and the daemon goes on, also after a restart, with the item in progress.
#[tokio::test]
async fn an_item_whose_round_a_team_stop_abandoned_is_not_closed_and_the_daemon_goes_on() {
    let (mut rig, team, tasks) = team_led_by(
        "clean-sleep,clean-held-done:First,clean-held-done:Second,clean-held-done:Third,\
         clean-held-done:Fourth,clean-held-done:Fifth,sleep",
        "clean-sleep,clean-held-done:Member,sleep",
    )
    .await;
    let lead = rig.worktree(&tasks[0]);
    let member = rig.worktree(&tasks[1]);
    let member_tip = commit(&member, "member-work.txt");
    commit(&lead, "lead-work.txt");
    looks(&rig).await;
    read_lead_messages(&rig, &tasks[0]).await;
    std::fs::write(lead.join(".fake-release-2"), "").unwrap();
    rig.item_where("1.1", "the lead's first pull request", |phase| {
        matches!(phase, ItemPhase::InReview { .. })
    })
    .await;
    rig.github.merged_by_a_human(1);
    rig.item_where("1.1", "the lead's merge", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    // A separate clone avoids racing the daemon's fetch on shared remote-tracking refs.
    let merged = tempfile::tempdir().unwrap();
    let origin = git(&rig.repo, &["remote", "get-url", "origin"]);
    git(
        merged.path(),
        &["clone", "--no-local", "-q", rig.repo.to_str().unwrap(), "."],
    );
    git(merged.path(), &["config", "user.name", "Test Agent"]);
    git(merged.path(), &["config", "user.email", "agent@example.com"]);
    git(merged.path(), &["remote", "set-url", "origin", &origin]);
    git(merged.path(), &["fetch", "-q", "origin", "main"]);
    git(merged.path(), &["reset", "--hard", "origin/main"]);
    git(merged.path(), &["cherry-pick", &member_tip]);
    git(merged.path(), &["push", "-q", "origin", "HEAD:main"]);
    std::fs::write(member.join(".fake-release-2"), "").unwrap();
    rig.status_is(&tasks[1], TaskStatus::Waiting).await;
    rig.wait_for("the lead's post-merge run", || lead.join(".fake-prompt-3").exists())
        .await;
    applied(
        &rig,
        Command::Stop(ControlRequest {
            target: Target::Team(team.clone()),
        }),
    )
    .await;
    rig.state_where("the stopped round of 2.1", |state| {
        state
            .team(&team)
            .unwrap()
            .round_of("2.1".parse().unwrap())
            .is_some_and(|round| !round.is_open())
    })
    .await;
    rig.status_is(&tasks[0], TaskStatus::Stopped).await;
    applied(
        &rig,
        Command::Resume(ControlRequest {
            target: Target::Task(tasks[0].clone()),
        }),
    )
    .await;
    for run in 4..=5 {
        rig.wait_for("the resumed lead's run", || {
            lead.join(format!(".fake-prompt-{run}")).exists()
        })
        .await;
        looks(&rig).await;
        read_lead_messages(&rig, &tasks[0]).await;
        std::fs::write(lead.join(format!(".fake-release-{run}")), "").unwrap();
    }
    rig.wait_for("the lead sent back after its second DONE", || {
        lead.join(".fake-prompt-6").exists()
    })
    .await;
    looks(&rig).await;
    let state = rig.state();
    rig.stop().await.unwrap();
    rig.start().await;
    looks(&rig).await;
    rig.stop().await.unwrap();

    let found = state.team(&team).unwrap();
    assert!(matches!(
        found.item("2.1".parse().unwrap()).unwrap().phase(),
        ItemPhase::InProgress { .. }
    ));
    let round = found.round_of("2.1".parse().unwrap()).unwrap();
    assert_eq!(round.ended(), Some(RoundEnd::Abandoned));
    assert_eq!(round.delivered_by(), None);
}

/// Publishes a lead's three-item contribution with one working and one pending companion.
async fn description_merge(extra: bool, file: &str) -> (Rig, TeamId) {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "clean-sleep,clean-held-done:First,sleep"),
            normal("claude-1", "clean-sleep"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let list = format!(
        "{}\n3. Third\nDepends on: 1\n[ ] 3.1 Three\n",
        PARALLEL.replace("    Do one.", "    Do one.\nTier: investigator")
    );
    let (team, tasks) = rig
        .run(&["inv-lead", "claude-1"], &list, MergeMode::NoMerge, Some("inv-lead"))
        .await;
    for task in &tasks {
        rig.status_is(task, TaskStatus::Waiting).await;
    }
    rig.stop().await.unwrap();
    let lead = rig.worktree(&tasks[0]);
    let branch = format!("agents/inv-lead/{}", tasks[0]);
    git(&lead, &["branch", "-m", &branch]);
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
    if extra {
        commit(&rig.worktree(&tasks[1]), "unmerged-member.txt");
    }
    rig.start().await;
    applied(
        &rig,
        Command::Renew(ControlRequest {
            target: Target::Task(tasks[0].clone()),
        }),
    )
    .await;
    rig.wait_for("the held description delivery", || lead.join(".fake-prompt-2").exists())
        .await;
    commit(&lead, "all-three-items.txt");
    std::fs::write(
        rig.home.task_dir(&tasks[0]).join(file),
        "## What and why\n\n- Item 1.1: First.\n- Item 2.1: Second.\n- Item 3.1: Third.\n",
    )
    .unwrap();
    // A different item's contribution must never override this publication's claims.
    std::fs::write(
        rig.home.task_dir(&tasks[0]).join("description-2.1.md"),
        "## What and why\n\nNo other items delivered.\n",
    )
    .unwrap();
    if file != "description.md" {
        std::fs::write(
            rig.home.task_dir(&tasks[0]).join("description.md"),
            "## What and why\n\nLegacy description with no claims.\n",
        )
        .unwrap();
    }
    looks(&rig).await;
    read_lead_messages(&rig, &tasks[0]).await;
    std::fs::write(lead.join(".fake-release-2"), "").unwrap();
    rig.item_where("1.1", "the description's publication", |phase| {
        matches!(phase, ItemPhase::InReview { .. })
    })
    .await;
    assert!(rig.github.pulls()[0].body.contains("- Item 3.1: Third."));
    rig.github.merged_by_a_human(1);
    rig.item_where("1.1", "the description's merged publication", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    rig.stop().await.unwrap();
    (rig, team)
}

#[tokio::test]
async fn description_named_working_and_pending_items_close_with_one_merged_pr() {
    let (rig, team) = description_merge(false, "description.md").await;
    let state = rig.state();
    let found = state.team(&team).unwrap();
    for id in ["1.1", "2.1", "3.1"] {
        let item = found.item(id.parse().unwrap()).unwrap();
        assert!(
            matches!(item.phase(), ItemPhase::Done { completion: Completion::Merged { pr, .. } }
            if pr.number.get().get() == 1),
            "{id}: {:?}",
            item.phase()
        );
    }
    assert_eq!(found.rounds().len(), 3);
    assert!(
        found
            .rounds()
            .iter()
            .all(|round| round.ended() == Some(RoundEnd::Merged))
    );
    assert_eq!(rig.github.pulls().len(), 1);
}

#[tokio::test]
async fn description_named_item_with_unpublished_work_stays_open() {
    let (rig, team) = description_merge(true, "description.md").await;
    let state = rig.state();
    let found = state.team(&team).unwrap();
    let item = found.item("2.1".parse().unwrap()).unwrap();
    assert!(
        !matches!(item.phase(), ItemPhase::Done { .. }),
        "2.1 has a commit outside the base and must stay open: {:?}",
        item.phase()
    );
    assert!(matches!(
        found.item("3.1".parse().unwrap()).unwrap().phase(),
        ItemPhase::Done {
            completion: Completion::Merged { .. }
        }
    ));
    assert_eq!(rig.github.pulls().len(), 1);
}

#[tokio::test]
async fn description_claims_use_the_published_items_file() {
    let (rig, team) = description_merge(false, "description-1.1.md").await;
    let state = rig.state();
    let found = state.team(&team).unwrap();
    for id in ["2.1", "3.1"] {
        assert!(matches!(found.item(id.parse().unwrap()).unwrap().phase(),
            ItemPhase::Done { completion: Completion::Merged { pr, .. } }
            if pr.number.get().get() == 1));
    }
    assert_eq!(found.rounds().len(), 3);
    assert_eq!(rig.github.pulls().len(), 1);
}

/// Like `description_merge`, but the working companion's branch is moved back to the fork point before the merge, so
/// that it has no commit outside the base and sits on the base's first-parent line.
async fn description_merge_with_member_at_fork_point() -> (Rig, TeamId) {
    let (extra, file) = (true, "description.md");
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "clean-sleep,clean-held-done:First,sleep"),
            normal("claude-1", "clean-sleep"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let list = format!(
        "{}\n3. Third\nDepends on: 1\n[ ] 3.1 Three\n",
        PARALLEL.replace("    Do one.", "    Do one.\nTier: investigator")
    );
    let (team, tasks) = rig
        .run(&["inv-lead", "claude-1"], &list, MergeMode::NoMerge, Some("inv-lead"))
        .await;
    for task in &tasks {
        rig.status_is(task, TaskStatus::Waiting).await;
    }
    rig.stop().await.unwrap();
    let lead = rig.worktree(&tasks[0]);
    let branch = format!("agents/inv-lead/{}", tasks[0]);
    git(&lead, &["branch", "-m", &branch]);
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
    if extra {
        commit(&rig.worktree(&tasks[1]), "unmerged-member.txt");
    }
    rig.start().await;
    applied(
        &rig,
        Command::Renew(ControlRequest {
            target: Target::Task(tasks[0].clone()),
        }),
    )
    .await;
    rig.wait_for("the held description delivery", || lead.join(".fake-prompt-2").exists())
        .await;
    commit(&lead, "all-three-items.txt");
    std::fs::write(
        rig.home.task_dir(&tasks[0]).join(file),
        "## What and why\n\n- Item 1.1: First.\n- Item 2.1: Second.\n- Item 3.1: Third.\n",
    )
    .unwrap();
    // A different item's contribution must never override this publication's claims.
    std::fs::write(
        rig.home.task_dir(&tasks[0]).join("description-2.1.md"),
        "## What and why\n\nNo other items delivered.\n",
    )
    .unwrap();
    if file != "description.md" {
        std::fs::write(
            rig.home.task_dir(&tasks[0]).join("description.md"),
            "## What and why\n\nLegacy description with no claims.\n",
        )
        .unwrap();
    }
    looks(&rig).await;
    read_lead_messages(&rig, &tasks[0]).await;
    std::fs::write(lead.join(".fake-release-2"), "").unwrap();
    rig.item_where("1.1", "the description's publication", |phase| {
        matches!(phase, ItemPhase::InReview { .. })
    })
    .await;
    assert!(rig.github.pulls()[0].body.contains("- Item 3.1: Third."));
    git(&rig.worktree(&tasks[1]), &["reset", "--hard", "HEAD~1"]);
    rig.github.merged_by_a_human(1);
    rig.item_where("1.1", "the description's merged publication", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    rig.stop().await.unwrap();
    (rig, team)
}

#[tokio::test]
async fn description_named_item_whose_branch_has_no_commit_outside_the_base_closes_with_the_pr() {
    let (rig, team) = description_merge_with_member_at_fork_point().await;
    let state = rig.state();
    let found = state.team(&team).unwrap();
    for id in ["1.1", "2.1", "3.1"] {
        let item = found.item(id.parse().unwrap()).unwrap();
        assert!(
            matches!(item.phase(), ItemPhase::Done { completion: Completion::Merged { pr, .. } }
            if pr.number.get().get() == 1),
            "{id}: {:?}",
            item.phase()
        );
    }
    assert_eq!(found.rounds().len(), 3);
    assert_eq!(rig.github.pulls().len(), 1);
}

#[tokio::test]
async fn carried_and_named_pending_items_retain_the_publishers_merge_receipt() {
    let (rig, team) = description_merge(false, "description.md").await;
    let state = rig.state();
    let found = state.team(&team).unwrap();
    let receipt = found
        .item("1.1".parse().unwrap())
        .unwrap()
        .phase()
        .merge_receipt()
        .unwrap();
    for id in ["2.1", "3.1"] {
        let item = found.item(id.parse().unwrap()).unwrap();
        assert_eq!(item.phase().merge_receipt(), Some(receipt.clone()), "{id}");
        assert_eq!(
            serde_json::to_value(found.round_of(item.id()).unwrap()).unwrap()["merge_receipt"],
            serde_json::to_value(&receipt).unwrap(),
            "{id}"
        );
    }
}

#[tokio::test]
async fn an_exact_carried_branch_retains_the_publishers_merge_receipt() {
    let (rig, team, _) = same_commits_in_merged_pr(true).await;
    let state = rig.state();
    let found = state.team(&team).unwrap();
    let receipt = found
        .item("1.1".parse().unwrap())
        .unwrap()
        .phase()
        .merge_receipt()
        .unwrap();
    let item = found.item("2.1".parse().unwrap()).unwrap();
    assert_eq!(item.phase().merge_receipt(), Some(receipt.clone()));
    let round = found.round_of(item.id()).unwrap();
    assert_eq!(
        serde_json::to_value(round).unwrap()["merge_receipt"],
        serde_json::to_value(receipt).unwrap()
    );
}

#[tokio::test]
async fn an_item_delivered_from_the_base_retains_the_known_merge_receipt() {
    let (mut rig, team, _) = in_base(true, false).await;
    let state = rig.state();
    rig.stop().await.unwrap();
    let found = state.team(&team).unwrap();
    let receipt = found
        .item("1.1".parse().unwrap())
        .unwrap()
        .phase()
        .merge_receipt()
        .unwrap();
    let item = found.item("2.1".parse().unwrap()).unwrap();
    assert_eq!(item.phase().merge_receipt(), Some(receipt.clone()));
    let round = found.round_of(item.id()).unwrap();
    assert_eq!(
        serde_json::to_value(round).unwrap()["merge_receipt"],
        serde_json::to_value(receipt).unwrap()
    );
}
