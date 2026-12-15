//! Conflict snapshots survive remote deletion until the next cycle, which must report the failed read.

use agent_core::protocol::{AnswerRequest, Client, Command};
use agent_core::state::{ItemPhase, MergeConflict, MergeMode};
use agent_core::status::TaskStatus;

use super::fake_github::MergeAnswer;
use super::rig::{ONE, Rig, git, investigator, normal};
use crate::client::Connection;
use crate::daemon::owner::fixture::{answers, n};

#[tokio::test]
async fn deleting_the_remote_base_finishes_the_snapshot_then_accounts_the_next_cycle_failure() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,merge-base,ask-here,work"),
            investigator("inv-r1", "verify:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "verify:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        format!("{config}\n[merge]\nconflict_passes = 1\ninvestigator_pass = false\n\n[publish]\ntries = 0\n"),
    )
    .unwrap();
    let transport = configure_transport(&rig);
    rig.github.answer_merges(MergeAnswer::Refuse(405));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let task = &tasks[0];
    let item_id = "1.1".parse().unwrap();
    let state = rig
        .state_where("first snapshot is held while the conflict CLI waits", |state| {
            state
                .team(&team)
                .unwrap()
                .item(item_id)
                .is_some_and(|item| matches!(item.merge_conflict(), Some(MergeConflict::MergingBase { .. })))
        })
        .await;
    let approved = state
        .team(&team)
        .unwrap()
        .item(item_id)
        .unwrap()
        .conflict_approved_head()
        .unwrap()
        .clone();
    std::fs::write(rig.repo.join("base-file.txt"), "server advanced\n").unwrap();
    git(&rig.repo, &["add", "base-file.txt"]);
    git(&rig.repo, &["commit", "-qm", "Advance the server"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    // The owner pushes the merged tip after the CLI fetched the new base. The
    // original snapshot remains readable even though its remote branch disappears.
    let hook = transport.join("hooks/post-receive");
    let mirror = std::fs::read_to_string(&hook).unwrap();
    std::fs::write(
        &hook,
        format!(
            "{mirror}git --git-dir='{}' update-ref -d refs/heads/main\n",
            transport.display()
        ),
    )
    .unwrap();
    std::fs::write(rig.worktree(task).join(".fake-base-ready"), "").unwrap();
    let state = rig
        .state_where("the completed cycle asks about its exhausted pass", |state| {
            state.find_task(task).unwrap().member.status() == TaskStatus::Questions
        })
        .await;
    let item = state.team(&team).unwrap().item(item_id).unwrap();
    assert_eq!(item.publish_question(), None);
    assert_eq!(item.merge_passes(), 1);
    assert_eq!(item.conflict_accounted_head(), Some(&approved));
    assert!(matches!(item.merge_conflict(), Some(MergeConflict::AskingHuman { .. })));
    assert!(!matches!(item.phase(), ItemPhase::Done { .. }));

    let next_approved = item.conflict_approved_head().unwrap().clone();
    Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Answer(AnswerRequest {
                task: task.clone(),
                number: n(1),
                answers: answers(&[(1, "ok")]),
            }),
        )
        .await
        .unwrap();
    let state = rig
        .state_where("the next cycle reports its unavailable remote base", |state| {
            state
                .team(&team)
                .unwrap()
                .item(item_id)
                .unwrap()
                .publish_question()
                .is_some()
        })
        .await;
    let item = state.team(&team).unwrap().item(item_id).unwrap();
    assert_eq!(item.publish_tries(), 1);
    assert_eq!(item.merge_passes(), 2);
    assert_eq!(item.conflict_accounted_head(), Some(&next_approved));
    assert_eq!(item.conflict_refunded_head(), None);
    assert_eq!(state.find_task(task).unwrap().member.status(), TaskStatus::Questions);
    rig.stop().await.unwrap();
}

/// Separates the Git transport from the fake API, mirroring published heads for API responses.
fn configure_transport(rig: &Rig) -> std::path::PathBuf {
    // Keep the fake GitHub API's repository intact when the Git transport loses its base.
    let transport = rig.repo.parent().unwrap().join("transport/octo/example.git");
    std::fs::create_dir_all(transport.parent().unwrap()).unwrap();
    git(
        &rig.repo,
        &[
            "clone",
            "-q",
            "--bare",
            rig.origin.to_str().unwrap(),
            transport.to_str().unwrap(),
        ],
    );
    git(&rig.repo, &["remote", "set-url", "origin", transport.to_str().unwrap()]);
    let hook = transport.join("hooks/post-receive");
    let mirror = format!(
        "#!/bin/sh\nset -eu\nwhile read -r old new name; do\n  git --git-dir='{}' fetch -q '{}' \"$new:$name\"\ndone\n",
        rig.origin.display(),
        transport.display()
    );
    std::fs::write(&hook, &mirror).unwrap();
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    transport
}
