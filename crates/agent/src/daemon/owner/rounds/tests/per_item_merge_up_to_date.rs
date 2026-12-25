//! The harness updates and gates approved per-item PRs before merging them.

use std::collections::BTreeSet;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use agent_core::config::Secrets;
use agent_core::history::MaxTextBytes;
use agent_core::log::{LogEvent, LogLevel};
use agent_core::state::{ItemPhase, MergeMode};
use agent_runtime::agentbus::AgentBus;
use agent_runtime::harness_prompts::HarnessPrompts;
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup, TracingReporter, Writer};
use agent_runtime::process::Supervisor;
use agent_runtime::prompts::PromptLoader;
use agent_runtime::questions_prompts::QuestionsPrompts;
use agent_runtime::run::{EngineParts, RunEngine, RunTimings};
use agent_runtime::settings::Settings;
use agent_runtime::team_prompts::TeamPrompts;
use rand::{SeedableRng, rngs::StdRng};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use super::rig::{ONE, PARALLEL, Rig, investigator, normal, open_store};
use crate::daemon::owner::teams::Look;
use crate::daemon::owner::{MAX_RUNS, Owner, OwnerParts, Pulls};
use agent_runtime::autopilot_prompts::AutopilotPrompts;
use agent_runtime::checks_prompts::ChecksPrompts;

/// Holds channel consumers while the test drives the same owner methods as the daemon loop.
struct Stepped {
    /// The production owner, with real engine, store and history.
    owner: Owner,
    /// The history writer to drain before restarting.
    writer: Option<Writer>,
    /// Notices are retained until settlement completes.
    _notices: mpsc::Receiver<crate::daemon::notifier::Delivery>,
    /// Events are retained until settlement completes.
    _events: broadcast::Receiver<agent_core::protocol::Event>,
}

/// Open a production owner without its scheduling loop, so the crash boundary requires no timing race.
async fn stepped(rig: &Rig) -> Stepped {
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
    let (notices, deliveries) = mpsc::channel(64);
    let (events, kept) = broadcast::channel(64);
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
    Stepped {
        owner: Owner::new(parts, CancellationToken::new())
            .with_history(opened.history)
            .with_pulls(pulls),
        writer: opened.writer,
        _notices: deliveries,
        _events: kept,
    }
}

/// Prepare two independent commits and approved PRs without allowing the running fixture to merge them.
async fn approved_pair(per_item: bool, separate_teams: bool) -> (Rig, Vec<agent_core::ids::TeamId>) {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "hold"),
            normal("claude-lead-2", "hold"),
            normal("claude-1", "work"),
            normal("claude-2", "script:queue-second"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        true,
    )
    .await;
    {
        let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
        std::fs::write(
            rig.home.config_file(),
            format!("{config}\npublication = \"per-item\"\n"),
        )
        .unwrap();
    }
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(
        scripts.join("queue-second.sh"),
        "set -eu\necho second > second.txt\ngit add second.txt\n\
         export GIT_AUTHOR_NAME=Fake GIT_AUTHOR_EMAIL=fake@example.com GIT_COMMITTER_NAME=Fake GIT_COMMITTER_EMAIL=fake@example.com\n\
         git -c commit.gpgsign=false commit -q -m Second\n",
    )
    .unwrap();
    rig.start().await;
    let teams = if separate_teams {
        let (first, _) = rig
            .run(
                &["claude-lead", "claude-1"],
                ONE,
                MergeMode::NoMerge,
                Some("claude-lead"),
            )
            .await;
        let (second, _) = rig
            .run(
                &["claude-lead-2", "claude-2"],
                ONE,
                MergeMode::NoMerge,
                Some("claude-lead-2"),
            )
            .await;
        vec![first, second]
    } else {
        let (team, _) = rig
            .run(
                &["claude-lead", "claude-1", "claude-2"],
                PARALLEL,
                MergeMode::NoMerge,
                Some("claude-lead"),
            )
            .await;
        vec![team]
    };
    rig.state_where("both pull requests approved", |state| {
        state
            .teams()
            .iter()
            .flat_map(agent_core::state::Team::items)
            .filter(|item| matches!(item.phase(), ItemPhase::Approved { .. }))
            .count()
            == 2
    })
    .await;
    rig.stop().await.unwrap();
    let mut state: serde_json::Value = serde_json::from_slice(&std::fs::read(rig.home.state_file()).unwrap()).unwrap();
    for team in state["teams"].as_array_mut().unwrap() {
        team["merge"] = serde_json::json!("autopilot");
        if !per_item {
            team["publication"] = serde_json::json!("integration");
        }
        for item in team["items"].as_array_mut().unwrap() {
            let phase = &mut item["phase"];
            let number = phase["pr"]["number"].as_u64().unwrap();
            for review in phase["reviews"].as_array_mut().unwrap() {
                review["outcome"]["at"] = serde_json::json!(if number == 1 {
                    "2026-12-05T02:00:00Z"
                } else {
                    "2026-12-05T01:00:00Z"
                });
            }
        }
    }
    std::fs::write(rig.home.state_file(), serde_json::to_vec(&state).unwrap()).unwrap();
    (rig, teams)
}

/// Drive the same frozen selection and merge loop used by `team_life`, without starting scheduling runs.
async fn merge_look(
    owner: &mut Owner,
    teams: &[agent_core::ids::TeamId],
) -> Result<(), crate::daemon::owner::OwnerError> {
    owner.refresh_merge_queue();
    let pulls = owner.pulls.clone().unwrap();
    for team in teams {
        owner.merge_approved(&pulls, team, &mut Look::default()).await?;
    }
    Ok(())
}

