//! Tests for pull requests merged or closed on GitHub outside the daemon's regular merge flow.

use super::rig::{ONE, PARALLEL, Rig, investigator, normal};
use agent_core::config::Secrets;
use agent_core::log::{LogEvent, LogLevel};
use agent_core::protocol::{Client, Command, Reply, StatusRequest};
use agent_core::state::{Completion, ItemPhase, MergeMode, RoundEnd};
use agent_core::status::TaskStatus;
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
        publisher: lead.task.clone(),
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

/// Integrate the finished item of the first feature on the task branch, so that the lead publishes its own pull request.
const LEAD_A: &str = r#"set -eu
for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/*/*-1.1'); do
  git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false merge --no-edit "$other"
done
"#;

/// Integrate the finished items that waited for the lead's pull request to merge.
const LEAD_B: &str = r#"set -eu
for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/*/*-2.1' 'refs/heads/agents/*/*-3.1'); do
  git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false merge --no-edit "$other"
done
"#;

/// Holds the first lead run after the test requests the merge, so its running state is observable.
fn hold_post_merge_lead(rig: &Rig) {
    let script = r"set -eu
if [ ! -f 'HOME_DIR/merge-requested' ]; then
  exit 0
fi
: > 'HOME_DIR/lead-started-after-merge'
for attempt in $(seq 1 3600); do
  if [ -f 'HOME_DIR/release-lead' ]; then
    break
  fi
  sleep 0.05
done
test -f 'HOME_DIR/release-lead'
"
    .replace("HOME_DIR", &rig.home.root().display().to_string());
    std::fs::write(
        rig.home.root().join("fake-scripts/lead-b.sh"),
        format!("{script}{LEAD_B}"),
    )
    .unwrap();
}

/// Measures the merge wake from a settled lead rather than assuming how earlier messages were combined.
async fn assert_one_post_merge_lead_run(rig: &Rig, task: &agent_core::ids::TaskId) {
    // Status replies arrive between daemon turns; let the earlier DONE messages reach the sleeping lead first.
    for _ in 0..3 {
        let reply = crate::client::Connection::connect(&rig.home.socket_file())
            .await
            .unwrap()
            .request(Client::Cli, Command::Status(StatusRequest { target: None }))
            .await
            .unwrap();
        assert!(matches!(reply, Reply::Teams { .. }), "{reply:?}");
    }
    rig.status_is(task, TaskStatus::Waiting).await;
    let before = rig.runs(task);
    std::fs::write(rig.home.root().join("merge-requested"), "").unwrap();
    rig.github.merged_by_a_human(1);
    rig.wait_for("the lead to start after the merge", || {
        rig.home.root().join("lead-started-after-merge").exists()
    })
    .await;
    rig.status_is(task, TaskStatus::Running).await;
    assert_eq!(rig.runs(task), before + 1, "the merge wakes the lead exactly once");
}

/// A list whose later items are in features of their own, so that two members finish them while the pull request of the
/// first feature is open.
const LATER_FEATURES: &str = "\
Build the things.

1. First
[ ] 1.1 One
    Do one.

2. Second
[ ] 2.1 Two
    Do two.

3. Third
[ ] 3.1 Three
    Do three.
";

/// The messages the bus of `rig` has written, one JSON object per line of `messages.jsonl`. A missing file means no
/// message yet; any other I/O error fails the test rather than hiding a message.
fn bus_messages(rig: &Rig) -> Vec<serde_json::Value> {
    let path = rig.home.root().join("bus/messages.jsonl");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => panic!("cannot read the bus messages {}: {error}", path.display()),
    };
    text.lines()
        .map(|line| serde_json::from_str(line).expect("a bus message is one JSON object per line"))
        .collect()
}

/// How many times a DONE notice for `item` was written to the bus.
fn count_done(rig: &Rig, item: &str) -> usize {
    let needle = format!("reported DONE on item {item}");
    bus_messages(rig)
        .iter()
        .filter(|message| message["text"].as_str().is_some_and(|text| text.contains(&needle)))
        .count()
}

// Rule (#555): a member that finished on another open round while the lead's pull request was open is told DONE again
// when the pull request merges, so that the lead is woken for the work that waited for the merge.
#[tokio::test]
async fn a_member_done_while_the_lead_pr_is_open_is_told_again_when_the_pr_merges() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,script:lead-a,script:lead-b"),
            normal("claude-1", "commit-clean"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        1,
        true,
    )
    .await;
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("lead-a.sh"), LEAD_A).unwrap();
    hold_post_merge_lead(&rig);
    rig.start().await;
    let (_, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            PARALLEL,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;

    // A (1.1) is open, and the member finished item 2.1 after it: B waits for A to merge, and nothing is resent yet.
    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    rig.wait_for("the member to report DONE on item 2.1", || count_done(&rig, "2.1") == 1)
        .await;
    assert_eq!(count_done(&rig, "2.1"), 1, "no resend while the pull request is open");

    // The human merges A on GitHub: the member of B is told DONE again, and the lead is woken for B.
    assert_one_post_merge_lead_run(&rig, &tasks[0]).await;
    rig.wait_for("the resend of the DONE notice", || count_done(&rig, "2.1") == 2)
        .await;
    rig.stop().await.unwrap();
    assert_eq!(
        count_done(&rig, "2.1"),
        2,
        "the notice is sent once, not again after the wake"
    );
}

// Rule (#555): two members finished while the lead's pull request was open are both told DONE again when it merges, and
// the lead is woken once for them.
#[tokio::test]
async fn two_members_done_while_the_lead_pr_is_open_are_both_told_again_and_wake_the_lead_once() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,script:lead-a,script:lead-b"),
            normal("claude-1", "commit-clean"),
            normal("claude-2", "script:wait-then-work"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        1,
        true,
    )
    .await;
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("lead-a.sh"), LEAD_A).unwrap();
    hold_post_merge_lead(&rig);
    // The member of 2.1 works only once A is published: the script reads the saved state.
    let wait_then_work = r#"set -eu
state="STATE_FILE"
while ! grep -q '"in_review"' "$state" 2>/dev/null; do
  sleep 0.05
done
echo 'two' > two.txt
git add two.txt
git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q -m 'Work the second item'
"#
    .replace("STATE_FILE", &rig.home.state_file().display().to_string());
    std::fs::write(scripts.join("wait-then-work.sh"), wait_then_work).unwrap();
    rig.start().await;
    let (_, tasks) = rig
        .run(
            &["inv-lead", "claude-1", "claude-2"],
            LATER_FEATURES,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;

    // A (1.1) is open; both members finished their later items, and nothing is resent yet.
    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    rig.wait_for("both members to report DONE", || {
        count_done(&rig, "2.1") == 1 && count_done(&rig, "3.1") == 1
    })
    .await;
    assert_eq!(count_done(&rig, "2.1"), 1, "no resend while the pull request is open");
    assert_eq!(count_done(&rig, "3.1"), 1, "no resend while the pull request is open");

    // The human merges A on GitHub: both members are told DONE again, and the lead is woken once.
    assert_one_post_merge_lead_run(&rig, &tasks[0]).await;
    rig.wait_for("the resends of the DONE notices", || {
        count_done(&rig, "2.1") == 2 && count_done(&rig, "3.1") == 2
    })
    .await;
    rig.stop().await.unwrap();
    assert_eq!(
        count_done(&rig, "2.1"),
        2,
        "each member is told once more, not again after the wake"
    );
    assert_eq!(
        count_done(&rig, "3.1"),
        2,
        "each member is told once more, not again after the wake"
    );
}

// Rule (#555): a member whose newest run did not end DONE is not told again when the lead's pull request merges: its
// round did not wait for the merge, and nobody is woken.
#[tokio::test]
async fn a_member_whose_newest_run_did_not_end_done_is_not_told_again_when_the_pr_merges() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,script:lead-a"),
            normal("claude-1", "commit-clean,sleep"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        1,
        true,
    )
    .await;
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("lead-a.sh"), LEAD_A).unwrap();
    rig.start().await;
    let (_, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            PARALLEL,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;

    // A (1.1) is open, and the member's run on item 2.1 ended without DONE.
    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    rig.wait_for("the member's run on item 2.1", || rig.runs(&tasks[1]) == 2)
        .await;
    assert_eq!(count_done(&rig, "1.1"), 1);
    assert_eq!(count_done(&rig, "2.1"), 0);

    // The human merges A on GitHub: no DONE notice is resent, and the lead is not woken.
    rig.github.merged_by_a_human(1);
    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    assert_eq!(
        rig.runs(&tasks[0]),
        2,
        "a member that did not end DONE wakes nobody after the merge"
    );
    assert_eq!(count_done(&rig, "1.1"), 1);
    assert_eq!(count_done(&rig, "2.1"), 0);
    // A resend would be queued after the item turned Done, so it is looked for only once the daemon has stopped.
    rig.stop().await.unwrap();
    assert_eq!(
        count_done(&rig, "2.1"),
        0,
        "a member that did not end DONE is not told again after the daemon settled"
    );
}
