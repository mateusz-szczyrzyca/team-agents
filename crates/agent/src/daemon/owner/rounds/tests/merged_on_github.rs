//! Tests for pull requests merged or closed on GitHub outside the daemon's regular merge flow.

use super::rig::{ONE, Rig, investigator, normal};
use agent_core::config::Secrets;
use agent_core::log::{LogEvent, LogLevel};
use agent_core::state::{Completion, ItemPhase, MergeMode, RoundEnd};
use agent_runtime::history::{HistoryLayer, Reader};

#[tokio::test]
async fn a_pr_merged_during_a_fix_pass_completes_its_item_and_closes_the_round() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep"),
            investigator("inv-r1", "review-reasons"),
            investigator("inv-r2", "review-reasons"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let task = tasks[0].clone();

    rig.item_where("1.1", "fixing", |phase| matches!(phase, ItemPhase::Fixing { .. }))
        .await;

    rig.github.merged_by_a_human(1);

    let state = rig
        .item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    let team_state = state.team(&team).expect("team in state");
    let item = team_state.item("1.1".parse().unwrap()).expect("item in team");
    assert!(
        matches!(
            item.phase(),
            ItemPhase::Done {
                completion: Completion::Merged { .. }
            }
        ),
        "item phase: {:?}",
        item.phase()
    );
    let round = team_state.rounds().last().expect("last round");
    assert_eq!(round.ended(), Some(RoundEnd::Merged));

    for i in 1..=rig.runs(&task) {
        let prompt = rig.kept_prompt(&task, i as usize);
        assert!(
            !prompt.contains("the branch has no commit of its own"),
            "prompt contains no commit text: {prompt}"
        );
    }
    for notification in rig.notifications() {
        assert!(
            !notification.contains("the branch has no commit of its own"),
            "notification contains no commit text: {notification}"
        );
    }
}

#[tokio::test]
async fn a_pr_merged_while_in_review_completes_its_item() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep"),
            investigator("inv-r1", "sleeping"),
            investigator("inv-r2", "sleeping"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;

    rig.github.merged_by_a_human(1);

    let state = rig
        .item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    let item = state
        .team(&team)
        .expect("team in state")
        .item("1.1".parse().unwrap())
        .expect("item in team");
    assert!(
        matches!(
            item.phase(),
            ItemPhase::Done {
                completion: Completion::Merged { .. }
            }
        ),
        "item phase: {:?}",
        item.phase()
    );
}

