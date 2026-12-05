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
        free_space: agent_runtime::disk::SharedFreeSpace::system(),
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
    };
    let build = *owner.parts.settings.config.build();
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
    };
    let build = *owner.parts.settings.config.build();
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
    };
    let build = *owner.parts.settings.config.build();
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
    };
    let build = *owner.parts.settings.config.build();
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
    };
    let build = *owner.parts.settings.config.build();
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
        &rig.origin,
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
