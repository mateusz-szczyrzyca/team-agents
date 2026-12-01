//! A team on a list without items that closes with commits on its lead's branch tells the human: nothing publishes that
//! work, so the branch and the lead's worktree are kept and a notification and a log record say so.

use std::fmt::Write as _;

use agent_core::ids::{TaskId, TeamId};
use agent_core::log::{LogEntry, LogEvent};
use agent_core::state::{MergeMode, RoundEnd};
use agent_core::status::TaskStatus;
use agent_runtime::history::Reader;

use super::rig::{Rig, git, investigator, normal};

/// The list of the tests: a text with no item in it.
const NO_ITEMS: &str = "Explain the layout.\n";

/// What the notification of the human starts with, whatever the work was.
const TITLE: &str = "Work of a list without items is not published";

/// A solo lead whose run runs `script` in its worktree and ends DONE.
async fn rig_with(script: &str) -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "script:work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("work.sh"), script).unwrap();
    rig
}

/// A script that commits `count` files and nothing more.
fn commits(count: u32) -> String {
    let mut script = String::from("set -eu\n");
    for number in 1..=count {
        write!(
            script,
            "printf 'work {number}\\n' > work-{number}.txt\ngit add work-{number}.txt\n\
             git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -qm 'Work {number}'\n"
        )
        .unwrap();
    }
    script
}

/// The records of the daemon's log about unpublished work.
fn records(rig: &Rig) -> Vec<LogEntry> {
    Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event() == LogEvent::ItemlessWorkUnpublished)
        .collect()
}

/// The notifications of the human that are about unpublished work.
fn notices(rig: &Rig) -> Vec<String> {
    rig.notifications()
        .into_iter()
        .filter(|text| text.contains(TITLE))
        .collect()
}

/// The branch the lead of `task` works on.
fn branch_of(task: &TaskId) -> String {
    format!("agents/claude-1/{task}")
}

/// Runs the lead to its end and waits for the team to close.
async fn closed(rig: &Rig, team: &TeamId, task: &TaskId) {
    rig.status_is(task, TaskStatus::Done).await;
    rig.wait_for("the notification that the team is finished", || {
        rig.notifications().iter().any(|text| text.contains("is finished"))
    })
    .await;
    rig.state_where("the round to be abandoned", |state| {
        state.team(team).is_some_and(|found| {
            found
                .rounds()
                .iter()
                .all(|round| round.ended() == Some(RoundEnd::Abandoned))
        })
    })
    .await;
}

/// Produces the event through the real close of a team on a list without items, with its level and scope ids checked,
/// and records it in `observed` for the log-coverage tests.
pub(super) async fn record_itemless_work_unpublished(observed: &mut std::collections::BTreeSet<LogEvent>) {
    let mut rig = rig_with(&commits(1)).await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], NO_ITEMS, MergeMode::Autopilot, None).await;
    closed(&rig, &team, &tasks[0]).await;
    rig.stop().await.unwrap();
    let records = records(&rig);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].level(), LogEvent::ItemlessWorkUnpublished.level());
    assert_eq!(records[0].team(), Some(&team));
    assert_eq!(records[0].task(), Some(&tasks[0]));
    observed.insert(LogEvent::ItemlessWorkUnpublished);
}

#[tokio::test]
async fn a_lead_that_is_done_with_commits_on_a_list_without_items_tells_the_human_and_keeps_the_branch() {
    let mut rig = rig_with(&commits(2)).await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], NO_ITEMS, MergeMode::Autopilot, None).await;
    closed(&rig, &team, &tasks[0]).await;
    rig.stop().await.unwrap();

    let branch = branch_of(&tasks[0]);
    let notices = notices(&rig);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains(team.as_str()), "{}", notices[0]);
    assert!(
        notices[0].contains(&format!(
            "Task {} said DONE with 2 commits on branch {branch}.",
            tasks[0]
        )),
        "{}",
        notices[0]
    );
    let records = records(&rig);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].team(), Some(&team));
    assert_eq!(records[0].task(), Some(&tasks[0]));
    assert_eq!(records[0].fields().get("branch"), Some(&serde_json::json!(branch)));
    assert_eq!(records[0].fields().get("commits"), Some(&serde_json::json!("2")));
    assert_eq!(
        git(&rig.repo, &["rev-list", "--count", &format!("main..{branch}")]),
        "2"
    );
    assert!(rig.worktree(&tasks[0]).exists());
}

#[tokio::test]
async fn a_lead_that_is_done_without_commits_on_a_list_without_items_tells_nobody() {
    let mut rig = rig_with(&commits(0)).await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], NO_ITEMS, MergeMode::Autopilot, None).await;
    closed(&rig, &team, &tasks[0]).await;
    rig.stop().await.unwrap();

    assert_eq!(notices(&rig), Vec::<String>::new());
    assert_eq!(records(&rig), Vec::<LogEntry>::new());
}

#[tokio::test]
async fn a_daemon_that_restarts_after_the_team_closed_does_not_tell_the_human_again() {
    let mut rig = rig_with(&commits(2)).await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], NO_ITEMS, MergeMode::Autopilot, None).await;
    closed(&rig, &team, &tasks[0]).await;
    rig.stop().await.unwrap();
    assert_eq!(notices(&rig).len(), 1);

    rig.start().await;
    rig.wake_sleeping_teams();
    rig.wait_for("the second daemon to record its start", || {
        Reader::open(&rig.home.history_file())
            .unwrap()
            .daemon_logs()
            .unwrap()
            .iter()
            .filter(|entry| entry.event() == LogEvent::DaemonStarted)
            .count()
            == 2
    })
    .await;
    rig.stop().await.unwrap();

    assert_eq!(notices(&rig).len(), 1, "{:?}", notices(&rig));
    assert_eq!(records(&rig).len(), 1);
}

#[tokio::test]
async fn a_base_branch_that_git_cannot_count_from_is_told_as_an_unknown_number_of_commits() {
    // The script deletes the base branch after its commit: `git rev-list main..<branch>` then fails.
    let script = format!("{}git update-ref -d refs/heads/main\n", commits(1));
    let mut rig = rig_with(&script).await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], NO_ITEMS, MergeMode::Autopilot, None).await;
    closed(&rig, &team, &tasks[0]).await;
    rig.stop().await.unwrap();

    let notices = notices(&rig);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].contains("with an unknown number of commits on branch"),
        "{}",
        notices[0]
    );
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    assert!(logs.iter().any(|entry| entry.event() == LogEvent::GitCallFailed));
    assert_eq!(records(&rig).len(), 1);
}