#[tokio::test]
async fn a_pr_merged_elsewhere_is_announced_once_also_after_a_restart() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep"),
            normal("claude-2", "work,sleep"),
            investigator("inv-r1", "sleeping"),
            investigator("inv-r2", "sleeping"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (_, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;

    rig.stop().await.unwrap();
    rig.github.merged_by_a_human(1);
    let reads_before = rig.github.calls("GET", "/repos/octo/example/pulls/1").len();

    rig.start().await;

    rig.wait_for("poll after restart", || {
        rig.github.calls("GET", "/repos/octo/example/pulls/1").len() > reads_before
    })
    .await;

    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;

    rig.notification_with("is merged").await;
    rig.stop().await.unwrap();
    rig.start().await;
    rig.run(&["claude-2"], ONE, MergeMode::Autopilot, None).await;
    rig.wait_for("another publication after the merged announcement and restart", || {
        rig.github.pulls().len() == 2
    })
    .await;
    rig.stop().await.unwrap();

    let count = rig.notifications().iter().filter(|n| n.contains("is merged")).count();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn a_pr_closed_by_a_human_in_review_is_left_as_it_is() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep"),
            investigator("inv-r1", "sleeping"),
            investigator("inv-r2", "sleeping"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;

    let reads_before = rig.github.calls("GET", "/repos/octo/example/pulls/1").len();
    rig.github.closed_by_a_human(1);

    rig.wait_for("poll after PR closure", || {
        rig.github.calls("GET", "/repos/octo/example/pulls/1").len() > reads_before
    })
    .await;

    let state = rig.state();
    rig.stop().await.unwrap();

    let item = state
        .team(&team)
        .expect("team in state")
        .item("1.1".parse().unwrap())
        .expect("item in team");
    assert!(
        matches!(item.phase(), ItemPhase::InReview { .. }),
        "closed PR must leave item in review, was: {:?}",
        item.phase()
    );
}

#[tokio::test]
async fn a_pr_read_failure_leaves_the_item_in_review_and_retries() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep"),
            investigator("inv-r1", "sleeping"),
            investigator("inv-r2", "sleeping"),
        ],
        1,
        false,
    )
    .await;
    let layer = HistoryLayer::deferred(LogLevel::Info, rig.history_test_clock(), Secrets::default());
    rig.start_with_log_layer(layer).await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;

    rig.github.fail_calls_to("GET", "/repos/octo/example/pulls/1", 500);

    rig.advance_history_days(1);
    rig.wait_for("logged failure of the merged PR poll", || {
        Reader::open(&rig.home.history_file())
            .unwrap()
            .daemon_logs()
            .unwrap()
            .iter()
            .any(|entry| {
                entry.event() == LogEvent::GithubCallFailed
                    && entry.message() == "a pull request cannot be read: it is looked at again in a while"
            })
    })
    .await;

    let state = rig.state();
    let item = state
        .team(&team)
        .expect("team in state")
        .item("1.1".parse().unwrap())
        .expect("item in team");
    assert!(
        matches!(item.phase(), ItemPhase::InReview { .. }),
        "failed read must leave item in review, was: {:?}",
        item.phase()
    );

    rig.github.answer_calls_to("GET", "/repos/octo/example/pulls/1");
    rig.github.merged_by_a_human(1);

    rig.advance_history_days(1);

    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();
}

