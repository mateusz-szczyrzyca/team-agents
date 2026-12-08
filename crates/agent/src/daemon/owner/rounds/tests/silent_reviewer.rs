//! A reviewer gets one fresh run after a missing status when no replacement is free.

use agent_core::ids::TaskId;
use agent_core::state::{ItemPhase, MergeMode, RunEnd, RunState};
use agent_core::status::TaskStatus;

use super::rig::{ONE, Rig, investigator, normal};

/// Starts a review with exactly the two required investigators, leaving no replacement.
async fn reviewing(scenario: &'static str) -> (Rig, TaskId) {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-silent", scenario),
            investigator("inv-other", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .state_where("the silent reviewer is assigned", |state| {
            state
                .team(&team)
                .unwrap()
                .reviewers()
                .iter()
                .any(|member| member.agent().name() == "inv-silent")
        })
        .await;
    let task = state
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .find(|member| member.agent().name() == "inv-silent")
        .unwrap()
        .task()
        .clone();
    (rig, task)
}

/// Waits for either the retry or the old behaviour's premature notice, so RED fails on an assertion.
async fn retry_or_notice(rig: &Rig, task: &TaskId) {
    rig.state_where("a retry or a no-verdict notice", |state| {
        state.find_task(task).unwrap().member.runs().len() >= 2
            || rig.notifications().iter().any(|text| text.contains("gave no verdict"))
    })
    .await;
    assert_eq!(rig.state().find_task(task).unwrap().member.runs().len(), 2);
}

#[tokio::test]
async fn silent_reviewer_gets_one_new_session_without_a_no_verdict_notice() {
    let (mut rig, task) = reviewing("nostatus-hold-2").await;
    retry_or_notice(&rig, &task).await;
    rig.prompt(&task, 2).await;
    let state = rig.state();
    let runs = state.find_task(&task).unwrap().member.runs();
    assert!(matches!(
        runs[0].state(),
        RunState::Ended {
            end: RunEnd::NoStatus { .. },
            ..
        }
    ));
    assert_ne!(runs[0].session(), runs[1].session());
    assert!(rig.notifications().iter().all(|text| !text.contains("gave no verdict")));
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn silent_reviewer_second_no_status_notifies_and_restart_does_not_retry() {
    let (mut rig, task) = reviewing("nostatus-hold-2").await;
    retry_or_notice(&rig, &task).await;
    rig.prompt(&task, 2).await;
    std::fs::write(rig.worktree(&task).join(".fake-continue"), "continue").unwrap();
    rig.notification_with("gave no verdict on pull request 1").await;
    rig.stop().await.unwrap();
    let state = rig.state();
    let member = state.find_task(&task).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Failed);
    assert_eq!(member.runs().len(), 2);
    assert!(member.runs().iter().all(|run| matches!(
        run.state(),
        RunState::Ended {
            end: RunEnd::NoStatus { .. },
            ..
        }
    )));
    rig.start().await;
    rig.notification_with("gave no verdict on pull request 1").await;
    // A status request is processed after the restart's first look at the team.
    let connection = &mut crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap();
    let reply = connection
        .request(
            agent_core::protocol::Client::Cli,
            agent_core::protocol::Command::Status(agent_core::protocol::StatusRequest { target: None }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, agent_core::protocol::Reply::Teams { .. }));
    assert_eq!(rig.state().find_task(&task).unwrap().member.runs().len(), 2);
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn silent_reviewer_retry_verdict_completes_the_round() {
    let (mut rig, task) = reviewing("nostatus,hold-done:VERDICT: APPROVE\\nSUMMARY: fine").await;
    retry_or_notice(&rig, &task).await;
    rig.prompt(&task, 2).await;
    std::fs::write(rig.home.root().join("fake-continue"), "continue").unwrap();
    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();
    assert_eq!(rig.state().find_task(&task).unwrap().member.runs().len(), 2);
    assert_eq!(rig.github.reviews(1).len(), 2);
    assert!(rig.notifications().iter().all(|text| !text.contains("gave no verdict")));
}

#[tokio::test]
async fn silent_reviewer_rule_does_not_retry_a_reported_failure() {
    let (mut rig, task) = reviewing("fail-tool").await;
    rig.notification_with("gave no verdict on pull request 1").await;
    rig.stop().await.unwrap();
    let state = rig.state();
    let member = state.find_task(&task).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Failed);
    assert_eq!(member.runs().len(), 1);
    assert!(matches!(
        member.runs()[0].state(),
        RunState::Ended {
            end: RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed
            },
            ..
        }
    ));
}

#[tokio::test]
async fn silent_reviewer_rule_keeps_the_provider_refusal_wait() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-refused", "turn-limit-quota"),
            investigator("inv-other", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    let path = rig.home.config_file();
    let config = std::fs::read_to_string(&path).unwrap();
    let config = config.replace("[review]\n", "[review]\nreplace_after_minutes = 100000\n");
    std::fs::write(path, format!("{config}[limits]\nquota_pause_minutes = 600\n")).unwrap();
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .state_where("the provider refuses its reviewer", |state| {
            state
                .team(&team)
                .unwrap()
                .reviewers()
                .iter()
                .any(|member| member.agent().name() == "inv-refused" && member.status() == TaskStatus::Paused)
        })
        .await;
    let task = state
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .find(|member| member.agent().name() == "inv-refused")
        .unwrap()
        .task()
        .clone();
    rig.advance_history_days(1);
    let notice = rig.notification_with("inv-refused waits for its provider").await;
    assert!(
        notice.contains("no investigator of another provider is free"),
        "{notice}"
    );
    rig.stop().await.unwrap();
    let state = rig.state();
    let member = state.find_task(&task).unwrap().member;
    assert_eq!(member.runs().len(), 2);
    assert_eq!(member.status(), TaskStatus::Paused);
    assert!(member.runs().iter().all(|run| matches!(
        run.state(),
        RunState::Ended {
            end: RunEnd::QuotaExhausted { .. },
            ..
        }
    )));
    assert!(rig.notifications().iter().all(|text| !text.contains("gave no verdict")));
}

