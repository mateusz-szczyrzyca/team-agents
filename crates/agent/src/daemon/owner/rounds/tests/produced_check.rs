//! Checking an item's `Produces:` task list at the round's tip before a review is requested.

use std::time::Duration;

use agent_core::config::Secrets;
use agent_core::ids::{RoundId, TeamId};
use agent_core::log::{LogEvent, LogLevel};
use agent_core::state::{ItemPhase, MergeMode};
use agent_core::status::TaskStatus;
use agent_runtime::history::{HistoryLayer, Reader};

use super::rig::{PATIENCE, Rig, investigator, normal};

/// A single-item task list whose item 1.1 produces `tasks/follow-up.md`.
const PRODUCES_LIST: &str = "\
Research the next milestone and write its task list.

1. Research
[ ] 1.1 Write the follow-up task list
    Produces: task-list tasks/follow-up.md
";

/// A member script that commits an unrelated file without creating `tasks/follow-up.md`.
const SCRIPT_MISSING: &str = "\
echo 'notes' > notes.txt
git add notes.txt
commit -m 'Add research notes'
";

/// A member script that commits `tasks/follow-up.md` with a suspect line that `check_like_run` refuses.
const SCRIPT_REFUSED: &str = "\
mkdir -p tasks
cat <<'EOF' > tasks/follow-up.md
Follow-up work.

## [ ] 1.1 Heading item

1. Next
[ ] 1.1 Real item
EOF
git add tasks/follow-up.md
commit -m 'Write invalid produced task list'
";

/// A member script that commits a valid `tasks/follow-up.md` accepted by `check_like_run`.
const SCRIPT_GOOD: &str = "\
mkdir -p tasks
cat <<'EOF' > tasks/follow-up.md
Follow-up work.

1. Next
[ ] 1.1 Do the next thing
EOF
git add tasks/follow-up.md
commit -m 'Write valid produced task list'
";

/// Builds a per-item rig with no `[repos.example.checks]` section so the check runs via `check_before_publish` even
/// without repository checks configured.
async fn produced_rig(member_scenario: &'static str, script_name: &str, script_body: &str) -> Rig {
    let rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", member_scenario),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        true,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}publication = \"per-item\"\n")).unwrap();

    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(
        scripts.join(format!("{script_name}.sh")),
        format!(
            "set -eu\ncommit() {{ git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q \"$@\"; }}\n{script_body}"
        ),
    )
    .unwrap();
    rig
}

/// Starts the rig with a history log layer so `ChecksDecided` events can be asserted.
async fn start_logged(rig: &mut Rig) {
    let layer = HistoryLayer::deferred(LogLevel::Info, rig.history_test_clock(), Secrets::default());
    rig.start_with_log_layer(layer).await;
}

/// Count of `checks_decided` log entries with `outcome == "sent_back"` and `reason == "produced_list"`.
fn sent_back_count(rig: &Rig) -> usize {
    Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|entry| {
            entry.event() == LogEvent::ChecksDecided
                && entry.fields().get("outcome").and_then(|v| v.as_str()) == Some("sent_back")
                && entry.fields().get("reason").and_then(|v| v.as_str()) == Some("produced_list")
        })
        .count()
}

/// Whether item 1.1 of `team` has reached `ItemPhase::InReview`.
fn in_review(rig: &Rig, team: &TeamId) -> bool {
    rig.state()
        .team(team)
        .and_then(|t| t.item("1.1".parse().unwrap()))
        .is_some_and(|item| matches!(item.phase(), ItemPhase::InReview { .. }))
}

/// What the daemon says `round` waits for, read through `Command::Show`.
async fn waits_for(rig: &Rig, round: RoundId) -> Option<String> {
    use agent_core::protocol::{Client, Command, Reply, ShowRequest, Target};
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Show(ShowRequest {
                target: Target::Round(round),
            }),
        )
        .await
        .unwrap();
    let Reply::Round { round } = reply else {
        panic!("expected the detail of a round: {reply:?}");
    };
    round.waiting
}