/// Exercises publication after GitHub ends a PR, with the scheduler held between looks.
#[expect(
    clippy::too_many_lines,
    reason = "the end-to-end publication fixture keeps scheduler control and side-effect assertions together"
)]
async fn ended_fix_publication(merged: bool) -> Vec<agent_core::log::LogEntry> {
    use super::publish::{Attempt, Site};
    use super::rig::git;
    use crate::daemon::owner::fixture::Daemon;
    use crate::daemon::owner::teams::Look;
    use crate::daemon::pr::{Publication, Publish};
    use agent_core::history::MaxTextBytes;
    use agent_core::state::Timestamp;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Setup, TracingReporter};
    use std::sync::Arc;
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,sleep"),
            investigator("inv-r1", "review-reasons"),
            investigator("inv-r2", "review-reasons"),
        ],
        1,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.item_where("1.1", "fixing", |phase| matches!(phase, ItemPhase::Fixing { .. }))
        .await;
    rig.stop().await.unwrap();

    let mut daemon = Daemon::new(&rig.state(), None);
    daemon.home = rig.home.clone();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.parts.clock = rig.history_test_clock();
    let now = Timestamp::now(&owner.parts.clock).unwrap();
    let mut lead = owner.lead_of(&team).unwrap();
    lead.done = true;
    let item = owner
        .parts
        .state
        .team(&team)
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap();
    let ItemPhase::Fixing { pr, .. } = item.phase() else {
        panic!("fixing item")
    };
    let publication = Publication {
        head_branch: pr.branch.clone(),
        publish: Publish::Update {
            pr: pr.clone(),
            fixing: vec![item.id()],
            joining: Vec::new(),
        },
    };
    let prompts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = owner.parts.settings.config.language();
    let pulls = super::Pulls::new(
        Arc::new(
            agent_runtime::autopilot_prompts::AutopilotPrompts::load(&prompts, language)
                .await
                .unwrap(),
        ),
        Arc::new(
            agent_runtime::checks_prompts::ChecksPrompts::load(&prompts, language)
                .await
                .unwrap(),
        ),
        &owner.parts.settings,
    )
    .unwrap()
    .unwrap();
    let worktree = rig.worktree(&tasks[0]);
    std::fs::write(worktree.join("fix.txt"), "fix after review\n").unwrap();
    git(&worktree, &["add", "fix.txt"]);
    git(&worktree, &["commit", "-qm", "Fix the reviewed item"]);
    let tip = git(&worktree, &["rev-parse", "HEAD"]);
    let mut gate = owner.parts.store.load_gate_record(&lead.task).await.unwrap().unwrap();
    gate.result.head = tip.parse().unwrap();
    owner.parts.store.save_gate_record(&lead.task, &gate).await.unwrap();
    let Publish::Update { pr, .. } = &publication.publish else {
        panic!("fixing publication")
    };
    if merged {
        rig.github.merged_by_a_human(1);
    } else {
        rig.github.closed_by_a_human(1);
    }
    owner.watch.merged_polled.insert((team.clone(), pr.number), now);
    let comments = rig.github.comments(1);
    let patches = rig.github.calls("PATCH", "/repos/octo/example/pulls/1").len();
    let remote = rig.remote_tip(publication.head_branch.as_str());

    let logs_dir = tempfile::tempdir().unwrap();
    let logs_path = logs_dir.path().join("history.db");
    let started = History::start(
        HistoryDb::open(&logs_path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Info,
        owner.parts.clock.clone(),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    async {
        for _ in 0..3 {
            let attempt = owner
                .try_publish(
                    Site {
                        pulls: &pulls,
                        team: &team,
                        lead: &lead,
                    },
                    &publication,
                    now,
                )
                .await
                .unwrap();
            assert!(matches!(attempt, Attempt::Nothing), "an ended PR must not be published");
            assert_eq!(rig.github.comments(1), comments);
            assert_eq!(rig.github.calls("PATCH", "/repos/octo/example/pulls/1").len(), patches);
            assert_eq!(rig.remote_tip(publication.head_branch.as_str()), remote);
        }
    }
    .with_subscriber(dispatch)
    .await;
    if merged {
        assert!(!owner.watch.merged_polled.contains_key(&(team.clone(), pr.number)));
        owner
            .complete_merged_elsewhere(&pulls, &team, &mut Look::default())
            .await
            .unwrap();
        let state = owner.parts.state.team(&team).unwrap();
        assert!(matches!(
            state.item("1.1".parse().unwrap()).unwrap().phase(),
            ItemPhase::Done {
                completion: Completion::Merged { .. }
            }
        ));
        assert_eq!(state.rounds().last().unwrap().ended(), Some(RoundEnd::Merged));
    } else {
        assert!(matches!(
            owner
                .parts
                .state
                .team(&team)
                .unwrap()
                .item("1.1".parse().unwrap())
                .unwrap()
                .phase(),
            ItemPhase::Fixing { .. }
        ));
    }
    started.writer.close().unwrap();
    let logs = Reader::open(&logs_path).unwrap().daemon_logs().unwrap();
    let skipped: Vec<_> = logs
        .iter()
        .filter(|entry| entry.event().as_str() == "publish_skipped")
        .collect();
    assert_eq!(skipped.len(), 3);
    for entry in skipped {
        assert_eq!(entry.level(), LogLevel::Info);
        assert_eq!(
            entry.fields().get("reason"),
            Some(&serde_json::json!("pull_request_not_open"))
        );
        assert_eq!(entry.team(), Some(&team));
        assert_eq!(entry.fields().get("pr"), Some(&serde_json::json!("1")));
    }
    logs
}

#[tokio::test]
async fn a_fix_pass_on_a_merged_pr_posts_no_update_comment_and_pushes_nothing() {
    ended_fix_publication(true).await;
}

#[tokio::test]
async fn a_fix_pass_on_a_closed_pr_posts_no_update_comment() {
    let mut observed = std::collections::BTreeSet::new();
    record_publish_skipped(&mut observed).await;
    assert_eq!(observed.len(), 1);
}

/// Adds the event observed at the real closed-PR publication boundary to exhaustive coverage.
pub(in crate::daemon::owner) async fn record_publish_skipped(observed: &mut std::collections::BTreeSet<LogEvent>) {
    for entry in ended_fix_publication(false).await {
        if entry.event().as_str() == "publish_skipped" {
            observed.insert(entry.event());
        }
    }
}