#[tokio::test]
async fn silent_reviewer_rule_preserves_the_session_after_a_daemon_cut() {
    let (mut rig, task) = reviewing("hold,verify:VERDICT: APPROVE\\nSUMMARY: fine").await;
    rig.prompt(&task, 1).await;
    // Let the output parser read the init line before stopping, so the session is not lost (#345).
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    rig.stop().await.unwrap();
    let interrupted = rig.state();
    let member = interrupted.find_task(&task).unwrap().member;
    assert!(matches!(
        member.runs()[0].state(),
        RunState::Ended {
            end: RunEnd::NoStatus { exit_code: None },
            ..
        }
    ));
    let session = member.runs()[0].session().cloned();

    rig.start().await;
    let state = rig
        .item_where("1.1", "done after restarting its reviewer", |phase| {
            matches!(phase, ItemPhase::Done { .. })
        })
        .await;
    rig.stop().await.unwrap();
    let member = state.find_task(&task).unwrap().member;
    assert_eq!(member.runs().len(), 2);
    assert_eq!(member.runs()[1].session(), session.as_ref());
    assert!(member.renewals().is_none());
    assert!(rig.notifications().iter().all(|text| !text.contains("gave no verdict")));
}

#[tokio::test]
async fn silent_reviewer_ended_by_a_signal_retries_in_a_fresh_session() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-signal", "script:signal,hold"),
            investigator("inv-other", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    // The script is a child of the fake CLI: terminate that CLI, never the daemon.
    std::fs::write(scripts.join("signal.sh"), "kill -TERM \"$PPID\"\n").unwrap();
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .state_where("the signal-ended reviewer is assigned", |state| {
            state
                .team(&team)
                .unwrap()
                .reviewers()
                .iter()
                .any(|member| member.agent().name() == "inv-signal" && !member.runs().is_empty())
        })
        .await;
    let task = state
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .find(|member| member.agent().name() == "inv-signal")
        .unwrap()
        .task()
        .clone();
    retry_or_notice(&rig, &task).await;
    rig.prompt(&task, 2).await;
    let state = rig.state();
    let runs = state.find_task(&task).unwrap().member.runs();
    assert!(matches!(
        runs[0].state(),
        RunState::Ended {
            end: RunEnd::NoStatus { exit_code: None },
            ..
        }
    ));
    assert!(runs[0].session().is_some());
    assert!(runs[1].session().is_some());
    assert_ne!(runs[0].session(), runs[1].session());
    assert!(rig.notifications().iter().all(|text| !text.contains("gave no verdict")));
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn silent_reviewer_stopped_after_no_status_is_not_retried() {
    let (mut rig, task) = reviewing("hold").await;
    rig.prompt(&task, 1).await;
    rig.stop().await.unwrap();
    // Start from persisted stopped work after a silent end, with only one recorded run.
    let mut state = rig.state();
    assert!(matches!(
        state.find_task(&task).unwrap().member.runs()[0].state(),
        RunState::Ended {
            end: RunEnd::NoStatus { .. },
            ..
        }
    ));
    state
        .find_task_mut(&task)
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();
    std::fs::write(rig.home.state_file(), state.to_json().unwrap()).unwrap();
    rig.start().await;
    rig.notification_with("gave no verdict on pull request 1").await;
    rig.stop().await.unwrap();
    let state = rig.state();
    let member = state.find_task(&task).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Stopped);
    assert_eq!(member.runs().len(), 1);
}

// Rule: a reviewer whose run was cut by the daemon before the CLI started its session starts a new session after the
// daemon restarts, and the renewal is not used up by the void run.
#[tokio::test]
async fn a_reviewer_cut_before_its_session_starts_a_new_session_after_a_restart() {
    let (mut rig, task) = reviewing("hold-unnamed,done:VERDICT: APPROVE\\nSUMMARY: fine").await;

    // Wait for the reviewer's first (void) run to be going before we cut it.
    rig.wait_for("the void reviewer run started", || rig.runs(&task) >= 1)
        .await;

    // Cut the daemon before the watchdog times it out.
    rig.stop().await.unwrap();
    let interrupted = rig.state();
    let member = interrupted.find_task(&task).unwrap().member;
    assert_eq!(member.runs().len(), 1);
    // The daemon-named session is gone: the CLI never reported one.
    assert!(member.runs()[0].session().is_none(), "void run has no session");

    // Restart: the reviewer's next action is done:VERDICT: APPROVE, and the renewal was not consumed.
    rig.start().await;
    let state = rig
        .item_where("1.1", "approved after restarting its reviewer", |phase| {
            matches!(phase, ItemPhase::Done { .. })
        })
        .await;
    rig.stop().await.unwrap();
    let member = state.find_task(&task).unwrap().member;
    assert_eq!(member.runs().len(), 2, "two runs: the void one and the approving one");
    assert!(member.runs()[1].session().is_some(), "the approving run has a session");
    assert!(
        member.renewals().is_none(),
        "no renewal: the void run did not consume it"
    );
    // No "failed" notification.
    assert!(
        rig.notifications().iter().all(|text| !text.contains("failed")),
        "no failed notification"
    );
}
