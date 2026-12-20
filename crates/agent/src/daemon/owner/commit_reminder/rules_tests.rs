//! The rules file of a repository drives the reminder to commit: `[commit_reminder]` of `rules/team-agents.toml`
//! is read for the runs of a task on that repository, not the value of `agents.toml`.

use agent_core::log::LogEvent;
use agent_core::status::TaskStatus;

use super::{chats, daemon_for, logged, looked, repository, until};
use crate::daemon::owner::fixture::{Daemon, agentbus_binary};
use crate::daemon::owner::repo_rules_tests::two_repo_state;
use crate::fixtures::task;
use crate::recorded_worktree;

/// The rules file of the team's repository turns the reminder on at one minute and 300 lines; the global
/// configuration stays at its 30-minute default, so no reminder can come unless the rules file is read.
#[tokio::test]
async fn the_bounds_of_the_reminder_come_from_the_repository_rules() {
    let (mut daemon, worktree) = daemon_for("dirty-hold", "");
    daemon.rules("[commit_reminder]\nlines = 300\nminutes = 1\n");
    daemon.start().await;
    until("the stand-in to leave its work", || worktree.join("dirty.txt").exists()).await;

    daemon.clock.advance(time::Duration::minutes(2));
    until("the reminder from the rules on the bus", || !chats(&daemon).is_empty()).await;
    looked(&daemon).await;
    std::fs::write(worktree.join(".fake-continue"), "").unwrap();
    daemon.status_is(1, TaskStatus::Waiting).await;
    daemon.stop().await.unwrap();

    let reminded = logged(&daemon, LogEvent::CommitReminded);
    assert_eq!(reminded.len(), 1, "one reminder from the rules of the repository");
}

/// A worktree of `repo` for task `n` in the fixture's home, which makes the fake CLI do `scenario`.
fn worktree_in(daemon: &Daemon, repo: &str, n: u32, scenario: &str) -> std::path::PathBuf {
    let repo: agent_core::config::RepoName = repo.parse().unwrap();
    let dir = daemon.home.worktree_dir(&repo, &task(n));
    recorded_worktree::create_on_branch(
        &daemon.home,
        &dir,
        recorded_worktree::FIXTURE_WORK_BRANCH,
        Some(recorded_worktree::FIXTURE_COMMIT_DATE),
        "fixture\n",
    );
    std::fs::write(dir.join(".fake-scenario"), scenario).unwrap();
    dir
}

/// Two repositories in one configuration, the rules file of `team-agents` only: the run of `team-agents` is reminded at
/// its one minute, the run of `other` keeps the global 30 minutes and is not reminded in the two minutes of the test.
#[tokio::test]
async fn the_reminder_of_another_repository_keeps_the_global_bounds() {
    let mut daemon = Daemon::new(&two_repo_state(), Some(agentbus_binary()));
    daemon.append_config("\n[repos.other]\nbase_branch = \"main\"\ngate = [\"true\"]\n");
    daemon.rules("[commit_reminder]\nlines = 300\nminutes = 1\n");
    let mine = daemon.scenario(1, "dirty-hold");
    let theirs = worktree_in(&daemon, "other", 5, "dirty-hold");
    for worktree in [&mine, &theirs] {
        repository(worktree);
        daemon.attach_origin(worktree);
    }
    daemon.start().await;
    until("the stand-in of team-agents to leave its work", || {
        mine.join("dirty.txt").exists()
    })
    .await;
    until("the stand-in of other to leave its work", || {
        theirs.join("dirty.txt").exists()
    })
    .await;

    daemon.clock.advance(time::Duration::minutes(2));
    until("the reminder of team-agents on the bus", || !chats(&daemon).is_empty()).await;
    looked(&daemon).await;
    for worktree in [&mine, &theirs] {
        std::fs::write(worktree.join(".fake-continue"), "").unwrap();
    }
    daemon.status_is(1, TaskStatus::Waiting).await;
    daemon.stop().await.unwrap();

    let reminded = logged(&daemon, LogEvent::CommitReminded);
    assert_eq!(
        reminded.iter().filter(|entry| entry.task() == Some(&task(1))).count(),
        1,
        "team-agents: one reminder"
    );
    assert_eq!(
        reminded.iter().filter(|entry| entry.task() == Some(&task(5))).count(),
        0,
        "other: the global bounds"
    );
}
