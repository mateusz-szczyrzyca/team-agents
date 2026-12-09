//! Merge queue selection stays fixed across all teams in one daemon look.

use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use agent_core::state::{ItemPhase, MergeMode};
use agent_runtime::agentbus::AgentBus;
use agent_runtime::harness_prompts::HarnessPrompts;
use agent_runtime::history::Writer;
use agent_runtime::process::Supervisor;
use agent_runtime::prompts::PromptLoader;
use agent_runtime::questions_prompts::QuestionsPrompts;
use agent_runtime::run::{EngineParts, RunEngine, RunTimings};
use agent_runtime::settings::Settings;
use agent_runtime::team_prompts::TeamPrompts;
use rand::{SeedableRng, rngs::StdRng};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;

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
async fn per_item_merge_queue_merges_only_oldest_pr_per_look_within_and_across_teams() {
    for separate_teams in [false, true] {
        let (rig, teams) = approved_pair(true, separate_teams).await;
        let mut stepped = stepped(&rig).await;
        merge_look(&mut stepped.owner, &teams).await.unwrap();
        let pulls = rig.github.pulls();
        assert_eq!(
            pulls.iter().map(|pr| (pr.number, pr.merged)).collect::<Vec<_>>(),
            vec![(1, false), (2, true)]
        );
        // Part 2.2 supplies this clean base update before the next look.
        for team in &teams {
            for (pr, _) in stepped.owner.approved_pull_requests(team) {
                let publisher = stepped.owner.pr_publisher(team, &pr).unwrap().unwrap();
                let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
                super::rig::git(&tree, &["fetch", "origin"]);
                super::rig::git(
                    &tree,
                    &[
                        "-c",
                        "user.name=Fake",
                        "-c",
                        "user.email=fake@example.com",
                        "merge",
                        "--no-ff",
                        "origin/main",
                        "-m",
                        "Update base",
                    ],
                );
                super::rig::git(&tree, &["push", "origin", &format!("HEAD:{}", pr.branch)]);
                let mut gate = stepped
                    .owner
                    .parts
                    .store
                    .load_gate_record(&publisher.task)
                    .await
                    .unwrap()
                    .unwrap();
                gate.result.head = super::rig::git(&tree, &["rev-parse", "HEAD"]).parse().unwrap();
                stepped
                    .owner
                    .parts
                    .store
                    .save_gate_record(&publisher.task, &gate)
                    .await
                    .unwrap();
            }
        }
        merge_look(&mut stepped.owner, &teams).await.unwrap();
        assert_eq!(
            rig.github
                .pulls()
                .iter()
                .map(|pr| (pr.number, pr.merged))
                .collect::<Vec<_>>(),
            vec![(1, true), (2, true)]
        );
        drop(stepped.owner);
        crate::daemon::history::close(stepped.writer).await;
    }
}

#[tokio::test]
async fn per_item_merge_queue_leaves_integration_teams_outside_queue() {
    let (rig, teams) = approved_pair(false, true).await;
    let mut stepped = stepped(&rig).await;
    merge_look(&mut stepped.owner, &teams).await.unwrap();
    assert_eq!(
        rig.github
            .requests()
            .iter()
            .filter(|request| request.method == "PUT" && request.target.ends_with("/merge"))
            .map(|request| request.target.clone())
            .collect::<Vec<_>>(),
        vec!["/repos/octo/example/pulls/1/merge", "/repos/octo/example/pulls/2/merge"]
    );
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

#[test]
fn per_item_merge_queue_event_has_stable_name_and_info_severity() {
    use agent_core::log::{LogEvent, LogLevel};
    assert_eq!(LogEvent::MergeQueueNext.as_str(), "merge_queue_next");
    assert_eq!(LogEvent::MergeQueueNext.level(), LogLevel::Info);
}

/// The queue's choice is logged when it changes, not at every look: a pull request that waits for its gate or its
/// review would otherwise add a record to the history at every tick.
#[tokio::test]
async fn per_item_merge_queue_logs_a_repository_s_choice_once_while_it_does_not_change() {
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    let (rig, _teams) = approved_pair(true, false).await;
    let mut stepped = stepped(&rig).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let started = agent_runtime::history::History::start(
        agent_runtime::history::HistoryDb::open(&path, agent_core::history::MaxTextBytes::default()).unwrap(),
        agent_runtime::history::Setup {
            reporter: Arc::new(agent_runtime::history::TracingReporter),
            capacity: agent_runtime::history::DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = agent_runtime::history::HistoryLayer::new(
        agent_core::log::LogLevel::Info,
        stepped.owner.parts.clock.clone(),
        agent_core::config::Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    async {
        stepped.owner.refresh_merge_queue();
        stepped.owner.refresh_merge_queue();
    }
    .with_subscriber(dispatch)
    .await;
    started.writer.close().unwrap();

    let logs = agent_runtime::history::Reader::open(&path)
        .unwrap()
        .daemon_logs()
        .unwrap();
    let chosen = logs
        .iter()
        .filter(|entry| entry.event() == agent_core::log::LogEvent::MergeQueueNext)
        .count();
    assert_eq!(chosen, 1, "{logs:?}");
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}
