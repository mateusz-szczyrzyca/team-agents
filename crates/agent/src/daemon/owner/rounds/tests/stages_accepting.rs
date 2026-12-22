//! `[repo.stages] before_task_closes` checks turn a finished team into an accepting team: the checks run on origin's
//! base tip for the team's lead task, a passing acceptance closes the team as before, a failing one keeps the team open
//! and tells the human once for each failed check and commit, and a daemon restart re-runs a cut checking job.

use std::fmt::Write as _;

use agent_core::config::{CheckName, StageName};
use agent_core::history::{HistoryEvent, Record};
use agent_core::ids::TaskId;
use agent_core::ids::TeamId;
use agent_core::log::LogEvent;
use agent_core::protocol::{AcceptRequest, Client, Command, FailureKind, Reply};
use agent_core::state::{Acceptance, AcceptanceBy, ItemPhase, MergeMode, StageCheckOutcome, StageCheckRecord};
use agent_core::status::TaskStatus;
use agent_runtime::history::Reader;

use super::rig::{ONE, Rig, git, investigator, normal};
use crate::client::{ClientError, Connection};

/// A rules file with `retry_minutes = 1` and the `before_task_closes` checks `checks`, each a `sh -c` script.
fn closing_rules(checks: &[(&str, &str)]) -> String {
    let mut text = String::from("[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [\n");
    for (name, script) in checks {
        let run = serde_json::to_string(script).unwrap();
        writeln!(text, "  {{ name = {name:?}, run = [\"sh\", \"-c\", {run}] }},").unwrap();
    }
    text.push_str("]\n");
    text
}

/// The same rules as [`closing_rules`] with every closing check set to `on_fail = "notify"`.
fn notify_closing_rules(checks: &[(&str, &str)]) -> String {
    let mut text = String::from("[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [\n");
    for (name, script) in checks {
        let run = serde_json::to_string(script).unwrap();
        writeln!(
            text,
            "  {{ name = {name:?}, run = [\"sh\", \"-c\", {run}], on_fail = \"notify\" }},"
        )
        .unwrap();
    }
    text.push_str("]\n");
    text
}

/// A rig whose lead finishes one item and whose two reviewers approve it.
async fn autopilot_rig() -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig
}

/// Waits until `task` has at least `count` saved stage records and returns them.
async fn stage_records(rig: &Rig, task: &TaskId, count: usize) -> Vec<StageCheckRecord> {
    rig.wait_for(&format!("{count} stage record(s) of {task}"), || {
        std::fs::read(rig.home.stages_file(task))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<StageCheckRecord>>(&bytes).ok())
            .is_some_and(|records| records.len() >= count)
    })
    .await;
    serde_json::from_slice(&std::fs::read(rig.home.stages_file(task)).unwrap()).unwrap()
}

/// The number of lines in the file at `path`, or zero when it does not exist.
fn lines(path: &std::path::Path) -> usize {
    std::fs::read_to_string(path).map_or(0, |text| text.lines().count())
}

/// The names of `checks`, in order.
fn check_names(checks: &[CheckName]) -> Vec<&str> {
    checks.iter().map(CheckName::as_str).collect()
}

/// Sends `agent accept` for `team` to the running daemon.
async fn accept(rig: &Rig, team: &TeamId) -> Result<Reply, ClientError> {
    Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(Client::Cli, Command::Accept(AcceptRequest { team: team.clone() }))
        .await
}

/// The kind and message of a refused reply.
fn accept_refusal(result: Result<Reply, ClientError>) -> (FailureKind, String) {
    match result {
        Err(ClientError::Refused(failure)) => (failure.kind, failure.message),
        other => panic!("a refusal was expected: {other:?}"),
    }
}

/// Waits until the daemon log reports that the stage check of `task` was cancelled.
async fn wait_for_stage_cancelled(rig: &Rig, task: &TaskId) {
    rig.wait_for(&format!("the stage check of {task} to be cancelled"), || {
        Reader::open(&rig.home.history_file())
            .and_then(|reader| reader.daemon_logs())
            .is_ok_and(|rows| {
                rows.iter().any(|row| {
                    row.event() == LogEvent::RequestRefused
                        && row.task() == Some(task)
                        && row.message() == "a stage check was not run or not recorded"
                })
            })
    })
    .await;
}