#[tokio::test]
async fn a_missing_produced_list_sends_the_round_back() {
    let mut rig = produced_rig("script:missing,done:First,sleep", "missing", SCRIPT_MISSING).await;
    start_logged(&mut rig).await;
    let (team, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            PRODUCES_LIST,
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;

    rig.wait_for("send-back or review", || {
        sent_back_count(&rig) > 0 || in_review(&rig, &team)
    })
    .await;
    assert_eq!(sent_back_count(&rig), 1, "expected one produced_list send-back");
    assert!(
        !in_review(&rig, &team),
        "round must not go to review when produced list is missing"
    );

    let prompt = rig.prompt(&tasks[1], 2).await;
    assert!(
        prompt.contains("tasks/follow-up.md"),
        "lead's prompt must name the missing path, got:\n{prompt}"
    );
}

#[tokio::test]
async fn a_refused_produced_list_sends_the_round_back_with_its_error() {
    let mut rig = produced_rig("script:bad,done:First,sleep", "bad", SCRIPT_REFUSED).await;
    start_logged(&mut rig).await;
    let (team, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            PRODUCES_LIST,
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;

    rig.wait_for("send-back or review", || {
        sent_back_count(&rig) > 0 || in_review(&rig, &team)
    })
    .await;
    assert_eq!(sent_back_count(&rig), 1, "expected one produced_list send-back");
    assert!(
        !in_review(&rig, &team),
        "round must not go to review when produced list is refused"
    );

    let prompt = rig.prompt(&tasks[1], 2).await;
    assert!(
        prompt.contains("tasks/follow-up.md"),
        "lead's prompt must name the produced path, got:\n{prompt}"
    );
    assert!(
        prompt.contains("line 3"),
        "lead's prompt must include the check_like_run error, got:\n{prompt}"
    );
}

#[tokio::test]
async fn a_good_produced_list_goes_to_review() {
    let mut rig = produced_rig("script:good,done:First,sleep", "good", SCRIPT_GOOD).await;
    start_logged(&mut rig).await;
    let (team, _tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            PRODUCES_LIST,
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;

    rig.wait_for("review or send-back", || {
        in_review(&rig, &team) || sent_back_count(&rig) > 0
    })
    .await;
    assert!(in_review(&rig, &team), "valid produced list must proceed to review");
    assert_eq!(sent_back_count(&rig), 0, "valid produced list must not be sent back");
}

#[tokio::test]
async fn the_same_tip_is_not_sent_back_twice() {
    let mut rig = produced_rig("script:missing,done:First,done:Second,sleep", "missing", SCRIPT_MISSING).await;
    start_logged(&mut rig).await;
    let (team, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            PRODUCES_LIST,
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;

    rig.wait_for("first send-back or review", || {
        sent_back_count(&rig) > 0 || in_review(&rig, &team)
    })
    .await;
    assert_eq!(sent_back_count(&rig), 1, "expected first send-back");
    let prompt = rig.prompt(&tasks[1], 2).await;
    assert!(
        prompt.contains("tasks/follow-up.md"),
        "lead's prompt must name the missing path, got:\n{prompt}"
    );

    // Wait for run 2 to finish on the same tip and for the daemon's next publish look to hold it without sending back again.
    rig.wait_for("run 2 done", || {
        rig.state()
            .team(&team)
            .and_then(|t| {
                t.crew()
                    .roster()
                    .into_iter()
                    .find(|(_, m)| m.task() == &tasks[1])
                    .map(|(_, m)| m.runs().len() >= 2 && m.status() == TaskStatus::Waiting)
            })
            .unwrap_or(false)
    })
    .await;
    let round = rig.state().team(&team).unwrap().rounds().last().unwrap().id().clone();
    let waiting = tokio::time::timeout(PATIENCE, async {
        loop {
            if sent_back_count(&rig) > 1 {
                return "sent_back_twice".to_owned();
            }
            if let Some(line) = waits_for(&rig, round.clone()).await
                && line.starts_with("an answer of the human")
            {
                return line;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("round should settle into Waiting on the second look at the same tip");

    assert!(
        waiting.starts_with("an answer of the human"),
        "same tip must be held without sending back twice, got: {waiting}"
    );
    assert_eq!(sent_back_count(&rig), 1, "same tip must not be sent back twice");
    assert!(!in_review(&rig, &team), "same broken tip must not go to review");
    let runs = rig
        .state()
        .team(&team)
        .unwrap()
        .crew()
        .roster()
        .into_iter()
        .find(|(_, m)| m.task() == &tasks[1])
        .unwrap()
        .1
        .runs()
        .len();
    assert_eq!(runs, 2, "member must not be woken for a third run on the same tip");
}
