//! A replaced reviewer stays closed and is never started again after its pause ends (#457).

use std::path::Path;

use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_core::protocol::{Client, Command, Reply, StatusRequest};
use agent_core::state::{ItemPhase, MergeMode, Review, State};
use agent_core::status::TaskStatus;
use agent_runtime::history::Reader;
use rand::SeedableRng;

use super::rig::{ONE, Rig, investigator, normal};

/// Configures `names` as `OpenCode` investigators so they do not share Claude's provider.
fn with_opencode_investigators(rig: &Rig, names: &[&str]) {
    let path = rig.home.config_file();
    let mut config = std::fs::read_to_string(&path).unwrap();
    for name in names {
        let claude = format!("[investigators.{name}]\ncli = \"claude\"");
        assert!(config.contains(&claude), "{config}");
        config = config.replace(&claude, &format!("[investigators.{name}]\ncli = \"opencode\""));
    }
    let stand_in = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/team-cli.sh");
    let config = config.replace(
        "[binaries]\n",
        &format!("[binaries]\nopencode = \"{}\"\n", stand_in.display()),
    );
    std::fs::write(path, config).unwrap();
}

/// Keeps a review round open after replacing the reviewer whose first run failed.
async fn replaced_failed_reviewer() -> (Rig, TaskId) {
    use super::fake_github::MergeAnswer;
    use agent_core::state::{RunEnd, RunState};
    use agent_core::status::RunOutcome;

    let fails_first = "fail-first-tool:VERDICT: APPROVE\\nSUMMARY: fine";
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", fails_first),
            investigator("inv-r2", fails_first),
            investigator("inv-r3", fails_first),
        ],
        5,
        false,
    )
    .await;
    rig.github.answer_merges(MergeAnswer::Refuse(403));
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    let failed = state
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .find(|member| {
            matches!(
                member.runs().last().map(agent_core::state::Run::state),
                Some(RunState::Ended {
                    end: RunEnd::Reported {
                        outcome: RunOutcome::Failed
                    },
                    ..
                })
            )
        })
        .unwrap()
        .task()
        .clone();
    (rig, failed)
}