#[tokio::test]
async fn per_item_merge_up_to_date_merges_the_current_base_before_trying_github() {
    let (rig, teams) = approved_pair(true, false).await;
    let mut stepped = stepped(&rig).await;
    stepped.owner.refresh_merge_queue();
    let team = &teams[0];
    let number = *stepped.owner.watch.merge_queue.values().next().unwrap();
    let pr = stepped
        .owner
        .approved_pull_requests(team)
        .into_iter()
        .find(|(pr, _)| pr.number == number)
        .unwrap()
        .0;
    let publisher = stepped.owner.pr_publisher(team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    let old_head = super::rig::git(&tree, &["rev-parse", "HEAD"]);

    std::fs::write(rig.repo.join("new-base.txt"), "base advanced\n").unwrap();
    super::rig::git(&rig.repo, &["add", "new-base.txt"]);
    super::rig::git(&rig.repo, &["commit", "-m", "Advance main after approval"]);
    super::rig::git(&rig.repo, &["push", "origin", "HEAD:main"]);
    let base_head = super::rig::git(&rig.repo, &["rev-parse", "HEAD"]);

    merge_look(&mut stepped.owner, &teams).await.unwrap();

    let new_head = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    assert_ne!(new_head, old_head);
    assert_eq!(
        super::rig::git(&tree, &["show", "-s", "--format=%P", "HEAD"]),
        format!("{old_head} {base_head}")
    );
    assert_eq!(
        super::rig::git(&rig.origin, &["rev-parse", pr.branch.as_str()]),
        new_head
    );
    assert_eq!(
        super::rig::git(&tree, &["status", "--porcelain", "--untracked-files=no"]),
        ""
    );
    assert_eq!(
        rig.github
            .pulls()
            .iter()
            .map(|pr| (pr.number, pr.merged))
            .collect::<Vec<_>>(),
        vec![(1, false), (2, false)]
    );
    assert_eq!(
        rig.github
            .requests()
            .iter()
            .filter(|request| request.method == "PUT" && request.target.ends_with("/merge"))
            .count(),
        0
    );
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

/// Polls for the gate of the merged head to answer before the look that records its failure.
const GATE_POLLS: usize = 500;

/// Pause between two polls of the gate's answer.
const GATE_POLL_PAUSE: Duration = Duration::from_millis(20);

/// Records the events of the per-item merge look that production code writes: `merge_queue_next` and
/// `merge_base_updated` when a base moved, and `merge_base_gate_failed` when the gate does not pass on the merged head.
pub(in crate::daemon::owner) async fn record_per_item_merge_events(observed: &mut BTreeSet<LogEvent>) {
    record_base_update(
        "new-base.txt",
        &[LogEvent::MergeQueueNext, LogEvent::MergeBaseUpdated],
        observed,
    )
    .await;
    record_base_update(
        "gate-fails",
        &[LogEvent::MergeBaseUpdated, LogEvent::MergeBaseGateFailed],
        observed,
    )
    .await;
}

/// Advances main by `file`, runs the look under a history layer and checks that each of `expected` was logged.
/// A `gate-fails` file makes the harness gate (`test ! -e gate-fails`) fail on the merged head.
async fn record_base_update(file: &str, expected: &[LogEvent], observed: &mut BTreeSet<LogEvent>) {
    let (rig, teams) = approved_pair(true, false).await;
    let Stepped {
        owner,
        writer,
        _notices,
        _events,
    } = stepped(&rig).await;
    let (gates, jobs) = crate::daemon::gate::GateQueue::new();
    let mut owner = owner.with_gate(gates);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    // The gate service the daemon runs: without it the look cannot start the gate of the merged head.
    let (gate_events, _gate_kept) = tokio::sync::broadcast::channel(64);
    let shutdown = CancellationToken::new();
    let gate_parts = crate::daemon::gate::GateParts {
        store: Arc::clone(&owner.parts.store),
        clock: owner.parts.clock.clone(),
        events: gate_events,
        agent_binary_dir: agent_core::config::AbsolutePath::from_str("/opt/bin").unwrap(),
        agent_path: owner.parts.settings.config.binaries().agent_path.clone(),
        stop_grace: Duration::from_secs(5),
        lock_wait_limit: crate::daemon::gate::LOCK_WAIT_LIMIT,
    };
    let build = crate::daemon::gate::GateConfiguration::from(&owner.parts.settings.config);
    let service = tokio::spawn(crate::daemon::gate::run_configured(
        jobs,
        gate_parts,
        started.history.clone(),
        build,
        shutdown.clone(),
    ));
    let layer = HistoryLayer::new(
        LogLevel::Info,
        owner.parts.clock.clone(),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    Box::pin(async {
        owner.refresh_merge_queue();
        let team = &teams[0];
        let number = *owner.watch.merge_queue.values().next().unwrap();
        let pr = owner
            .approved_pull_requests(team)
            .into_iter()
            .find(|(pr, _)| pr.number == number)
            .unwrap()
            .0;
        let publisher = owner.pr_publisher(team, &pr).unwrap().unwrap();
        let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);

        std::fs::write(rig.repo.join(file), "base advanced\n").unwrap();
        super::rig::git(&rig.repo, &["add", file]);
        super::rig::git(&rig.repo, &["commit", "-m", "Advance main after approval"]);
        super::rig::git(&rig.repo, &["push", "origin", "HEAD:main"]);

        merge_look(&mut owner, &teams).await.unwrap();
        if file == "gate-fails" {
            // The gate of the merged head runs in the background: its answer is read by the next look.
            let head = super::rig::git(&tree, &["rev-parse", "HEAD"]).parse().unwrap();
            for _ in 0..GATE_POLLS {
                if matches!(
                    owner.own_gate_state(&publisher.task, &head),
                    crate::daemon::owner::rounds::publish::Own::Ran { .. }
                ) {
                    break;
                }
                tokio::time::sleep(GATE_POLL_PAUSE).await;
            }
            // The fixed test clock has not moved: the look after the poll interval is the next one for the pull request.
            owner.watch.polled.clear();
            merge_look(&mut owner, &teams).await.unwrap();
        }
    })
    .with_subscriber(dispatch)
    .await;

    shutdown.cancel();
    service.await.unwrap();
    started.writer.close().unwrap();
    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    for event in expected {
        assert!(
            logs.iter().any(|entry| entry.event() == *event),
            "missing {event} in {logs:?}"
        );
        observed.insert(*event);
    }
    drop(owner);
    crate::daemon::history::close(writer).await;
}

/// A gate that fails on the merged head of an approved per-item pull request sends its item back to the holder as a
/// base-gate fix, keeps the failed gate as the cause, and leaves the pull request unmerged.
#[tokio::test]
async fn per_item_base_gate_failure_sends_the_item_back_to_its_holder() {
    let (rig, teams) = approved_pair(true, false).await;
    let Stepped {
        mut owner,
        writer,
        _notices,
        _events,
    } = stepped(&rig).await;
    let (gates, jobs) = crate::daemon::gate::GateQueue::new();
    owner = owner.with_gate(gates);
    let dir = tempfile::tempdir().unwrap();
    let started = History::start(
        HistoryDb::open(&dir.path().join("history.db"), MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let (gate_events, _gate_kept) = tokio::sync::broadcast::channel(64);
    let shutdown = CancellationToken::new();
    let gate_parts = crate::daemon::gate::GateParts {
        store: Arc::clone(&owner.parts.store),
        clock: owner.parts.clock.clone(),
        events: gate_events,
        agent_binary_dir: agent_core::config::AbsolutePath::from_str("/opt/bin").unwrap(),
        agent_path: owner.parts.settings.config.binaries().agent_path.clone(),
        stop_grace: Duration::from_secs(5),
        lock_wait_limit: crate::daemon::gate::LOCK_WAIT_LIMIT,
    };
    let build = crate::daemon::gate::GateConfiguration::from(&owner.parts.settings.config);
    let service = tokio::spawn(crate::daemon::gate::run_configured(
        jobs,
        gate_parts,
        started.history.clone(),
        build,
        shutdown.clone(),
    ));

    owner.refresh_merge_queue();
    let team = &teams[0];
    let number = *owner.watch.merge_queue.values().next().unwrap();
    let pr = owner
        .approved_pull_requests(team)
        .into_iter()
        .find(|(pr, _)| pr.number == number)
        .unwrap()
        .0;
    let publisher = owner.pr_publisher(team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    std::fs::write(rig.repo.join("gate-fails"), "the merged head fails its gate\n").unwrap();
    super::rig::git(&rig.repo, &["add", "gate-fails"]);
    super::rig::git(&rig.repo, &["commit", "-m", "Advance main with a failing gate"]);
    super::rig::git(&rig.repo, &["push", "origin", "HEAD:main"]);

    merge_look(&mut owner, &teams).await.unwrap();
    let head: agent_core::state::CommitId = super::rig::git(&tree, &["rev-parse", "HEAD"]).parse().unwrap();
    for _ in 0..GATE_POLLS {
        if matches!(
            owner.own_gate_state(&publisher.task, &head),
            crate::daemon::owner::rounds::publish::Own::Ran { .. }
        ) {
            break;
        }
        tokio::time::sleep(GATE_POLL_PAUSE).await;
    }
    owner.watch.polled.clear();
    merge_look(&mut owner, &teams).await.unwrap();

    let state = &owner.parts.state;
    let team_state = state.team(team).unwrap();
    let fixing: Vec<_> = team_state
        .items()
        .iter()
        .filter(|item| matches!(item.phase(), ItemPhase::Fixing { .. }))
        .collect();
    assert_eq!(fixing.len(), 1, "the failed gate must send exactly one item back");
    assert_eq!(fixing[0].base_gate_fix_passes().len(), 1);
    assert_eq!(
        rig.github
            .requests()
            .iter()
            .filter(|request| request.method == "PUT" && request.target.ends_with("/merge"))
            .count(),
        0,
        "a pull request whose gate failed is not merged"
    );
    shutdown.cancel();
    service.await.unwrap();
    drop(owner);
    crate::daemon::history::close(writer).await;
}

/// Once the lead has used up its gate send-backs, a gate that fails on the merged head asks the human and sends no item
/// back: the base-gate fix passes are counted against the same budget as the other gate send-backs.
#[tokio::test]
async fn per_item_base_gate_failure_asks_the_human_after_the_send_backs_are_used_up() {
    let (rig, teams) = approved_pair(true, false).await;
    let Stepped {
        mut owner,
        writer,
        _notices,
        _events,
    } = stepped(&rig).await;
    let (gates, jobs) = crate::daemon::gate::GateQueue::new();
    owner = owner.with_gate(gates);
    let dir = tempfile::tempdir().unwrap();
    let started = History::start(
        HistoryDb::open(&dir.path().join("history.db"), MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let (gate_events, _gate_kept) = tokio::sync::broadcast::channel(64);
    let shutdown = CancellationToken::new();
    let gate_parts = crate::daemon::gate::GateParts {
        store: Arc::clone(&owner.parts.store),
        clock: owner.parts.clock.clone(),
        events: gate_events,
        agent_binary_dir: agent_core::config::AbsolutePath::from_str("/opt/bin").unwrap(),
        agent_path: owner.parts.settings.config.binaries().agent_path.clone(),
        stop_grace: Duration::from_secs(5),
        lock_wait_limit: crate::daemon::gate::LOCK_WAIT_LIMIT,
    };
    let build = crate::daemon::gate::GateConfiguration::from(&owner.parts.settings.config);
    let service = tokio::spawn(crate::daemon::gate::run_configured(
        jobs,
        gate_parts,
        started.history.clone(),
        build,
        shutdown.clone(),
    ));

    owner.refresh_merge_queue();
    let team = &teams[0];
    let number = *owner.watch.merge_queue.values().next().unwrap();
    let pr = owner
        .approved_pull_requests(team)
        .into_iter()
        .find(|(pr, _)| pr.number == number)
        .unwrap()
        .0;
    let publisher = owner.pr_publisher(team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    for _ in 0..crate::daemon::owner::rounds::publish::GATE_SEND_BACKS {
        owner
            .parts
            .state
            .escalations_mut()
            .count_send_back(publisher.task.clone());
    }
    std::fs::write(rig.repo.join("gate-fails"), "the merged head fails its gate\n").unwrap();
    super::rig::git(&rig.repo, &["add", "gate-fails"]);
    super::rig::git(&rig.repo, &["commit", "-m", "Advance main with a failing gate"]);
    super::rig::git(&rig.repo, &["push", "origin", "HEAD:main"]);

    merge_look(&mut owner, &teams).await.unwrap();
    let head: agent_core::state::CommitId = super::rig::git(&tree, &["rev-parse", "HEAD"]).parse().unwrap();
    for _ in 0..GATE_POLLS {
        if matches!(
            owner.own_gate_state(&publisher.task, &head),
            crate::daemon::owner::rounds::publish::Own::Ran { .. }
        ) {
            break;
        }
        tokio::time::sleep(GATE_POLL_PAUSE).await;
    }
    owner.watch.polled.clear();
    merge_look(&mut owner, &teams).await.unwrap();

    let team_state = owner.parts.state.team(team).unwrap();
    assert!(
        team_state
            .items()
            .iter()
            .all(|item| !matches!(item.phase(), ItemPhase::Fixing { .. })),
        "no item goes back once the send-backs are used up"
    );
    assert!(
        team_state
            .items()
            .iter()
            .all(|item| item.base_gate_fix_passes().is_empty())
    );
    shutdown.cancel();
    service.await.unwrap();
    drop(owner);
    crate::daemon::history::close(writer).await;
}

/// A commit the holder makes after its approval is not a base merge: the look sends the item back to review, and
/// GitHub is not asked to merge the pull request.
#[tokio::test]
async fn per_item_holder_commit_after_approval_sends_the_item_back_to_review() {
    let (rig, teams) = approved_pair(true, false).await;
    let mut stepped = stepped(&rig).await;
    stepped.owner.refresh_merge_queue();
    let team = &teams[0];
    let number = *stepped.owner.watch.merge_queue.values().next().unwrap();
    let pr = stepped
        .owner
        .approved_pull_requests(team)
        .into_iter()
        .find(|(pr, _)| pr.number == number)
        .unwrap()
        .0;
    let publisher = stepped.owner.pr_publisher(team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);

    std::fs::write(tree.join("holder.txt"), "holder after approval\n").unwrap();
    super::rig::git(&tree, &["add", "holder.txt"]);
    super::rig::git(&tree, &["commit", "-m", "Holder change after approval"]);
    super::rig::git(&tree, &["push", "origin", &format!("HEAD:{}", pr.branch.as_str())]);

    merge_look(&mut stepped.owner, &teams).await.unwrap();

    assert_eq!(
        rig.github
            .pulls()
            .iter()
            .map(|pr| (pr.number, pr.merged))
            .collect::<Vec<_>>(),
        vec![(1, false), (2, false)]
    );
    assert_eq!(
        rig.github
            .requests()
            .iter()
            .filter(|request| request.method == "PUT" && request.target.ends_with("/merge"))
            .count(),
        0
    );
    let back_in_review = stepped
        .owner
        .parts
        .state
        .team(team)
        .unwrap()
        .items()
        .iter()
        .filter(|item| matches!(item.phase(), ItemPhase::InReview { pr: review, .. } if review.number == number))
        .count();
    assert_eq!(back_in_review, 1);
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

/// An approved pull request whose reviewed head the harness no longer keeps cannot be checked for foreign commits: the
/// look sends the item back to review, and GitHub is not asked to merge the pull request.
#[tokio::test]
async fn per_item_approval_without_a_kept_reviewed_tip_sends_the_item_back_to_review() {
    let (rig, teams) = approved_pair(true, false).await;
    let mut stepped = stepped(&rig).await;
    stepped.owner.refresh_merge_queue();
    let team = &teams[0];
    let number = *stepped.owner.watch.merge_queue.values().next().unwrap();
    let pr = stepped
        .owner
        .approved_pull_requests(team)
        .into_iter()
        .find(|(pr, _)| pr.number == number)
        .unwrap()
        .0;
    let publisher = stepped.owner.pr_publisher(team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    super::rig::git(
        &tree,
        &[
            "update-ref",
            "-d",
            &format!("refs/team-agents/reviewed/{}", pr.branch.as_str()),
        ],
    );

    merge_look(&mut stepped.owner, &teams).await.unwrap();

    assert_eq!(
        rig.github
            .pulls()
            .iter()
            .map(|pr| (pr.number, pr.merged))
            .collect::<Vec<_>>(),
        vec![(1, false), (2, false)]
    );
    assert_eq!(
        rig.github
            .requests()
            .iter()
            .filter(|request| request.method == "PUT" && request.target.ends_with("/merge"))
            .count(),
        0
    );
    let back_in_review = stepped
        .owner
        .parts
        .state
        .team(team)
        .unwrap()
        .items()
        .iter()
        .filter(|item| matches!(item.phase(), ItemPhase::InReview { pr: review, .. } if review.number == number))
        .count();
    assert_eq!(back_in_review, 1);
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

/// The harness's own merge of the base, once its gate passed on the merged head, is merged by the next look: the
/// approval holds across that merge.
#[tokio::test]
async fn per_item_base_merge_alone_is_merged_once_its_gate_passed() {
    let (rig, teams) = approved_pair(true, false).await;
    let Stepped {
        owner,
        writer,
        _notices,
        _events,
    } = stepped(&rig).await;
    let (gates, jobs) = crate::daemon::gate::GateQueue::new();
    let mut owner = owner.with_gate(gates);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let (gate_events, _gate_kept) = tokio::sync::broadcast::channel(64);
    let shutdown = CancellationToken::new();
    let gate_parts = crate::daemon::gate::GateParts {
        store: Arc::clone(&owner.parts.store),
        clock: owner.parts.clock.clone(),
        events: gate_events,
        agent_binary_dir: agent_core::config::AbsolutePath::from_str("/opt/bin").unwrap(),
        agent_path: owner.parts.settings.config.binaries().agent_path.clone(),
        stop_grace: Duration::from_secs(5),
        lock_wait_limit: crate::daemon::gate::LOCK_WAIT_LIMIT,
    };
    let build = crate::daemon::gate::GateConfiguration::from(&owner.parts.settings.config);
    let service = tokio::spawn(crate::daemon::gate::run_configured(
        jobs,
        gate_parts,
        started.history.clone(),
        build,
        shutdown.clone(),
    ));
    let layer = HistoryLayer::new(
        LogLevel::Info,
        owner.parts.clock.clone(),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    let mut merged_number = None;
    Box::pin(async {
        owner.refresh_merge_queue();
        let team = &teams[0];
        let number = *owner.watch.merge_queue.values().next().unwrap();
        merged_number = Some(number);
        let pr = owner
            .approved_pull_requests(team)
            .into_iter()
            .find(|(pr, _)| pr.number == number)
            .unwrap()
            .0;
        let publisher = owner.pr_publisher(team, &pr).unwrap().unwrap();
        let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);

        super::rig::git(&tree, &["clean", "-fdq"]);
        std::fs::write(rig.repo.join("new-base.txt"), "base advanced\n").unwrap();
        super::rig::git(&rig.repo, &["add", "new-base.txt"]);
        super::rig::git(&rig.repo, &["commit", "-m", "Advance main after approval"]);
        super::rig::git(&rig.repo, &["push", "origin", "HEAD:main"]);

        merge_look(&mut owner, &teams).await.unwrap();
        let head = super::rig::git(&tree, &["rev-parse", "HEAD"]).parse().unwrap();
        for _ in 0..GATE_POLLS {
            if matches!(
                owner.own_gate_state(&publisher.task, &head),
                crate::daemon::owner::rounds::publish::Own::Ran { .. }
            ) {
                break;
            }
            tokio::time::sleep(GATE_POLL_PAUSE).await;
        }
        owner.watch.polled.clear();
        merge_look(&mut owner, &teams).await.unwrap();
    })
    .with_subscriber(dispatch)
    .await;

    shutdown.cancel();
    service.await.unwrap();
    started.writer.close().unwrap();
    assert_eq!(
        rig.github
            .pulls()
            .iter()
            .filter(|pr| pr.merged)
            .map(|pr| pr.number)
            .collect::<Vec<_>>(),
        merged_number
            .map(|number: agent_core::state::PrNumber| number.get().get())
            .into_iter()
            .collect::<Vec<_>>()
    );
    drop(owner);
    crate::daemon::history::close(writer).await;
}

/// A gate that passed on a tree that was not clean does not count as a pass, and it is not a failed gate to send back:
/// the look hands the item to the human and does not fail. The tree is left as the fixture leaves it, with its files
/// that are not committed.
#[tokio::test]
async fn per_item_base_gate_on_a_not_clean_tree_does_not_fail_the_look() {
    let (rig, teams) = approved_pair(true, false).await;
    let Stepped {
        owner,
        writer,
        _notices,
        _events,
    } = stepped(&rig).await;
    let (gates, jobs) = crate::daemon::gate::GateQueue::new();
    let mut owner = owner.with_gate(gates);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let (gate_events, _gate_kept) = tokio::sync::broadcast::channel(64);
    let shutdown = CancellationToken::new();
    let gate_parts = crate::daemon::gate::GateParts {
        store: Arc::clone(&owner.parts.store),
        clock: owner.parts.clock.clone(),
        events: gate_events,
        agent_binary_dir: agent_core::config::AbsolutePath::from_str("/opt/bin").unwrap(),
        agent_path: owner.parts.settings.config.binaries().agent_path.clone(),
        stop_grace: Duration::from_secs(5),
        lock_wait_limit: crate::daemon::gate::LOCK_WAIT_LIMIT,
    };
    let build = crate::daemon::gate::GateConfiguration::from(&owner.parts.settings.config);
    let service = tokio::spawn(crate::daemon::gate::run_configured(
        jobs,
        gate_parts,
        started.history.clone(),
        build,
        shutdown.clone(),
    ));
    let layer = HistoryLayer::new(
        LogLevel::Info,
        owner.parts.clock.clone(),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    Box::pin(async {
        owner.refresh_merge_queue();
        let team = &teams[0];
        let number = *owner.watch.merge_queue.values().next().unwrap();
        let pr = owner
            .approved_pull_requests(team)
            .into_iter()
            .find(|(pr, _)| pr.number == number)
            .unwrap()
            .0;
        let publisher = owner.pr_publisher(team, &pr).unwrap().unwrap();
        let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);

        std::fs::write(rig.repo.join("new-base.txt"), "base advanced\n").unwrap();
        super::rig::git(&rig.repo, &["add", "new-base.txt"]);
        super::rig::git(&rig.repo, &["commit", "-m", "Advance main after approval"]);
        super::rig::git(&rig.repo, &["push", "origin", "HEAD:main"]);

        merge_look(&mut owner, &teams).await.unwrap();
        let head = super::rig::git(&tree, &["rev-parse", "HEAD"]).parse().unwrap();
        for _ in 0..GATE_POLLS {
            if matches!(
                owner.own_gate_state(&publisher.task, &head),
                crate::daemon::owner::rounds::publish::Own::Ran { .. }
            ) {
                break;
            }
            tokio::time::sleep(GATE_POLL_PAUSE).await;
        }
        owner.watch.polled.clear();
        merge_look(&mut owner, &teams).await.unwrap();
    })
    .with_subscriber(dispatch)
    .await;

    shutdown.cancel();
    service.await.unwrap();
    started.writer.close().unwrap();
    assert_eq!(rig.github.pulls().iter().filter(|pr| pr.merged).count(), 0);
    drop(owner);
    crate::daemon::history::close(writer).await;
}

/// A branch that carries a commit of another item's branch is not brought up to date: the base merge is not even made,
/// nothing is pushed, GitHub is not asked to merge it, and the item goes to the human.
#[tokio::test]
async fn per_item_base_update_is_refused_when_the_branch_carries_a_commit_of_another_item() {
    let (rig, teams) = approved_pair(true, false).await;
    let mut stepped = stepped(&rig).await;
    stepped.owner.refresh_merge_queue();
    let team = &teams[0];
    let number = *stepped.owner.watch.merge_queue.values().next().unwrap();
    let approved = stepped.owner.approved_pull_requests(team);
    let pr = approved.iter().find(|(pr, _)| pr.number == number).unwrap().0.clone();
    let other = approved
        .iter()
        .find(|(other, _)| other.number != number)
        .unwrap()
        .0
        .clone();
    let publisher = stepped.owner.pr_publisher(team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    let old_head = super::rig::git(&tree, &["rev-parse", "HEAD"]);

    // The other item's published branch now carries the commits of this one.
    super::rig::git(
        &tree,
        &[
            "update-ref",
            &format!("refs/heads/{}", other.branch.as_str()),
            &old_head,
        ],
    );
    std::fs::write(rig.repo.join("new-base.txt"), "base advanced\n").unwrap();
    super::rig::git(&rig.repo, &["add", "new-base.txt"]);
    super::rig::git(&rig.repo, &["commit", "-m", "Advance main after approval"]);
    super::rig::git(&rig.repo, &["push", "origin", "HEAD:main"]);

    merge_look(&mut stepped.owner, &teams).await.unwrap();

    assert_eq!(super::rig::git(&tree, &["rev-parse", "HEAD"]), old_head);
    assert_eq!(
        super::rig::git(&rig.origin, &["rev-parse", pr.branch.as_str()]),
        old_head
    );
    assert_eq!(rig.github.pulls().iter().filter(|pr| pr.merged).count(), 0);
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

/// The gate service the daemon runs, started beside a stepped owner: without it a look cannot gate a merged head.
struct GateService {
    /// Stops the service.
    shutdown: CancellationToken,
    /// The service's task.
    service: tokio::task::JoinHandle<()>,
    /// The history the service writes to, closed at the end.
    started: agent_runtime::history::Started,
    /// Keeps the history's directory alive.
    _dir: tempfile::TempDir,
    /// Keeps the gate's events open.
    _kept: broadcast::Receiver<agent_core::protocol::Event>,
}

impl GateService {
    /// Starts the service for `owner`, which learns where to queue its gates.
    fn start(owner: Owner) -> (Owner, Self) {
        let (gates, jobs) = crate::daemon::gate::GateQueue::new();
        let owner = owner.with_gate(gates);
        let dir = tempfile::tempdir().unwrap();
        let started = History::start(
            HistoryDb::open(&dir.path().join("history.db"), MaxTextBytes::default()).unwrap(),
            Setup {
                reporter: Arc::new(TracingReporter),
                capacity: DEFAULT_QUEUE,
            },
        )
        .unwrap();
        let (events, kept) = broadcast::channel(64);
        let shutdown = CancellationToken::new();
        let parts = crate::daemon::gate::GateParts {
            store: Arc::clone(&owner.parts.store),
            clock: owner.parts.clock.clone(),
            events,
            agent_binary_dir: agent_core::config::AbsolutePath::from_str("/opt/bin").unwrap(),
            agent_path: owner.parts.settings.config.binaries().agent_path.clone(),
            stop_grace: Duration::from_secs(5),
            lock_wait_limit: crate::daemon::gate::LOCK_WAIT_LIMIT,
        };
        let build = crate::daemon::gate::GateConfiguration::from(&owner.parts.settings.config);
        let service = tokio::spawn(crate::daemon::gate::run_configured(
            jobs,
            parts,
            started.history.clone(),
            build,
            shutdown.clone(),
        ));
        (
            owner,
            Self {
                shutdown,
                service,
                started,
                _dir: dir,
                _kept: kept,
            },
        )
    }

    /// Stops the service and closes its history.
    async fn stop(self) {
        self.shutdown.cancel();
        self.service.await.unwrap();
        self.started.writer.close().unwrap();
    }
}

/// Polls until the gate of `head` that the harness started for `task` has ended, then lets the next look read it.
async fn gate_ended(owner: &mut Owner, task: &agent_core::ids::TaskId, head: &str) {
    let head: agent_core::state::CommitId = head.parse().unwrap();
    for _ in 0..GATE_POLLS {
        if matches!(
            owner.own_gate_state(task, &head),
            crate::daemon::owner::rounds::publish::Own::Ran { .. }
        ) {
            break;
        }
        tokio::time::sleep(GATE_POLL_PAUSE).await;
    }
    // The fixed test clock has not moved: the look after the poll interval is the next one for the pull request.
    owner.watch.polled.clear();
}

/// The queue's pull request of the first team, its publisher and the publisher's worktree.
fn queue_head(
    rig: &Rig,
    owner: &mut Owner,
    team: &agent_core::ids::TeamId,
) -> (
    agent_core::state::PullRequest,
    crate::daemon::owner::rounds::Lead,
    std::path::PathBuf,
) {
    owner.refresh_merge_queue();
    let number = *owner.watch.merge_queue.values().next().unwrap();
    let pr = owner
        .approved_pull_requests(team)
        .into_iter()
        .find(|(pr, _)| pr.number == number)
        .unwrap()
        .0;
    let publisher = owner.pr_publisher(team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    (pr, publisher, tree)
}

/// Advances `main` of the fixture's repository by a commit that writes `file`.
fn advance_main(rig: &Rig, file: &str, content: &str) -> String {
    std::fs::write(rig.repo.join(file), content).unwrap();
    super::rig::git(&rig.repo, &["add", file]);
    super::rig::git(&rig.repo, &["commit", "-m", "Advance main after approval"]);
    super::rig::git(&rig.repo, &["push", "origin", "HEAD:main"]);
    super::rig::git(&rig.repo, &["rev-parse", "HEAD"])
}

/// The `sha` of every request that asked GitHub to merge a pull request, in the order they came.
fn merged_shas(rig: &Rig) -> Vec<String> {
    rig.github
        .requests()
        .iter()
        .filter(|request| request.method == "PUT" && request.target.ends_with("/merge"))
        .map(|request| {
            let body: serde_json::Value = serde_json::from_str(&request.body).unwrap();
            body["sha"].as_str().unwrap().to_owned()
        })
        .collect()
}

/// The prompt the autopilot adds to the next run of `task`.
async fn run_addition(owner: &Owner, task: &agent_core::ids::TaskId, working: &Path) -> String {
    let pulls = owner.pulls.clone().unwrap();
    let ctx = crate::daemon::owner::start::Context {
        state: &owner.parts.state,
        settings: &owner.parts.settings,
        texts: &owner.parts.texts,
        team_texts: &owner.parts.team_texts,
        question_texts: &owner.parts.question_texts,
        rules: &owner.parts.rules,
        home: owner.parts.store.home(),
        clock: &owner.parts.clock,
        why: owner.reasons.get(task),
        autopilot: Some(&pulls.texts),
        checks: Some(&pulls.checks),
    };
    let found = owner.parts.state.find_task(task).unwrap();
    match crate::daemon::owner::rounds::prompts::sections_for(&ctx, &pulls.texts, &found, working, ctx.why)
        .await
        .unwrap()
        .unwrap()
    {
        crate::daemon::owner::rounds::prompts::Addition::Append(text)
        | crate::daemon::owner::rounds::prompts::Addition::Replace(text) => text,
    }
}

/// The base merge is pushed, gated, and GitHub is asked to merge the commit the gate passed, not whatever head it has.
#[tokio::test]
async fn per_item_merge_asks_github_for_exactly_the_gated_merge_commit() {
    let (rig, teams) = approved_pair(true, false).await;
    let Stepped {
        owner,
        writer,
        _notices,
        _events,
    } = stepped(&rig).await;
    let (mut owner, gate) = GateService::start(owner);
    let (pr, publisher, tree) = queue_head(&rig, &mut owner, &teams[0]);
    let old_head = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    // The files the fake CLIs leave untracked would make the gate run on a tree that is not clean.
    super::rig::git(&tree, &["clean", "-fdq"]);
    let base = advance_main(&rig, "new-base.txt", "base advanced\n");

    merge_look(&mut owner, &teams).await.unwrap();
    let merged = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    gate_ended(&mut owner, &publisher.task, &merged).await;
    merge_look(&mut owner, &teams).await.unwrap();

    assert_eq!(
        super::rig::git(&tree, &["show", "-s", "--format=%P", &merged]),
        format!("{old_head} {base}")
    );
    assert_eq!(merged_shas(&rig), vec![merged.clone()]);
    assert_eq!(super::rig::git(&rig.origin, &["rev-parse", pr.branch.as_str()]), merged);
    gate.stop().await;
    drop(owner);
    crate::daemon::history::close(writer).await;
}

/// A head that already holds the base and was gated is merged in the look that finds it, and no commit is added.
#[tokio::test]
async fn per_item_merge_of_an_up_to_date_gated_head_adds_no_commit() {
    let (rig, teams) = approved_pair(true, false).await;
    let Stepped {
        mut owner,
        writer,
        _notices,
        _events,
    } = stepped(&rig).await;
    let (pr, _publisher, tree) = queue_head(&rig, &mut owner, &teams[0]);
    let head = super::rig::git(&tree, &["rev-parse", "HEAD"]);

    merge_look(&mut owner, &teams).await.unwrap();

    assert_eq!(super::rig::git(&tree, &["rev-parse", "HEAD"]), head);
    assert_eq!(merged_shas(&rig), vec![head]);
    assert_eq!(
        rig.github
            .pulls()
            .iter()
            .filter(|found| found.merged)
            .map(|found| found.number)
            .collect::<Vec<_>>(),
        vec![pr.number.get().get()]
    );
    drop(owner);
    crate::daemon::history::close(writer).await;
}

/// An integration team's approved pull request is merged as before: the harness does not merge the base into it.
#[tokio::test]
async fn integration_pull_request_is_merged_without_a_base_merge_when_main_moved() {
    let (rig, teams) = approved_pair(false, false).await;
    let Stepped {
        mut owner,
        writer,
        _notices,
        _events,
    } = stepped(&rig).await;
    owner.refresh_merge_queue();
    let (pr, _) = owner.approved_pull_requests(&teams[0]).remove(0);
    let publisher = owner.pr_publisher(&teams[0], &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    let head = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    advance_main(&rig, "new-base.txt", "base advanced\n");

    merge_look(&mut owner, &teams).await.unwrap();

    assert_eq!(super::rig::git(&tree, &["rev-parse", "HEAD"]), head);
    assert!(!merged_shas(&rig).is_empty(), "the pull request is merged as before");
    drop(owner);
    crate::daemon::history::close(writer).await;
}

/// A holder that still runs has no merge committed under it: the look waits.
#[tokio::test]
async fn per_item_base_is_not_merged_while_the_holder_runs() {
    let (rig, teams) = approved_pair(true, false).await;
    let Stepped {
        mut owner,
        writer,
        _notices,
        _events,
    } = stepped(&rig).await;
    let (_pr, publisher, tree) = queue_head(&rig, &mut owner, &teams[0]);
    let head = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    for status in [
        agent_core::status::TaskStatus::Queued,
        agent_core::status::TaskStatus::Running,
    ] {
        owner
            .move_to(&publisher.task, &teams[0], status, &mut Vec::new())
            .unwrap();
    }
    advance_main(&rig, "new-base.txt", "base advanced\n");

    merge_look(&mut owner, &teams).await.unwrap();

    assert_eq!(super::rig::git(&tree, &["rev-parse", "HEAD"]), head);
    assert_eq!(merged_shas(&rig), Vec::<String>::new());
    drop(owner);
    crate::daemon::history::close(writer).await;
}

/// A holder whose tree has an uncommitted change to a tracked file has no merge committed over it: the look waits.
#[tokio::test]
async fn per_item_base_is_not_merged_over_uncommitted_work_of_the_holder() {
    let (rig, teams) = approved_pair(true, false).await;
    let Stepped {
        mut owner,
        writer,
        _notices,
        _events,
    } = stepped(&rig).await;
    let (_pr, _publisher, tree) = queue_head(&rig, &mut owner, &teams[0]);
    let head = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    std::fs::write(tree.join("a.txt"), "uncommitted work\n").unwrap();
    super::rig::git(&tree, &["add", "a.txt"]);
    advance_main(&rig, "new-base.txt", "base advanced\n");

    merge_look(&mut owner, &teams).await.unwrap();

    assert_eq!(super::rig::git(&tree, &["rev-parse", "HEAD"]), head);
    assert_eq!(merged_shas(&rig), Vec::<String>::new());
    drop(owner);
    crate::daemon::history::close(writer).await;
}

/// A base that does not merge cleanly leaves no commit and a clean tree on the branch, and the holder, not the lead of
/// the team, is sent to merge it.
#[tokio::test]
async fn per_item_base_conflict_is_given_to_the_holder_and_leaves_the_tree_clean() {
    let (rig, teams) = approved_pair(true, false).await;
    let Stepped {
        mut owner,
        writer,
        _notices,
        _events,
    } = stepped(&rig).await;
    let (pr, publisher, tree) = queue_head(&rig, &mut owner, &teams[0]);
    let head = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    // The queue's pull request adds a file: main adds the same file with other content.
    let added = super::rig::git(&tree, &["diff", "--name-only", "origin/main", "HEAD"]);
    let added = added.lines().next().unwrap().to_owned();
    advance_main(&rig, &added, "main wrote it differently\n");

    merge_look(&mut owner, &teams).await.unwrap();

    assert_eq!(super::rig::git(&tree, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        super::rig::git(&tree, &["status", "--porcelain", "--untracked-files=no"]),
        ""
    );
    assert_eq!(merged_shas(&rig), Vec::<String>::new());
    let team = owner.parts.state.team(&teams[0]).unwrap();
    assert!(
        team.items()
            .iter()
            .filter(|item| matches!(item.phase(), ItemPhase::Approved { pr: found, .. } if found.number == pr.number))
            .all(|item| item.merge_conflict().is_some()),
        "the conflict is recorded on the items of the pull request"
    );
    assert_eq!(
        owner.reasons.get(&publisher.task),
        Some(&crate::daemon::owner::Why::MergeConflict)
    );
    let text = run_addition(&owner, &publisher.task, &tree).await;
    assert!(text.contains(&format!("#{}", pr.number)), "{text}");
    drop(owner);
    crate::daemon::history::close(writer).await;
}

/// A base merge that could not be pushed is not merged on GitHub as if it had been: GitHub is asked to merge only a head
/// that holds the base and was gated, so the look publishes the gated commit first and merges nothing when it cannot.
#[tokio::test]
async fn per_item_merge_does_not_ask_github_for_a_head_that_lacks_the_unpushed_base_merge() {
    let (rig, teams) = approved_pair(true, false).await;
    let Stepped {
        owner,
        writer,
        _notices,
        _events,
    } = stepped(&rig).await;
    let (mut owner, gate) = GateService::start(owner);
    let (_pr, publisher, tree) = queue_head(&rig, &mut owner, &teams[0]);
    let old_head = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    super::rig::git(&tree, &["clean", "-fdq"]);
    advance_main(&rig, "new-base.txt", "base advanced\n");
    // From now on origin refuses every push: the base merge stays in the worktree only.
    let hook = rig.origin.join("hooks/pre-receive");
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    merge_look(&mut owner, &teams).await.unwrap();
    owner.watch.polled.clear();
    merge_look(&mut owner, &teams).await.unwrap();
    let merged = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    gate_ended(&mut owner, &publisher.task, &merged).await;
    merge_look(&mut owner, &teams).await.unwrap();

    assert_ne!(merged, old_head, "the base was merged in the worktree");
    assert!(
        merged_shas(&rig).is_empty(),
        "GitHub was asked to merge a head that lacks the base merge: {:?}",
        merged_shas(&rig)
    );
    gate.stop().await;
    drop(owner);
    crate::daemon::history::close(writer).await;
}

/// The holder of an item whose gate failed after the base merge is told so, with the gate's summary and log, not the
/// text of a review fix pass.
#[tokio::test]
async fn per_item_base_gate_failure_tells_the_holder_what_failed() {
    let (rig, teams) = approved_pair(true, false).await;
    let Stepped {
        owner,
        writer,
        _notices,
        _events,
    } = stepped(&rig).await;
    let (mut owner, gate) = GateService::start(owner);
    let (pr, publisher, tree) = queue_head(&rig, &mut owner, &teams[0]);
    super::rig::git(&tree, &["clean", "-fdq"]);
    advance_main(&rig, "gate-fails", "the merged head fails its gate\n");

    merge_look(&mut owner, &teams).await.unwrap();
    let merged = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    gate_ended(&mut owner, &publisher.task, &merged).await;
    merge_look(&mut owner, &teams).await.unwrap();

    let text = run_addition(&owner, &publisher.task, &tree).await;
    assert!(
        text.contains(&format!(
            "Your approved PR #{} fails the gate after `main` was merged into it",
            pr.number
        )),
        "{text}"
    );
    assert!(text.contains("failed (exit"), "the gate's outcome is told: {text}");
    assert!(
        text.contains("its whole output is in"),
        "the gate's log is named: {text}"
    );
    gate.stop().await;
    drop(owner);
    crate::daemon::history::close(writer).await;
}

/// A merge of the base that the holder made itself and that carries a change of its own is not the harness's clean base
/// merge: it was not reviewed, so the approval does not cover it and the item goes back to review.
#[tokio::test]
async fn per_item_holder_merge_of_the_base_with_a_change_of_its_own_sends_the_item_back_to_review() {
    let (rig, teams) = approved_pair(true, false).await;
    let Stepped {
        mut owner,
        writer,
        _notices,
        _events,
    } = stepped(&rig).await;
    let (pr, _publisher, tree) = queue_head(&rig, &mut owner, &teams[0]);
    advance_main(&rig, "new-base.txt", "base advanced\n");
    super::rig::git(&tree, &["fetch", "origin"]);
    super::rig::git(&tree, &["merge", "--no-ff", "--no-commit", "origin/main"]);
    std::fs::write(tree.join("unreviewed.txt"), "a change the merge does not make\n").unwrap();
    super::rig::git(&tree, &["add", "unreviewed.txt"]);
    super::rig::git(&tree, &["commit", "-m", "Merge main and change something else"]);
    super::rig::git(&tree, &["push", "origin", &format!("HEAD:{}", pr.branch.as_str())]);

    merge_look(&mut owner, &teams).await.unwrap();

    assert_eq!(merged_shas(&rig), Vec::<String>::new());
    let back_in_review = owner
        .parts
        .state
        .team(&teams[0])
        .unwrap()
        .items()
        .iter()
        .filter(|item| matches!(item.phase(), ItemPhase::InReview { pr: review, .. } if review.number == pr.number))
        .count();
    assert_eq!(back_in_review, 1);
    drop(owner);
    crate::daemon::history::close(writer).await;
}

/// An item that is still fixing, whose findings the second opinions all dismissed, is merged like an approved one: the
/// harness's own base merge moves its head away from the reviewed head and the approval stays valid.
#[tokio::test]
async fn per_item_fixing_item_with_dismissed_findings_is_merged_after_the_base_merge() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,opinion-ask"),
            investigator("inv-r1", "opinion-probe:NOT CONFIRMED"),
            investigator("inv-r2", "opinion-probe:NOT CONFIRMED"),
            investigator("inv-r3", "opinion-probe:NOT CONFIRMED"),
            investigator("inv-r4", "opinion-probe:NOT CONFIRMED"),
        ],
        1,
        false,
    )
    .await;
    {
        let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
        std::fs::write(
            rig.home.config_file(),
            format!("{config}\npublication = \"per-item\"\n"),
        )
        .unwrap();
    }
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    rig.state_where(
        "every second opinion dismissed the findings of the fixing item",
        |state| {
            state.team(&team).unwrap().items().iter().all(|item| {
                matches!(item.phase(), ItemPhase::Fixing { .. })
                    && item.findings().is_some_and(|ledger| {
                        !ledger.opinions().is_empty()
                            && ledger.opinions().values().all(|opinion| {
                                matches!(opinion.stage, agent_core::state::OpinionStage::Reported { .. })
                            })
                    })
            })
        },
    )
    .await;
    rig.stop().await.unwrap();
    let mut state: serde_json::Value = serde_json::from_slice(&std::fs::read(rig.home.state_file()).unwrap()).unwrap();
    for team in state["teams"].as_array_mut().unwrap() {
        team["merge"] = serde_json::json!("autopilot");
    }
    std::fs::write(rig.home.state_file(), serde_json::to_vec(&state).unwrap()).unwrap();
    let teams = vec![team];

    let Stepped {
        owner,
        writer,
        _notices,
        _events,
    } = stepped(&rig).await;
    let (mut owner, service) = GateService::start(owner);
    let (pr, publisher, tree) = queue_head(&rig, &mut owner, &teams[0]);
    let reviewed = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    // The fake CLIs leave files that are not committed; a gate on such a tree does not count as passed.
    super::rig::git(&tree, &["clean", "-fdq"]);
    let base_head = advance_main(&rig, "new-base.txt", "base advanced\n");

    merge_look(&mut owner, &teams).await.unwrap();
    let merged = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    assert_eq!(
        super::rig::git(&tree, &["show", "-s", "--format=%P", "HEAD"]),
        format!("{reviewed} {base_head}")
    );
    gate_ended(&mut owner, &publisher.task, &merged).await;
    merge_look(&mut owner, &teams).await.unwrap();

    service.stop().await;
    assert_eq!(merged_shas(&rig), vec![merged]);
    assert_eq!(
        rig.github
            .pulls()
            .iter()
            .filter(|found| found.merged)
            .map(|found| found.number)
            .collect::<Vec<_>>(),
        vec![pr.number.get().get()]
    );
    drop(owner);
    crate::daemon::history::close(writer).await;
}

/// A change of a tracked file that is not staged does not stop git from merging the base, so only the harness's own
/// check of the holder's tree keeps the merge from happening over the holder's work.
#[tokio::test]
async fn per_item_base_is_not_merged_over_an_unstaged_change_of_a_tracked_file() {
    let (rig, teams) = approved_pair(true, false).await;
    let Stepped {
        mut owner,
        writer,
        _notices,
        _events,
    } = stepped(&rig).await;
    let (_pr, _publisher, tree) = queue_head(&rig, &mut owner, &teams[0]);
    let head = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    std::fs::write(tree.join("README.md"), "uncommitted work of the holder\n").unwrap();
    advance_main(&rig, "new-base.txt", "base advanced\n");

    merge_look(&mut owner, &teams).await.unwrap();

    assert_eq!(super::rig::git(&tree, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        std::fs::read_to_string(tree.join("README.md")).unwrap(),
        "uncommitted work of the holder\n"
    );
    assert_eq!(merged_shas(&rig), Vec::<String>::new());
    drop(owner);
    crate::daemon::history::close(writer).await;
}

/// GitHub is asked to merge the head the gate passed on, also when its own head of the branch is another one by then:
/// a refusal because the head moved counts for nothing and is not retried blindly.
#[tokio::test]
async fn per_item_merge_asks_for_the_gated_head_when_the_branch_on_origin_moved_after_the_push() {
    let (rig, teams) = approved_pair(true, false).await;
    let Stepped {
        owner,
        writer,
        _notices,
        _events,
    } = stepped(&rig).await;
    let (mut owner, gate) = GateService::start(owner);
    let (pr, publisher, tree) = queue_head(&rig, &mut owner, &teams[0]);
    super::rig::git(&tree, &["clean", "-fdq"]);
    advance_main(&rig, "new-base.txt", "base advanced\n");
    // The push of the base merge is refused, so the gated head reaches origin only in the look that merges it.
    let hook_dir = rig.origin.join("hooks");
    let refuse = hook_dir.join("pre-receive");
    std::fs::write(&refuse, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&refuse, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    merge_look(&mut owner, &teams).await.unwrap();
    owner.watch.polled.clear();
    merge_look(&mut owner, &teams).await.unwrap();
    let gated = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    gate_ended(&mut owner, &publisher.task, &gated).await;
    std::fs::remove_file(&refuse).unwrap();
    // Once the gated head has been pushed, another commit lands on the branch before GitHub is asked to merge it.
    let branch = pr.branch.as_str();
    let mover = hook_dir.join("post-receive");
    std::fs::write(
        &mover,
        format!(
            "#!/bin/sh\nset -eu\nexport GIT_AUTHOR_NAME=Other GIT_AUTHOR_EMAIL=other@example.com \
             GIT_COMMITTER_NAME=Other GIT_COMMITTER_EMAIL=other@example.com\n\
             tree=$(git rev-parse 'refs/heads/{branch}^{{tree}}')\n\
             moved=$(git commit-tree \"$tree\" -p 'refs/heads/{branch}' -m 'Another commit')\n\
             git update-ref 'refs/heads/{branch}' \"$moved\"\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&mover, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    rig.github
        .answer_merges(super::fake_github::MergeAnswer::HeadMovedTimes(1));

    merge_look(&mut owner, &teams).await.unwrap();

    assert_ne!(
        super::rig::git(&rig.origin, &["rev-parse", branch]),
        gated,
        "the branch on origin moved"
    );
    assert_eq!(merged_shas(&rig), vec![gated]);
    assert!(rig.github.pulls().iter().all(|found| !found.merged));
    assert_eq!(owner.parts.state.escalations().head_moved(&teams[0], pr.number), 0);
    gate.stop().await;
    drop(owner);
    crate::daemon::history::close(writer).await;
}

/// The oldest approved pull request of a repository that waits for the human does not hold the queue: the next one is
/// merged in its place.
#[tokio::test]
async fn per_item_queue_passes_over_a_pull_request_that_waits_for_the_human() {
    let (rig, teams) = approved_pair(true, false).await;
    let Stepped {
        mut owner,
        writer,
        _notices,
        _events,
    } = stepped(&rig).await;
    let (oldest, _publisher, _tree) = queue_head(&rig, &mut owner, &teams[0]);
    let waiting: Vec<_> = owner
        .parts
        .state
        .team(&teams[0])
        .unwrap()
        .items()
        .iter()
        .filter(|item| matches!(item.phase(), ItemPhase::Approved { pr, .. } if pr.number == oldest.number))
        .map(agent_core::state::ItemProgress::id)
        .collect();
    let at = agent_core::state::Timestamp::now(&owner.parts.clock).unwrap();
    for id in &waiting {
        let mut team = owner.parts.state.team_mut(&teams[0]).unwrap();
        team.item_mut(*id).unwrap().ask_human_about_merge_conflict(at);
    }

    merge_look(&mut owner, &teams).await.unwrap();

    let merged: Vec<_> = rig
        .github
        .pulls()
        .iter()
        .filter(|found| found.merged)
        .map(|found| found.number)
        .collect();
    assert_eq!(merged.len(), 1, "the next pull request was merged: {merged:?}");
    assert_ne!(merged, vec![oldest.number.get().get()]);
    drop(owner);
    crate::daemon::history::close(writer).await;
}

/// A review asked again after a commit of the holder keeps the head it asks about as the reviewed tip: an approval of
/// that head then holds, and the item is not sent back to review for the same commit again (#709).
#[tokio::test]
async fn per_item_review_asked_again_keeps_its_head_as_the_reviewed_tip() {
    let (rig, teams) = approved_pair(true, false).await;
    let mut stepped = stepped(&rig).await;
    stepped.owner.refresh_merge_queue();
    let team = &teams[0];
    let number = *stepped.owner.watch.merge_queue.values().next().unwrap();
    let pr = stepped
        .owner
        .approved_pull_requests(team)
        .into_iter()
        .find(|(pr, _)| pr.number == number)
        .unwrap()
        .0;
    let publisher = stepped.owner.pr_publisher(team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    std::fs::write(tree.join("holder.txt"), "holder after approval\n").unwrap();
    super::rig::git(&tree, &["add", "holder.txt"]);
    super::rig::git(&tree, &["commit", "-m", "Holder change after approval"]);
    super::rig::git(&tree, &["push", "origin", &format!("HEAD:{}", pr.branch.as_str())]);
    let head = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    merge_look(&mut stepped.owner, &teams).await.unwrap();

    let mut look = Look::default();
    stepped.owner.ask_for_reviews(team, &mut look).await.unwrap();

    assert!(look.changed, "the reviews of the reopened pull request are asked for");
    let reviewed = super::rig::git(
        &tree,
        &[
            "rev-parse",
            &format!("refs/team-agents/reviewed/{}", pr.branch.as_str()),
        ],
    );
    assert_eq!(reviewed.trim(), head.trim());
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

#[path = "base_ref_update.rs"]
mod base_ref_update;

/// Whether git keeps `name` (such as `CHERRY_PICK_HEAD`) for the checkout at `tree`, in its own git directory.
fn git_keeps(tree: &Path, name: &str) -> bool {
    let path = super::rig::git(tree, &["rev-parse", "--git-path", name]);
    tree.join(path).exists()
}

// The holder of an approved item left a cherry-pick that stopped at an empty commit: its tree is clean, but git refuses
// to merge while `CHERRY_PICK_HEAD` is there (#1151). The harness clears the finished pick, as it does before a switch,
// and merges the base.
#[tokio::test]
async fn per_item_base_merge_clears_a_finished_cherry_pick_of_the_holder() {
    let (rig, teams) = approved_pair(true, false).await;
    let mut stepped = stepped(&rig).await;
    stepped.owner.refresh_merge_queue();
    let team = &teams[0];
    let number = *stepped.owner.watch.merge_queue.values().next().unwrap();
    let pr = stepped
        .owner
        .approved_pull_requests(team)
        .into_iter()
        .find(|(pr, _)| pr.number == number)
        .unwrap()
        .0;
    let publisher = stepped.owner.pr_publisher(team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    let old_head = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    let picked = std::process::Command::new("git")
        .current_dir(&tree)
        .args(["cherry-pick", "HEAD"])
        .output()
        .unwrap();
    assert!(!picked.status.success(), "a pick of the change the branch has stops");
    assert!(
        git_keeps(&tree, "CHERRY_PICK_HEAD"),
        "the stopped pick leaves its state"
    );
    let base_head = advance_main(&rig, "new-base.txt", "base advanced\n");

    merge_look(&mut stepped.owner, &teams).await.unwrap();

    assert!(!git_keeps(&tree, "CHERRY_PICK_HEAD"), "the finished pick is cleared");
    assert_eq!(
        super::rig::git(&tree, &["show", "-s", "--format=%P", "HEAD"]),
        format!("{old_head} {base_head}"),
        "the base is merged into the holder's branch"
    );
    assert_eq!(
        super::rig::git(&tree, &["status", "--porcelain", "--untracked-files=no"]),
        ""
    );
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}