/// Waits until the daemon log has a `team_changed` row of `team` with `change`.
async fn wait_for_team_changed(rig: &Rig, team: &TeamId, change: &str) {
    rig.wait_for(&format!("team_changed {change} of {team}"), || {
        Reader::open(&rig.home.history_file())
            .and_then(|reader| reader.daemon_logs())
            .is_ok_and(|rows| {
                rows.iter().any(|row| {
                    row.event() == LogEvent::TeamChanged
                        && row.team() == Some(team)
                        && row.fields().get("change").and_then(|value| value.as_str()) == Some(change)
                })
            })
    })
    .await;
}

/// Moves `origin/main` forward by one commit that adds the file `file`.
fn move_base_with(rig: &Rig, file: &str) {
    git(&rig.repo, &["fetch", "-q", "origin", "main:refs/remotes/origin/main"]);
    git(&rig.repo, &["checkout", "-q", "-B", "main", "origin/main"]);
    std::fs::write(rig.repo.join(file), "on the base\n").unwrap();
    git(&rig.repo, &["add", file]);
    git(&rig.repo, &["commit", "-q", "-m", "Move the base"]);
    let origin = rig.origin.to_str().unwrap();
    git(&rig.repo, &["push", "-q", origin, "HEAD:refs/heads/main"]);
}

