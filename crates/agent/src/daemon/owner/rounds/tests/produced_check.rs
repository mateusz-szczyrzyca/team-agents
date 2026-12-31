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

/// A single-item task list with no `Produces:` line.
const PLAIN_LIST: &str = "\
Normal work with no produced task list.

1. Work
[ ] 1.1 Do normal work
";

/// Opens a production owner on a stopped rig so `check_produced_lists` can be called directly.
async fn open_owner(rig: &Rig) -> (crate::daemon::owner::Owner, Option<agent_runtime::history::Writer>) {
    use std::path::Path;
    use std::str::FromStr;
    use std::sync::Arc;

    use agent_runtime::agentbus::AgentBus;
    use agent_runtime::autopilot_prompts::AutopilotPrompts;
    use agent_runtime::checks_prompts::ChecksPrompts;
    use agent_runtime::harness_prompts::HarnessPrompts;
    use agent_runtime::process::Supervisor;
    use agent_runtime::prompts::PromptLoader;
    use agent_runtime::questions_prompts::QuestionsPrompts;
    use agent_runtime::run::{EngineParts, RunEngine, RunTimings};
    use agent_runtime::settings::Settings;
    use agent_runtime::team_prompts::TeamPrompts;
    use rand::{SeedableRng, rngs::StdRng};
    use tokio::sync::{broadcast, mpsc};
    use tokio_util::sync::CancellationToken;

    use super::rig::open_store;
    use crate::daemon::owner::{MAX_RUNS, Owner, OwnerParts, Pulls};

    let store = open_store(rig).await;
    let settings = Arc::new(Settings::load(&rig.home).await.unwrap());
    let prompts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = settings.config.language();
    let texts = Arc::new(HarnessPrompts::load(&prompts, language).await.unwrap());
    let opened = crate::daemon::history::open(&settings, &rig.home).await;
    let engine = RunEngine::new(EngineParts {
        store: Arc::clone(&store),
        texts: Arc::clone(&texts),
        config: Arc::new(settings.config.clone()),
        secrets: Arc::new(settings.secrets.clone()),
        supervisor: Supervisor::new(MAX_RUNS),
        clock: rig.history_test_clock(),
        local_offset: time::UtcOffset::UTC,
        timings: RunTimings {
            poll: Duration::from_millis(20),
            hang: Duration::from_secs(20),
            stop_grace: Duration::from_secs(5),
        },
        agent_binary_dir: agent_core::config::AbsolutePath::from_str("/opt/bin").unwrap(),
    })
    .with_history(opened.history.clone());
    let (notices, _deliveries) = mpsc::channel(64);
    let (events, _kept) = broadcast::channel(64);
    let pulls = Pulls::new(
        Arc::new(AutopilotPrompts::load(&prompts, language).await.unwrap()),
        Arc::new(ChecksPrompts::load(&prompts, language).await.unwrap()),
        &settings,
    )
    .unwrap()
    .unwrap();
    let parts = OwnerParts {
        state: store.load().await.unwrap(),
        team_texts: Arc::new(TeamPrompts::load(&prompts, language).await.unwrap()),
        question_texts: Arc::new(QuestionsPrompts::load(&prompts, language).await.unwrap()),
        rules: Arc::new(PromptLoader::load(&prompts, language).await.unwrap()),
        bus: AgentBus::new(
            settings.config.binaries().agentbus.clone(),
            rig.home.absolute_root().clone(),
        ),
        opens: None,
        engine,
        clock: rig.history_test_clock(),
        rng: StdRng::seed_from_u64(88),
        notices,
        events,
        zone: agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        tick: Duration::from_millis(25),
        store,
        notifier: agent_runtime::notify::Notifier::from_config(
            settings.config.notifications(),
            &rig.home,
            &settings.secrets,
        ),
        free_space: agent_runtime::disk::SharedFreeSpace::new(rig.free_space.clone()),
        settings,
        texts,
    };
    (
        Owner::new(parts, CancellationToken::new())
            .with_history(opened.history)
            .with_pulls(pulls),
        opened.writer,
    )
}