#[tokio::test]
async fn a_failed_replaced_reviewer_stays_failed_without_an_automatic_run() {
    let (mut rig, failed) = replaced_failed_reviewer().await;
    assert_eq!(
        rig.state().find_task(&failed).unwrap().member.status(),
        TaskStatus::Failed
    );
    assert_eq!(rig.runs(&failed), 1);
    looked_again(&rig).await;
    assert_eq!(
        rig.state().find_task(&failed).unwrap().member.status(),
        TaskStatus::Failed
    );
    assert_eq!(rig.runs(&failed), 1);
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn an_explicit_task_resume_starts_one_run_of_a_replaced_reviewer() {
    use agent_core::protocol::{ControlRequest, Target};

    let (mut rig, failed) = replaced_failed_reviewer().await;
    assert_eq!(rig.runs(&failed), 1);
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Resume(ControlRequest {
                target: Target::Task(failed.clone()),
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied{ tasks, entry: None,} if tasks == vec![failed.clone()]));
    let state = rig
        .state_where(
            "the resumed reviewer finishes or is refused by the start guard",
            |state| {
                state
                    .find_task(&failed)
                    .is_some_and(|found| matches!(found.member.status(), TaskStatus::Waiting | TaskStatus::Stopped))
            },
        )
        .await;
    assert_eq!(state.find_task(&failed).unwrap().member.status(), TaskStatus::Waiting);
    assert_eq!(rig.runs(&failed), 2);
    looked_again(&rig).await;
    assert_eq!(rig.runs(&failed), 2);
    rig.stop().await.unwrap();
}

/// Extends reviewer patience and quota pause so the refusal rule triggers replacement while paused.
fn slow_patience_and_long_quota_pause(rig: &Rig) {
    let path = rig.home.config_file();
    let config = std::fs::read_to_string(&path).unwrap();
    assert!(config.contains("[review]\n"), "{config}");
    let config = config.replace("[review]\n", "[review]\nreplace_after_minutes = 100000\n");
    std::fs::write(path, format!("{config}[limits]\nquota_pause_minutes = 600\n")).unwrap();
}

/// The reviews of the item in review of the only team of `state`.
fn reviews(state: &State) -> Vec<Review> {
    state
        .teams()
        .first()
        .and_then(|team| {
            team.items().iter().find_map(|item| match item.phase() {
                ItemPhase::InReview { reviews, .. } => Some(reviews.clone()),
                _ => None,
            })
        })
        .unwrap_or_default()
}

/// The names of the reviewers of the review pass in `state`.
fn reviewer_names(state: &State) -> Vec<String> {
    reviews(state)
        .iter()
        .map(|review| review.reviewer.as_str().to_owned())
        .collect()
}

/// The task of the review that `agent` gives in `state`, when it gives one.
fn review_task_of(state: &State, agent: &str) -> Option<TaskId> {
    reviews(state)
        .into_iter()
        .find(|review| review.reviewer.as_str() == agent)
        .map(|review| review.task)
}

/// Whether the reviewer `agent` of the only team of `state` is paused by its provider.
fn reviewer_paused(state: &State, agent: &str) -> bool {
    state.teams().first().is_some_and(|team| {
        team.reviewers()
            .iter()
            .any(|member| member.status() == TaskStatus::Paused && member.agent().name() == agent)
    })
}

/// Waits for three daemon status looks.
async fn looked_again(rig: &Rig) {
    for _ in 0..3 {
        let reply = crate::client::Connection::connect(&rig.home.socket_file())
            .await
            .unwrap()
            .request(Client::Cli, Command::Status(StatusRequest { target: None }))
            .await
            .unwrap();
        assert!(matches!(reply, Reply::Teams { .. }), "{reply:?}");
    }
}

#[tokio::test]
async fn a_paused_reviewer_replaced_by_another_is_stopped_and_never_restarts_after_its_pause() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-1", "turn-limit-quota"),
            investigator("inv-2", "opencode-verdict:APPROVE"),
            investigator("inv-3", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-4", "opencode-verdict:APPROVE"),
        ],
        1,
        false,
    )
    .await;
    with_opencode_investigators(&rig, &["inv-2", "inv-4"]);
    slow_patience_and_long_quota_pause(&rig);
    rig.start_with_rng(rand::rngs::StdRng::seed_from_u64(0)).await;
    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let paused = rig
        .state_where("the reviewer inv-1 paused by its quota", |state| {
            reviewer_paused(state, "inv-1")
        })
        .await;
    let refused = review_task_of(&paused, "inv-1").unwrap();
    assert_eq!(rig.runs(&refused), 1);

    // Pause ends: retry is refused too, and inv-1 is replaced by inv-4.
    rig.advance_history_days(1);
    let replaced = rig
        .state_where("the review of inv-1 given to inv-4", |state| {
            let names = reviewer_names(state);
            names.iter().any(|name| name == "inv-4") && !names.iter().any(|name| name == "inv-1")
        })
        .await;
    assert_eq!(
        replaced.find_task(&refused).unwrap().member.status(),
        TaskStatus::Stopped,
        "a replaced reviewer must be moved to Stopped"
    );
    let runs_at_replacement = rig.runs(&refused);
    assert_eq!(runs_at_replacement, 2);

    // Advance past when inv-1's second quota pause would have expired and let the daemon look three times.
    rig.advance_history_days(1);
    looked_again(&rig).await;
    let _merged = rig
        .item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert_eq!(
        rig.runs(&refused),
        runs_at_replacement,
        "a replaced reviewer must never start a new run after its pause ends"
    );
    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let logs = reader.daemon_logs().unwrap();
    let incomplete_for_refused = logs.iter().any(|row| {
        row.event() == LogEvent::HistoryRecordIncomplete
            && row.fields().get("task").and_then(|v| v.as_str()) == Some(refused.as_str())
    });
    assert!(
        !incomplete_for_refused,
        "no history_record_incomplete log should exist for replaced reviewer {refused}"
    );
}

#[tokio::test]
async fn a_paused_reviewer_replaced_by_another_records_idle_no_review() {
    use agent_core::state::IdleCause;

    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-1", "turn-limit-quota"),
            investigator("inv-2", "opencode-verdict:APPROVE"),
            investigator("inv-3", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-4", "opencode-verdict:APPROVE"),
        ],
        1,
        false,
    )
    .await;
    with_opencode_investigators(&rig, &["inv-2", "inv-4"]);
    slow_patience_and_long_quota_pause(&rig);
    rig.start_with_rng(rand::rngs::StdRng::seed_from_u64(0)).await;
    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    let paused = rig
        .state_where("the reviewer inv-1 paused by its quota", |state| {
            reviewer_paused(state, "inv-1")
        })
        .await;
    let refused = review_task_of(&paused, "inv-1").unwrap();

    rig.advance_history_days(1);
    let replaced = rig
        .state_where("the review of inv-1 given to inv-4", |state| {
            let names = reviewer_names(state);
            names.iter().any(|name| name == "inv-4") && !names.iter().any(|name| name == "inv-1")
        })
        .await;
    let member = replaced.find_task(&refused).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Stopped);
    assert_eq!(member.idle(), Some(IdleCause::NoReview));
    rig.stop().await.unwrap();
}