#[tokio::test]
async fn a_finished_team_with_checks_before_closing_is_accepting_and_runs_them_on_the_base_tip() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "hold-done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    let head = rig.home.root().join("base-head");
    let started = rig.home.root().join("check-started");
    let script = format!("git rev-parse HEAD > {head:?}; touch {started:?}; sleep 30");
    rig.write_rules(&closing_rules(&[("site", &script)]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    let state = rig.state();
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    assert!(
        matches!(acceptance, Some(Acceptance::Pending)),
        "a team with before_task_closes checks starts pending, was {acceptance:?}"
    );

    std::fs::write(rig.home.root().join("fake-continue"), "").unwrap();
    rig.wait_for("the finished team to run its checks or close", || {
        started.exists() || rig.notifications().iter().any(|text| text.contains("is finished"))
    })
    .await;
    let notifications = rig.notifications();
    assert!(
        !notifications.iter().any(|text| text.contains("is finished")),
        "the team stays open while its acceptance checks run: {notifications:?}"
    );

    let base_tip = rig.remote_tip("main");
    rig.wait_for("the base head recorded by the check", || head.exists())
        .await;
    assert_eq!(std::fs::read_to_string(&head).unwrap().trim(), base_tip);
    let state = rig
        .state_where("the accepting team to be checking", |state| {
            state
                .team(&team)
                .and_then(|found| found.acceptance())
                .is_some_and(|acceptance| matches!(acceptance, Acceptance::Checking { .. }))
        })
        .await;
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    let Some(Acceptance::Checking { commit, .. }) = acceptance else {
        panic!("acceptance: {acceptance:?}");
    };
    assert_eq!(commit.as_str(), base_tip);
    assert!(rig.worktree(&lead).exists(), "the worktrees stay until the team closes");
    wait_for_team_changed(&rig, &team, "accepting").await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_passing_acceptance_closes_the_team_as_today() {
    let mut rig = autopilot_rig().await;
    let head = rig.home.root().join("base-head");
    let script = format!("git rev-parse HEAD > {head:?}; exit 0");
    rig.write_rules(&closing_rules(&[("site", &script)]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.notification_with("is finished").await;
    let base_tip = rig.remote_tip("main");
    rig.wait_for("the merged worktree to be removed", || !rig.worktree(&lead).exists())
        .await;
    let state = rig.state();
    let team_state = state.team(&team).expect("team in state");
    let acceptance = team_state.acceptance().cloned();
    let Some(Acceptance::Accepted { by, .. }) = acceptance else {
        panic!("a passing acceptance must accept the team, was {acceptance:?}");
    };
    assert_eq!(by, AcceptanceBy::Checks);
    let all_done = team_state
        .crew()
        .roster()
        .into_iter()
        .map(|(_, member)| member)
        .chain(team_state.reviewers().iter())
        .all(|member| member.status() == TaskStatus::Done);
    assert!(all_done, "closing the team ends its tasks as before");
    let records = stage_records(&rig, &lead, 1).await;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].stage, StageName::BeforeTaskCloses);
    assert_eq!(records[0].check.as_str(), "site");
    assert_eq!(records[0].commit.as_str(), base_tip);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(std::fs::read_to_string(&head).unwrap().trim(), base_tip);
    let notifications = rig.notifications();
    assert_eq!(
        notifications.iter().filter(|text| text.contains("is finished")).count(),
        1,
        "{notifications:?}"
    );
    wait_for_team_changed(&rig, &team, "closed").await;
    rig.stop().await.unwrap();

    let records = Reader::open(&rig.home.history_file())
        .unwrap()
        .team_records(&team)
        .unwrap();
    assert!(
        records.iter().any(|stored| matches!(
            &stored.record,
            Record::Event(event) if matches!(event.event, HistoryEvent::TeamEnded {})
        )),
        "closing the accepting team records its end as before"
    );
}

#[tokio::test]
async fn a_failed_acceptance_keeps_the_team_and_notifies_once() {
    let mut rig = autopilot_rig().await;
    let counter = rig.home.root().join("site-runs");
    let script = format!("echo run >> {counter:?}; exit 3");
    rig.write_rules(&notify_closing_rules(&[("site", &script)]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    let title = format!("Check site before team {team} is done failed");
    rig.wait_for("the failed acceptance to be told or the team to close", || {
        let notifications = rig.notifications();
        notifications.iter().any(|text| text.contains(&title))
            || notifications.iter().any(|text| text.contains("is finished"))
    })
    .await;
    let notifications = rig.notifications();
    assert!(
        !notifications.iter().any(|text| text.contains("is finished")),
        "a failed acceptance keeps the team open: {notifications:?}"
    );
    let notification = notifications
        .iter()
        .find(|text| text.contains(&title))
        .unwrap_or_else(|| panic!("missing the acceptance failure notice: {notifications:?}"))
        .clone();
    assert_eq!(
        notifications.iter().filter(|text| text.contains(&title)).count(),
        1,
        "{notifications:?}"
    );
    assert!(
        notification.contains("before_task_closes check site failed on"),
        "{notification}"
    );
    assert!(notification.contains(&format!("agent accept {team}")), "{notification}");
    let state = rig
        .state_where("the acceptance to fail", |state| {
            state
                .team(&team)
                .and_then(|found| found.acceptance())
                .is_some_and(|acceptance| matches!(acceptance, Acceptance::Failed { .. }))
        })
        .await;
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    let Some(Acceptance::Failed {
        commit,
        checks,
        next_look,
        ..
    }) = acceptance
    else {
        panic!("acceptance: {acceptance:?}");
    };
    let base_tip = rig.remote_tip("main");
    assert_eq!(commit.as_str(), base_tip);
    assert_eq!(check_names(&checks), vec!["site"]);
    let records = stage_records(&rig, &lead, 1).await;
    let log_text = records[0].log.as_path().display().to_string();
    assert!(notification.contains(&log_text), "{notification}");
    assert!(
        notification.contains(&format!("on {base_tip} of the base branch")),
        "{notification}"
    );
    assert!(rig.worktree(&lead).exists(), "a failed acceptance keeps the worktrees");
    assert_eq!(lines(&counter), 1);

    let first_next_look = next_look;
    rig.advance_history_days(1);
    let state = rig
        .state_where("the failed acceptance to be tried again", |state| {
            state.team(&team).and_then(|found| found.acceptance()).is_some_and(
                |acceptance| matches!(acceptance, Acceptance::Failed { next_look, .. } if *next_look > first_next_look),
            )
        })
        .await;
    assert_eq!(
        lines(&counter),
        1,
        "the failed check is not run again while the base tip is unchanged"
    );
    assert!(
        state.team(&team).and_then(|found| found.acceptance()).is_some_and(
            |acceptance| matches!(acceptance, Acceptance::Failed { commit, .. } if commit.as_str() == base_tip)
        ),
        "the retry at the same commit stays failed"
    );
    let notifications = rig.notifications();
    assert_eq!(
        notifications.iter().filter(|text| text.contains(&title)).count(),
        1,
        "a failure at the same commit is told once: {notifications:?}"
    );
    assert!(
        !notifications.iter().any(|text| text.contains("is finished")),
        "{notifications:?}"
    );
    assert!(rig.worktree(&lead).exists());
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_failed_acceptance_runs_again_when_the_base_moves() {
    let mut rig = autopilot_rig().await;
    let always_runs = rig.home.root().join("always-runs");
    let always = format!("echo run >> {always_runs:?}; exit 0");
    rig.write_rules(&notify_closing_rules(&[
        ("always", &always),
        ("site", "test -f acceptance-ok"),
    ]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    let title = format!("Check site before team {team} is done failed");
    rig.wait_for("the failed acceptance to be told or the team to close", || {
        let notifications = rig.notifications();
        notifications.iter().any(|text| text.contains(&title))
            || notifications.iter().any(|text| text.contains("is finished"))
    })
    .await;
    let notifications = rig.notifications();
    assert!(
        !notifications.iter().any(|text| text.contains("is finished")),
        "{notifications:?}"
    );
    assert!(
        notifications.iter().any(|text| text.contains(&title)),
        "{notifications:?}"
    );
    let state = rig
        .state_where("the acceptance to fail", |state| {
            state
                .team(&team)
                .and_then(|found| found.acceptance())
                .is_some_and(|acceptance| matches!(acceptance, Acceptance::Failed { .. }))
        })
        .await;
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    let Some(Acceptance::Failed { commit, checks, .. }) = acceptance else {
        panic!("acceptance: {acceptance:?}");
    };
    let first_tip = commit.as_str().to_owned();
    assert_eq!(first_tip, rig.remote_tip("main"));
    assert_eq!(check_names(&checks), vec!["site"]);
    assert_eq!(lines(&always_runs), 1);

    move_base_with(&rig, "acceptance-ok");
    let moved = rig.remote_tip("main");
    assert_ne!(moved, first_tip);
    rig.advance_history_days(1);
    let state = rig
        .state_where("the accepting team to be accepted on the moved base", |state| {
            state
                .team(&team)
                .and_then(|found| found.acceptance())
                .is_some_and(|acceptance| matches!(acceptance, Acceptance::Accepted { .. }))
        })
        .await;
    let records = stage_records(&rig, &lead, 4).await;
    rig.notification_with("is finished").await;
    let notifications = rig.notifications();
    rig.stop().await.unwrap();

    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    let Some(Acceptance::Accepted { by, .. }) = acceptance else {
        panic!("acceptance: {acceptance:?}");
    };
    assert_eq!(by, AcceptanceBy::Checks);
    let at_first: Vec<_> = records
        .iter()
        .filter(|record| record.commit.as_str() == first_tip)
        .collect();
    assert_eq!(at_first.len(), 2, "{records:?}");
    assert!(
        at_first
            .iter()
            .any(|record| { record.check.as_str() == "site" && record.outcome == StageCheckOutcome::Failed })
    );
    assert!(
        at_first
            .iter()
            .any(|record| { record.check.as_str() == "always" && record.outcome == StageCheckOutcome::Passed })
    );
    let at_moved: Vec<_> = records
        .iter()
        .filter(|record| record.commit.as_str() == moved)
        .collect();
    assert_eq!(at_moved.len(), 2, "{records:?}");
    assert!(
        at_moved.iter().all(|record| {
            record.stage == StageName::BeforeTaskCloses && record.outcome == StageCheckOutcome::Passed
        })
    );
    assert_eq!(lines(&always_runs), 2, "a passed check runs again on a new base commit");
    assert_eq!(
        notifications.iter().filter(|text| text.contains(&title)).count(),
        1,
        "the failure on the old commit is told once: {notifications:?}"
    );
}

#[tokio::test]
async fn a_restart_while_checking_runs_the_checks_again_and_keeps_the_team_open() {
    let mut rig = autopilot_rig().await;
    let first_counter = rig.home.root().join("first-runs");
    let started = rig.home.root().join("second-started");
    let second_counter = rig.home.root().join("second-runs");
    let first = format!("echo run >> {first_counter:?}; exit 0");
    let second = format!("echo run >> {second_counter:?}; touch {started:?}; sleep 30");
    rig.write_rules(&closing_rules(&[("first", &first), ("second", &second)]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.wait_for("the finished team to run its checks or close", || {
        started.exists() || rig.notifications().iter().any(|text| text.contains("is finished"))
    })
    .await;
    let notifications = rig.notifications();
    assert!(
        !notifications.iter().any(|text| text.contains("is finished")),
        "{notifications:?}"
    );
    let base_tip = rig.remote_tip("main");
    let records = stage_records(&rig, &lead, 1).await;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].stage, StageName::BeforeTaskCloses);
    assert_eq!(records[0].check.as_str(), "first");
    assert_eq!(records[0].commit.as_str(), base_tip);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    let state = rig
        .state_where("the accepting team to be checking", |state| {
            state
                .team(&team)
                .and_then(|found| found.acceptance())
                .is_some_and(|acceptance| matches!(acceptance, Acceptance::Checking { .. }))
        })
        .await;
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    let Some(Acceptance::Checking { commit, .. }) = acceptance else {
        panic!("acceptance: {acceptance:?}");
    };
    assert_eq!(commit.as_str(), base_tip);
    assert_eq!(lines(&first_counter), 1);
    assert_eq!(lines(&second_counter), 1);
    rig.stop().await.unwrap();

    rig.start().await;
    rig.wait_for("the cut check to run again", || lines(&second_counter) >= 2)
        .await;
    let state = rig.state();
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    let Some(Acceptance::Checking { commit, .. }) = acceptance else {
        panic!("the restarted team stays checking, was {acceptance:?}");
    };
    assert_eq!(commit.as_str(), base_tip);
    assert_eq!(
        lines(&first_counter),
        1,
        "the check that finished before the restart is not run again"
    );
    let notifications = rig.notifications();
    assert!(
        !notifications.iter().any(|text| text.contains("is finished")),
        "{notifications:?}"
    );
    assert!(rig.worktree(&lead).exists());
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_team_started_without_checks_closes_as_before_even_when_checks_are_added_later() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "hold-done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    let state = rig
        .item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    assert!(
        state.team(&team).and_then(|found| found.acceptance()).is_none(),
        "a team started without before_task_closes checks has no acceptance"
    );
    rig.stop().await.unwrap();

    let marker = rig.home.root().join("check-ran");
    let script = format!("touch {marker:?}; exit 0");
    rig.write_rules(&closing_rules(&[("site", &script)]));
    rig.start().await;
    std::fs::write(rig.home.root().join("fake-continue"), "").unwrap();
    rig.notification_with("is finished").await;
    let notifications = rig.notifications();
    assert_eq!(
        notifications.iter().filter(|text| text.contains("is finished")).count(),
        1,
        "{notifications:?}"
    );
    assert!(
        !marker.exists(),
        "a team started without checks must not run checks added later"
    );
    assert!(!rig.home.stages_file(&lead).exists());
    let state = rig.state();
    assert!(
        state.team(&team).and_then(|found| found.acceptance()).is_none(),
        "the team keeps no acceptance"
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn removing_the_closing_checks_accepts_and_closes_a_pending_team_after_restart() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&closing_rules(&[("site", "exit 0")]));
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    assert!(
        matches!(
            state.team(&team).and_then(|found| found.acceptance()),
            Some(Acceptance::Pending)
        ),
        "a team formed with closing checks starts pending"
    );
    rig.stop().await.unwrap();

    rig.write_rules("[repo.stages]\nretry_minutes = 1\n");
    rig.start().await;
    std::fs::write(rig.home.root().join("fake-continue"), "").unwrap();
    rig.notification_with("is finished").await;
    let notifications = rig.notifications();
    assert_eq!(
        notifications.iter().filter(|text| text.contains("is finished")).count(),
        1,
        "{notifications:?}"
    );
    let state = rig
        .state_where(
            "the pending team to be accepted after its closing checks were removed",
            |state| {
                state
                    .team(&team)
                    .and_then(|found| found.acceptance())
                    .is_some_and(|acceptance| matches!(acceptance, Acceptance::Accepted { .. }))
            },
        )
        .await;
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    let Some(Acceptance::Accepted { by, .. }) = acceptance else {
        panic!("removing the checks must accept the pending team, was {acceptance:?}");
    };
    assert_eq!(by, AcceptanceBy::Checks);
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn accepting_a_failed_acceptance_closes_the_team_as_done() {
    let mut rig = autopilot_rig().await;
    rig.write_rules(&closing_rules(&[("site", "exit 3")]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.state_where("the acceptance to fail", |state| {
        state
            .team(&team)
            .and_then(|found| found.acceptance())
            .is_some_and(|acceptance| matches!(acceptance, Acceptance::Failed { .. }))
    })
    .await;
    assert!(rig.worktree(&lead).exists(), "a failed acceptance keeps the worktrees");

    let reply = accept(&rig, &team).await.unwrap();
    assert_eq!(reply, Reply::Accepted { team: team.clone() });
    rig.notification_with("is finished").await;
    rig.wait_for("the merged worktree to be removed after human acceptance", || {
        !rig.worktree(&lead).exists()
    })
    .await;
    let state = rig.state();
    let team_state = state.team(&team).expect("team in state");
    let acceptance = team_state.acceptance().cloned();
    assert!(
        matches!(
            acceptance,
            Some(Acceptance::Accepted {
                by: AcceptanceBy::Human,
                ..
            })
        ),
        "human acceptance is recorded, was {acceptance:?}"
    );
    assert!(
        team_state
            .crew()
            .roster()
            .into_iter()
            .all(|(_, member)| member.status() == TaskStatus::Done)
            && team_state
                .reviewers()
                .iter()
                .all(|member| member.status() == TaskStatus::Done),
        "closing the accepted team ends its tasks as done"
    );
    let notifications = rig.notifications();
    assert_eq!(
        notifications.iter().filter(|text| text.contains("is finished")).count(),
        1,
        "{notifications:?}"
    );
    wait_for_team_changed(&rig, &team, "accepted_by_human").await;
    let records = Reader::open(&rig.home.history_file())
        .unwrap()
        .team_records(&team)
        .unwrap();
    assert!(
        records.iter().any(|stored| matches!(
            &stored.record,
            Record::Event(event) if matches!(event.event, HistoryEvent::TeamEnded {})
        )),
        "closing the accepted team records its end"
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn accepting_while_the_checks_run_cancels_them_and_closes_the_team() {
    let mut rig = autopilot_rig().await;
    let started = rig.home.root().join("check-started");
    let finished = rig.home.root().join("check-finished");
    let script = format!("touch {started:?}; sleep 30; touch {finished:?}");
    rig.write_rules(&closing_rules(&[("site", &script)]));
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();
    rig.wait_for("the acceptance checks to start", || started.exists())
        .await;
    rig.state_where("the accepting team to be checking", |state| {
        state
            .team(&team)
            .and_then(|found| found.acceptance())
            .is_some_and(|acceptance| matches!(acceptance, Acceptance::Checking { .. }))
    })
    .await;

    let reply = accept(&rig, &team).await.unwrap();
    assert_eq!(reply, Reply::Accepted { team: team.clone() });
    wait_for_stage_cancelled(&rig, &lead).await;
    rig.notification_with("is finished").await;
    rig.wait_for(
        "the merged worktree to be removed after accepting a checking team",
        || !rig.worktree(&lead).exists(),
    )
    .await;
    assert!(!finished.exists(), "the cancelled check must not run to its end");
    assert!(
        !rig.home.stages_file(&lead).exists(),
        "the cancelled check records no result"
    );
    let state = rig.state();
    let acceptance = state.team(&team).and_then(|found| found.acceptance()).cloned();
    assert!(
        matches!(
            acceptance,
            Some(Acceptance::Accepted {
                by: AcceptanceBy::Human,
                ..
            })
        ),
        "human acceptance is recorded, was {acceptance:?}"
    );
    wait_for_team_changed(&rig, &team, "accepted_by_human").await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn accept_is_refused_for_a_team_that_is_not_accepting() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "hold-done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "hold-done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig.write_rules(&closing_rules(&[("site", "exit 0")]));
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let unknown: TeamId = "team-20261222-000000-zzzz".parse().unwrap();
    let (kind, message) = accept_refusal(accept(&rig, &unknown).await);
    assert_eq!(kind, FailureKind::Refused);
    assert!(
        message.contains(&unknown.to_string()) && message.contains("no team"),
        "{message}"
    );

    let (kind, message) = accept_refusal(accept(&rig, &team).await);
    assert_eq!(kind, FailureKind::Refused);
    assert!(
        message.contains(&team.to_string()) && message.contains("not accepting") && message.contains("going on"),
        "{message}"
    );
    rig.stop().await.unwrap();

    let mut plain = autopilot_rig().await;
    plain.start().await;
    let (team, _tasks) = plain.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let (kind, message) = accept_refusal(accept(&plain, &team).await);
    assert_eq!(kind, FailureKind::Refused);
    assert!(
        message.contains(&team.to_string()) && message.contains("not accepting"),
        "{message}"
    );
    std::fs::write(plain.home.root().join("fake-continue"), "").unwrap();
    plain.notification_with("is finished").await;
    let (kind, message) = accept_refusal(accept(&plain, &team).await);
    assert_eq!(kind, FailureKind::Refused);
    assert!(
        message.contains(&team.to_string()) && message.contains("already closed"),
        "{message}"
    );
    plain.stop().await.unwrap();
}