#[tokio::test]
async fn a_round_without_produces_is_not_read_at_all() {
    use std::num::NonZeroU32;
    use std::str::FromStr;

    use agent_core::config::AbsolutePath;
    use agent_runtime::git::{CommitIdentity, Git};

    use crate::daemon::owner::rounds::checks::Reviewing;
    use crate::daemon::owner::rounds::publish::{Ready, Site};

    let mut rig = produced_rig("script:refused,done:Done,sleep", "refused", SCRIPT_REFUSED).await;
    start_logged(&mut rig).await;
    let (team, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            PLAIN_LIST,
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;

    rig.wait_for("plain round enters review", || {
        in_review(&rig, &team) || sent_back_count(&rig) > 0
    })
    .await;
    assert!(in_review(&rig, &team), "round without Produces must go to review");
    assert_eq!(sent_back_count(&rig), 0, "round without Produces must not be sent back");

    rig.stop().await.expect("stop rig");

    // Verify directly that `check_produced_lists` does not call `git.file_at` when no item declares `Produces:`:
    // pass a `Git` handle pointing to a nonexistent directory, which would fail if any git read were attempted.
    let (owner, writer) = open_owner(&rig).await;
    let task = &tasks[1];
    let lead = owner.lead_of(&team).expect("lead of team");
    let record = owner
        .parts
        .store
        .load_gate_record(task)
        .await
        .expect("load gate record")
        .expect("gate record exists");
    let missing_dir = rig.home.root().join("does-not-exist");
    let identity = CommitIdentity::new("Fixture Author".to_owned(), "fixture@example.com".to_owned(), None);
    let ready = Ready {
        git: Git::new(AbsolutePath::from_str(missing_dir.to_str().unwrap()).unwrap(), identity),
        tip: record.result.head.clone(),
        record,
    };
    let remote = rig.github.pulls().into_iter().next().expect("open PR");
    let branch = remote.head.parse().expect("branch name");
    let items = ["1.1".parse().expect("item id")];
    let pulls = owner.pulls.clone().expect("pulls");
    let site = Site {
        pulls: &pulls,
        team: &team,
        lead: &lead,
    };
    let reviewing = Reviewing {
        items: &items,
        ready: &ready,
        branch: &branch,
        pr: agent_core::state::PrNumber::new(NonZeroU32::new(remote.number).expect("non-zero PR")),
        description: &remote.body,
    };
    assert_eq!(
        owner
            .check_produced_lists(site, &reviewing)
            .await
            .expect("must not invoke git when no item declares Produces"),
        None
    );
    drop(owner);
    drop(writer);
}

#[tokio::test]
async fn a_repeated_broken_tip_notifies_the_human_directly() {
    let mut rig = produced_rig(
        "script:missing,done:First,done:StillMissing,sleep",
        "missing",
        SCRIPT_MISSING,
    )
    .await;
    start_logged(&mut rig).await;
    let (team, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            PRODUCES_LIST,
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;

    rig.wait_for("first send-back", || {
        sent_back_count(&rig) > 0 || in_review(&rig, &team)
    })
    .await;
    assert_eq!(sent_back_count(&rig), 1, "expected first send-back");

    rig.wait_for("run 2 done on unchanged tip", || {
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
    .expect("round should settle into waiting for human");

    assert!(
        waiting.starts_with("an answer of the human"),
        "expected round to wait for human instruction, got: {waiting}"
    );
    assert_eq!(sent_back_count(&rig), 1, "same tip must not be sent back twice");
    let notices = rig.notifications();
    assert!(
        notices
            .iter()
            .any(|text| text.contains("produced task list check failed") && text.contains("tasks/follow-up.md")),
        "expected a direct human notification naming the produced-list failure, got: {notices:?}"
    );
}

#[tokio::test]
async fn the_same_tip_is_not_sent_back_twice_across_a_daemon_restart() {
    let mut rig = produced_rig(
        "script:missing,done:First,done:StillMissing,done:AfterRestart,sleep",
        "missing",
        SCRIPT_MISSING,
    )
    .await;
    start_logged(&mut rig).await;
    let (team, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            PRODUCES_LIST,
            MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;

    rig.wait_for("first send-back", || {
        sent_back_count(&rig) > 0 || in_review(&rig, &team)
    })
    .await;
    assert_eq!(sent_back_count(&rig), 1, "expected first send-back");

    rig.wait_for("run 2 done on unchanged tip", || {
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
    .expect("round should settle into waiting before restart");
    assert!(
        waiting.starts_with("an answer of the human"),
        "expected waiting before restart, got: {waiting}"
    );
    assert_eq!(sent_back_count(&rig), 1, "expected single send-back before restart");

    // Restart the daemon and verify the same tip is still held without a second send-back.
    rig.stop().await.expect("stop rig");
    start_logged(&mut rig).await;

    let after_restart = tokio::time::timeout(PATIENCE, async {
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
    .expect("round should settle into waiting after restart");

    assert!(
        after_restart.starts_with("an answer of the human"),
        "same tip must stay held after restart, got: {after_restart}"
    );
    assert_eq!(
        sent_back_count(&rig),
        1,
        "same tip must not be sent back twice across restart"
    );
    assert!(
        !in_review(&rig, &team),
        "same broken tip must not go to review after restart"
    );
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
    assert_eq!(runs, 2, "member must not be woken for a third run after restart");
}
