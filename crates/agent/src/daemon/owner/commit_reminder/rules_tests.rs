//! The rules file of a repository drives the reminder to commit: `[commit_reminder]` of `rules/team-agents.toml`
//! is read for the runs of a task on that repository, not the value of `agents.toml`.

use agent_core::log::LogEvent;
use agent_core::status::TaskStatus;

use super::tests::{chats, daemon_for, logged, looked, until};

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
