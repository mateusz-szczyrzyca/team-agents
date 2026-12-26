//! The harness updates and gates approved per-item PRs before merging them.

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

use super::rig::{ONE, Rig, investigator, normal, open_store};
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

/// Start with an approved PR, then enable the opt-in table for the merge look.
async fn approved_release(enabled: bool) -> (Rig, agent_core::ids::TeamId) {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "hold"),
            normal("claude-1", "script:release-item"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        true,
    )
    .await;
    std::fs::create_dir_all(rig.repo.join("crates/agent/src")).unwrap();
    std::fs::write(
        rig.repo.join("crates/agent/Cargo.toml"),
        "[package]\nname = \"agent\"\nversion = \"0.10.0\"\n",
    )
    .unwrap();
    std::fs::write(rig.repo.join("crates/agent/src/lib.rs"), "pub const VALUE: u8 = 0;\n").unwrap();
    std::fs::write(
        rig.repo.join("Cargo.lock"),
        "version = 4\n\n[[package]]\nname = \"agent\"\nversion = \"0.10.0\"\n",
    )
    .unwrap();
    std::fs::write(
        rig.repo.join("WhatsNew.md"),
        "# Changes\n\n## agent 0.10.0 — old\n\n### Enhancements\n- [agent] Old change.\n",
    )
    .unwrap();
    std::fs::write(rig.repo.join(".gitignore"), ".fake-*\n").unwrap();
    super::rig::git(&rig.repo, &["add", "."]);
    super::rig::git(&rig.repo, &["commit", "-m", "Seed release files"]);
    super::rig::git(&rig.repo, &["push", "origin", "HEAD:main"]);
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("release-item.sh"), r"set -eu
mkdir -p changes
printf '### Enhancements\n- [agent] Make the value useful.\n' > changes/next.md
printf 'pub const VALUE: u8 = 1;\n' > crates/agent/src/lib.rs
git add changes/next.md crates/agent/src/lib.rs
export GIT_AUTHOR_NAME=Fake GIT_AUTHOR_EMAIL=fake@example.com GIT_COMMITTER_NAME=Fake GIT_COMMITTER_EMAIL=fake@example.com
git -c commit.gpgsign=false commit -q -m 'Implement value'
").unwrap();
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        format!("{config}\npublication = \"per-item\"\n"),
    )
    .unwrap();
    rig.start().await;
    let (team, _) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::NoMerge,
            Some("claude-lead"),
        )
        .await;
    rig.state_where("release PR approved", |state| {
        state
            .team(&team)
            .unwrap()
            .items()
            .iter()
            .any(|item| matches!(item.phase(), ItemPhase::Approved { .. }))
    })
    .await;
    rig.stop().await.unwrap();
    let mut state: serde_json::Value = serde_json::from_slice(&std::fs::read(rig.home.state_file()).unwrap()).unwrap();
    state["teams"][0]["merge"] = serde_json::json!("autopilot");
    std::fs::write(rig.home.state_file(), serde_json::to_vec(&state).unwrap()).unwrap();
    if enabled {
        let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
        std::fs::write(rig.home.config_file(), format!("{config}\n[repos.example.checks]\nversioned_dirs = [\"crates/*\"]\n[repos.example.release]\nwhatsnew = \"WhatsNew.md\"\nfragment = \"changes/next.md\"\ntags = [\"agent\"]\n")).unwrap();
    }
    (rig, team)
}

/// The same frozen selection and merge path as the daemon's look.
async fn merge_look(owner: &mut Owner, team: &agent_core::ids::TeamId) {
    owner.watch.polled.clear();
    owner.refresh_merge_queue();
    let pulls = owner.pulls.clone().unwrap();
    owner.merge_approved(&pulls, team, &mut Look::default()).await.unwrap();
}

#[tokio::test]
async fn per_item_release_writes_versions_and_notes_before_the_merge_gate() {
    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    merge_look(&mut stepped.owner, &team).await;
    assert_eq!(
        super::rig::git(&tree, &["log", "-1", "--format=%s"]),
        format!("Release agent 0.11.0 for #{}", pr.number)
    );
    assert_eq!(
        std::fs::read_to_string(tree.join("crates/agent/Cargo.toml")).unwrap(),
        "[package]\nname = \"agent\"\nversion = \"0.11.0\"\n"
    );
    assert!(
        std::fs::read_to_string(tree.join("Cargo.lock"))
            .unwrap()
            .contains("version = \"0.11.0\"")
    );
    let notes = std::fs::read_to_string(tree.join("WhatsNew.md")).unwrap();
    assert!(notes.starts_with("# Changes\n\n## agent 0.11.0 — "), "{notes}");
    assert!(notes.contains(&format!("PR #{}", pr.number)), "{notes}");
    assert!(!tree.join("changes/next.md").exists());
    assert_eq!(
        super::rig::git(&rig.origin, &["rev-parse", pr.branch.as_str()]),
        super::rig::git(&tree, &["rev-parse", "HEAD"])
    );
    assert_eq!(rig.github.pulls().iter().filter(|pr| pr.merged).count(), 0);
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

/// Run the production gate service and merge looks until GitHub accepts the gated head.
async fn gate_and_merge(stepped: &mut Stepped, rig: &Rig, team: &agent_core::ids::TeamId) {
    let (gates, jobs) = crate::daemon::gate::GateQueue::new();
    stepped.owner.gate = Some(gates);
    let (events, _kept) = broadcast::channel(64);
    let shutdown = CancellationToken::new();
    let parts = crate::daemon::gate::GateParts {
        store: Arc::clone(&stepped.owner.parts.store),
        clock: stepped.owner.parts.clock.clone(),
        events,
        agent_binary_dir: agent_core::config::AbsolutePath::from_str("/opt/bin").unwrap(),
        agent_path: stepped.owner.parts.settings.config.binaries().agent_path.clone(),
        stop_grace: Duration::from_secs(5),
        lock_wait_limit: crate::daemon::gate::LOCK_WAIT_LIMIT,
    };
    let service = tokio::spawn(crate::daemon::gate::run_configured(
        jobs,
        parts,
        stepped.owner.history.clone(),
        crate::daemon::gate::GateConfiguration::from(&stepped.owner.parts.settings.config),
        shutdown.clone(),
    ));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        merge_look(&mut stepped.owner, team).await;
        if rig.github.pulls().iter().any(|pr| pr.merged) {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "release PR did not merge");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    shutdown.cancel();
    service.await.unwrap();
}

#[tokio::test]
async fn per_item_release_is_the_commit_gated_and_merged() {
    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    gate_and_merge(&mut stepped, &rig, &team).await;
    let head = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    assert_eq!(
        super::rig::git(&tree, &["log", "-1", "--format=%s"]),
        format!("Release agent 0.11.0 for #{}", pr.number)
    );
    let gate = stepped
        .owner
        .parts
        .store
        .load_gate_record(&publisher.task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(gate.result.head.as_str(), head);
    assert_eq!(gate.result.outcome, agent_core::state::GateOutcome::Passed);
    assert!(
        rig.github.requests().iter().any(|request| request.method == "PUT"
            && request.target.ends_with("/merge")
            && request.body.contains(&head))
    );
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

#[tokio::test]
async fn per_item_release_refreshes_after_a_new_base_release() {
    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    merge_look(&mut stepped.owner, &team).await;
    let release = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    for path in ["crates/agent/Cargo.toml", "Cargo.lock"] {
        let text = std::fs::read_to_string(rig.repo.join(path))
            .unwrap()
            .replace("0.10.0", "0.11.0");
        std::fs::write(rig.repo.join(path), text).unwrap();
    }
    std::fs::write(rig.repo.join("WhatsNew.md"), "# Changes\n\n## agent 0.11.0 — base — PR #999\n\n### Enhancements\n- [agent] Another release.\n\n## agent 0.10.0 — old\n\n### Enhancements\n- [agent] Old change.\n").unwrap();
    super::rig::git(&rig.repo, &["add", "."]);
    super::rig::git(&rig.repo, &["commit", "-m", "Release another change"]);
    super::rig::git(&rig.repo, &["push", "origin", "HEAD:main"]);
    merge_look(&mut stepped.owner, &team).await;
    assert_eq!(
        super::rig::git(&tree, &["log", "-1", "--format=%s"]),
        format!("Revert the release for #{}", pr.number)
    );
    assert!(tree.join("changes/next.md").exists());
    assert_eq!(super::rig::git(&tree, &["rev-parse", "HEAD^1"]), release);
    merge_look(&mut stepped.owner, &team).await;
    assert_eq!(
        super::rig::git(&tree, &["show", "-s", "--format=%P", "HEAD"])
            .split_whitespace()
            .count(),
        2
    );
    gate_and_merge(&mut stepped, &rig, &team).await;
    assert_eq!(
        super::rig::git(&tree, &["log", "-1", "--format=%s"]),
        format!("Release agent 0.12.0 for #{}", pr.number)
    );
    let notes = std::fs::read_to_string(tree.join("WhatsNew.md")).unwrap();
    assert!(notes.find("## agent 0.12.0").unwrap() < notes.find("## agent 0.11.0").unwrap());
    assert!(notes.contains("PR #999"));
    assert_eq!(notes.matches(&format!("PR #{}", pr.number)).count(), 1);
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

#[tokio::test]
async fn per_item_release_without_a_table_keeps_the_fragment_and_legacy_head() {
    let (rig, team) = approved_release(false).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    let before = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    gate_and_merge(&mut stepped, &rig, &team).await;
    assert_eq!(super::rig::git(&tree, &["rev-parse", "HEAD"]), before);
    assert!(tree.join("changes/next.md").exists());
    assert!(
        std::fs::read_to_string(tree.join("crates/agent/Cargo.toml"))
            .unwrap()
            .contains("0.10.0")
    );
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

/// The exact next-run addition produced by the daemon's prompt path.
async fn release_conflict_prompt(owner: &Owner, task: &agent_core::ids::TaskId, working: &Path) -> String {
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

#[tokio::test]
async fn per_item_release_sends_other_conflicts_to_the_holder_with_release_instructions() {
    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    let before = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    std::fs::write(rig.repo.join("crates/agent/src/lib.rs"), "pub const VALUE: u8 = 2;\n").unwrap();
    super::rig::git(&rig.repo, &["add", "."]);
    super::rig::git(&rig.repo, &["commit", "-m", "Change the same code on main"]);
    super::rig::git(&rig.repo, &["push", "origin", "HEAD:main"]);
    merge_look(&mut stepped.owner, &team).await;
    assert_eq!(super::rig::git(&tree, &["rev-parse", "HEAD"]), before);
    assert_eq!(
        super::rig::git(&tree, &["status", "--porcelain", "--untracked-files=no"]),
        ""
    );
    let text = release_conflict_prompt(&stepped.owner, &publisher.task, &tree).await;
    assert!(
        text.contains("do not change versions, `Cargo.lock` or `WhatsNew.md`; the harness does"),
        "{text}"
    );
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

#[tokio::test]
async fn per_item_release_resolves_owned_version_conflicts_and_preserves_approval() {
    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    let manifest = tree.join("crates/agent/Cargo.toml");
    std::fs::write(
        &manifest,
        std::fs::read_to_string(&manifest).unwrap().replace("0.10.0", "0.30.0"),
    )
    .unwrap();
    super::rig::git(&tree, &["add", "crates/agent/Cargo.toml"]);
    super::rig::git(
        &tree,
        &[
            "-c",
            "user.name=Fake",
            "-c",
            "user.email=fake@example.com",
            "commit",
            "-m",
            "Legacy branch version",
        ],
    );
    let reviewed = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    super::rig::git(
        &tree,
        &[
            "update-ref",
            &format!("refs/team-agents/reviewed/{}", pr.branch),
            &reviewed,
        ],
    );
    for path in ["crates/agent/Cargo.toml", "Cargo.lock"] {
        let text = std::fs::read_to_string(rig.repo.join(path))
            .unwrap()
            .replace("0.10.0", "0.20.0");
        std::fs::write(rig.repo.join(path), text).unwrap();
    }
    super::rig::git(&rig.repo, &["add", "."]);
    super::rig::git(&rig.repo, &["commit", "-m", "Release another item on main"]);
    super::rig::git(&rig.repo, &["push", "origin", "HEAD:main"]);
    merge_look(&mut stepped.owner, &team).await;
    assert_eq!(
        super::rig::git(&tree, &["show", "-s", "--format=%P", "HEAD"])
            .split_whitespace()
            .count(),
        2
    );
    assert!(std::fs::read_to_string(&manifest).unwrap().contains("0.20.0"));
    assert_eq!(
        super::rig::git(&tree, &["status", "--porcelain", "--untracked-files=no"]),
        ""
    );
    gate_and_merge(&mut stepped, &rig, &team).await;
    assert_eq!(
        super::rig::git(&tree, &["log", "-1", "--format=%s"]),
        format!("Release agent 0.21.0 for #{}", pr.number)
    );
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

/// Provokes both release events through the real merge path and checks their persisted level and team scope.
pub(in crate::daemon::owner) async fn record_per_item_release_events(
    observed: &mut std::collections::BTreeSet<agent_core::log::LogEvent>,
) {
    use agent_core::history::MaxTextBytes;
    use agent_core::log::{LogEvent, LogLevel};
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup, TracingReporter};
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    let manifest = tree.join("crates/agent/Cargo.toml");
    std::fs::write(
        &manifest,
        std::fs::read_to_string(&manifest).unwrap().replace("0.10.0", "0.30.0"),
    )
    .unwrap();
    super::rig::git(&tree, &["add", "."]);
    super::rig::git(
        &tree,
        &[
            "-c",
            "user.name=Fake",
            "-c",
            "user.email=fake@example.com",
            "commit",
            "-m",
            "Reviewed legacy version",
        ],
    );
    let reviewed = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    super::rig::git(
        &tree,
        &[
            "update-ref",
            &format!("refs/team-agents/reviewed/{}", pr.branch),
            &reviewed,
        ],
    );
    for path in ["crates/agent/Cargo.toml", "Cargo.lock"] {
        std::fs::write(
            rig.repo.join(path),
            std::fs::read_to_string(rig.repo.join(path))
                .unwrap()
                .replace("0.10.0", "0.20.0"),
        )
        .unwrap();
    }
    super::rig::git(&rig.repo, &["add", "."]);
    super::rig::git(&rig.repo, &["commit", "-m", "Release another item on main"]);
    super::rig::git(&rig.repo, &["push", "origin", "HEAD:main"]);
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
    let layer = HistoryLayer::new(
        LogLevel::Info,
        stepped.owner.parts.clock.clone(),
        agent_core::config::Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    Box::pin(async {
        merge_look(&mut stepped.owner, &team).await;
        merge_look(&mut stepped.owner, &team).await;
    })
    .with_subscriber(dispatch)
    .await;
    started.writer.close().unwrap();
    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    for event in [LogEvent::ReleaseCommitMade, LogEvent::ReleaseConflictResolved] {
        let log = logs
            .iter()
            .find(|log| log.event() == event)
            .unwrap_or_else(|| panic!("missing {event}: {logs:?}"));
        assert_eq!(log.level(), LogLevel::Info);
        assert_eq!(log.team(), Some(&team));
        observed.insert(event);
    }
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

/// Whether some item of `team` is still approved, as the merge look leaves it.
fn still_approved(owner: &Owner, team: &agent_core::ids::TeamId) -> bool {
    owner
        .parts
        .state
        .team(team)
        .unwrap()
        .items()
        .iter()
        .any(|item| matches!(item.phase(), ItemPhase::Approved { .. }))
}

/// Whether some item of `team` waits for the human because of a merge conflict question.
fn asks_the_human(owner: &Owner, team: &agent_core::ids::TeamId) -> bool {
    owner.parts.state.team(team).unwrap().items().iter().any(|item| {
        matches!(
            item.merge_conflict(),
            Some(agent_core::state::MergeConflict::AskingHuman { .. })
        )
    })
}

/// Commits `files` in `tree` as `author` with `subject`, after the approval, and returns the commit.
fn commit_as(tree: &Path, author: (&str, &str), subject: &str, files: &[(&str, &str)]) -> String {
    for (path, text) in files {
        std::fs::write(tree.join(path), text).unwrap();
        super::rig::git(tree, &["add", path]);
    }
    let output = std::process::Command::new("git")
        .args([
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--no-verify",
            "-m",
            subject,
        ])
        .current_dir(tree)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", author.0)
        .env("GIT_AUTHOR_EMAIL", author.1)
        .env("GIT_COMMITTER_NAME", author.0)
        .env("GIT_COMMITTER_EMAIL", author.1)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    super::rig::git(tree, &["rev-parse", "HEAD"])
}

/// What a release look-alike made after the approval is, and how it looks to the daemon.
struct LookAlike<'a> {
    /// The author of the commit: the holder's harness identity, or another one.
    author: Option<(&'a str, &'a str)>,
    /// The number the subject names; `None` is the pull request's own.
    pr: Option<u32>,
    /// Whether the commit also changes a file the release does not own.
    touches_code: bool,
}

/// Makes the look-alike of a release in the holder's tree, runs one merge look and says whether the item is approved
/// still and whether the branch got a commit of the daemon.
async fn look_alike_release(look_alike: LookAlike<'_>) -> (bool, String, String) {
    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    let identity =
        agent_runtime::git::CommitIdentity::for_agent(stepped.owner.parts.settings.config.git(), &publisher.agent);
    let author = look_alike.author.unwrap_or((identity.name(), identity.email()));
    let number = look_alike
        .pr
        .map_or_else(|| pr.number.to_string(), |other| other.to_string());
    let mut files = vec![(
        "crates/agent/Cargo.toml",
        "[package]\nname = \"agent\"\nversion = \"0.11.0\"\n",
    )];
    if look_alike.touches_code {
        files.push(("crates/agent/src/lib.rs", "pub const VALUE: u8 = 9;\n"));
    }
    let forged = commit_as(&tree, author, &format!("Release agent 0.11.0 for #{number}"), &files);
    merge_look(&mut stepped.owner, &team).await;
    let approved = still_approved(&stepped.owner, &team);
    let head = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
    (approved, forged, head)
}

#[tokio::test]
async fn a_release_commit_of_the_holder_identity_after_the_approval_keeps_the_approval() {
    let (approved, _, _) = look_alike_release(LookAlike {
        author: None,
        pr: None,
        touches_code: false,
    })
    .await;
    assert!(approved);
}

#[tokio::test]
async fn a_release_commit_of_another_author_after_the_approval_goes_back_to_review() {
    let (approved, forged, head) = look_alike_release(LookAlike {
        author: Some(("Someone Else", "else@example.com")),
        pr: None,
        touches_code: false,
    })
    .await;
    assert!(!approved);
    assert_eq!(head, forged);
}

#[tokio::test]
async fn a_release_commit_for_another_pull_request_goes_back_to_review() {
    let (approved, forged, head) = look_alike_release(LookAlike {
        author: None,
        pr: Some(99_999),
        touches_code: false,
    })
    .await;
    assert!(!approved);
    assert_eq!(head, forged);
}

#[tokio::test]
async fn a_release_commit_that_also_changes_code_goes_back_to_review() {
    let (approved, forged, head) = look_alike_release(LookAlike {
        author: None,
        pr: None,
        touches_code: true,
    })
    .await;
    assert!(!approved);
    assert_eq!(head, forged);
}

/// Gives the branch a version `0.30.0` that main's `0.20.0` conflicts with, as the reviewed head, and makes main
/// release `0.20.0` (and change the code too when `code_too`).
fn branch_and_main_both_changed_the_version(rig: &Rig, tree: &Path, branch: &str, code_too: bool) {
    let manifest = tree.join("crates/agent/Cargo.toml");
    std::fs::write(
        &manifest,
        std::fs::read_to_string(&manifest).unwrap().replace("0.10.0", "0.30.0"),
    )
    .unwrap();
    super::rig::git(tree, &["add", "crates/agent/Cargo.toml"]);
    super::rig::git(
        tree,
        &[
            "-c",
            "user.name=Fake",
            "-c",
            "user.email=fake@example.com",
            "commit",
            "-m",
            "Legacy branch version",
        ],
    );
    let reviewed = super::rig::git(tree, &["rev-parse", "HEAD"]);
    super::rig::git(
        tree,
        &["update-ref", &format!("refs/team-agents/reviewed/{branch}"), &reviewed],
    );
    for path in ["crates/agent/Cargo.toml", "Cargo.lock"] {
        let text = std::fs::read_to_string(rig.repo.join(path))
            .unwrap()
            .replace("0.10.0", "0.20.0");
        std::fs::write(rig.repo.join(path), text).unwrap();
    }
    if code_too {
        std::fs::write(rig.repo.join("crates/agent/src/lib.rs"), "pub const VALUE: u8 = 2;\n").unwrap();
    }
    super::rig::git(&rig.repo, &["add", "."]);
    super::rig::git(&rig.repo, &["commit", "-m", "Release another item on main"]);
    super::rig::git(&rig.repo, &["push", "origin", "HEAD:main"]);
}

/// The holder merges main by hand and resolves the version conflict with `resolved`.
fn holder_merges_main(tree: &Path, resolved: &str) {
    super::rig::git(tree, &["fetch", "origin"]);
    let output = std::process::Command::new("git")
        .args(["merge", "--no-ff", "--no-commit", "origin/main"])
        .current_dir(tree)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fake")
        .env("GIT_AUTHOR_EMAIL", "fake@example.com")
        .env("GIT_COMMITTER_NAME", "Fake")
        .env("GIT_COMMITTER_EMAIL", "fake@example.com")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && said.contains("CONFLICT"),
        "the merge must conflict: {said}"
    );
    std::fs::write(
        tree.join("crates/agent/Cargo.toml"),
        format!("[package]\nname = \"agent\"\nversion = \"{resolved}\"\n"),
    )
    .unwrap();
    super::rig::git(tree, &["add", "crates/agent/Cargo.toml"]);
    super::rig::git(
        tree,
        &[
            "-c",
            "user.name=Fake",
            "-c",
            "user.email=fake@example.com",
            "commit",
            "-q",
            "-m",
            "Merge main by hand",
        ],
    );
}

#[tokio::test]
async fn a_hand_edit_of_an_owned_file_in_a_base_merge_goes_back_to_review() {
    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    branch_and_main_both_changed_the_version(&rig, &tree, pr.branch.as_str(), false);
    holder_merges_main(&tree, "0.99.0");
    let merge = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    merge_look(&mut stepped.owner, &team).await;
    assert!(!still_approved(&stepped.owner, &team));
    assert_eq!(super::rig::git(&tree, &["rev-parse", "HEAD"]), merge);
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

#[tokio::test]
async fn an_owned_conflict_the_holder_resolved_as_the_harness_would_keeps_the_approval() {
    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    branch_and_main_both_changed_the_version(&rig, &tree, pr.branch.as_str(), false);
    holder_merges_main(&tree, "0.20.0");
    merge_look(&mut stepped.owner, &team).await;
    assert!(still_approved(&stepped.owner, &team));
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

#[tokio::test]
async fn a_conflict_in_an_owned_and_a_foreign_file_is_left_to_the_holder_untouched() {
    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    branch_and_main_both_changed_the_version(&rig, &tree, pr.branch.as_str(), true);
    let before = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    merge_look(&mut stepped.owner, &team).await;
    assert_eq!(super::rig::git(&tree, &["rev-parse", "HEAD"]), before);
    assert_eq!(
        super::rig::git(&tree, &["status", "--porcelain", "--untracked-files=no"]),
        ""
    );
    assert!(
        std::fs::read_to_string(tree.join("crates/agent/Cargo.toml"))
            .unwrap()
            .contains("0.30.0")
    );
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

#[tokio::test]
async fn the_release_leaves_a_registry_package_of_the_same_name_unchanged() {
    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    let lock = "version = 4\n\n[[package]]\nname = \"agent\"\nversion = \"0.10.0\"\n\n[[package]]\nname = \"agent\"\nversion = \"0.10.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"00\"\n";
    commit_as(
        &tree,
        ("Fake", "fake@example.com"),
        "Add a registry package",
        &[("Cargo.lock", lock)],
    );
    let reviewed = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    super::rig::git(
        &tree,
        &[
            "update-ref",
            &format!("refs/team-agents/reviewed/{}", pr.branch),
            &reviewed,
        ],
    );
    merge_look(&mut stepped.owner, &team).await;
    assert_eq!(
        std::fs::read_to_string(tree.join("Cargo.lock")).unwrap(),
        lock.replacen("version = \"0.10.0\"", "version = \"0.11.0\"", 1)
    );
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

#[tokio::test]
async fn a_fragment_without_a_changed_crate_asks_the_human_and_makes_no_release() {
    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    let undone = commit_as(
        &tree,
        ("Fake", "fake@example.com"),
        "Undo the code change",
        &[("crates/agent/src/lib.rs", "pub const VALUE: u8 = 0;\n")],
    );
    super::rig::git(
        &tree,
        &[
            "update-ref",
            &format!("refs/team-agents/reviewed/{}", pr.branch),
            &undone,
        ],
    );
    merge_look(&mut stepped.owner, &team).await;
    assert_eq!(super::rig::git(&tree, &["rev-parse", "HEAD"]), undone);
    assert!(tree.join("changes/next.md").exists());
    assert!(asks_the_human(&stepped.owner, &team));
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

#[tokio::test]
async fn a_release_that_fails_after_writing_restores_the_tree_and_asks_the_human() {
    use std::os::unix::fs::PermissionsExt;

    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    let before = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    // The fragment cannot be removed from a directory nobody may write to: that is after the files were written.
    let changes = tree.join("changes");
    std::fs::set_permissions(&changes, std::fs::Permissions::from_mode(0o555)).unwrap();
    merge_look(&mut stepped.owner, &team).await;
    std::fs::set_permissions(&changes, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(super::rig::git(&tree, &["rev-parse", "HEAD"]), before);
    assert_eq!(
        super::rig::git(&tree, &["status", "--porcelain", "--untracked-files=no"]),
        ""
    );
    assert!(asks_the_human(&stepped.owner, &team));
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

/// A failed gate record for `tip` on a clean tree.
fn failed_gate_record(tree: &Path, tip: &agent_core::state::CommitId) -> agent_core::state::GateRecord {
    agent_core::state::GateRecord {
        tree: agent_core::state::GateTree::Clean,
        result: agent_core::state::GateResult {
            head: tip.clone(),
            finished_at: "2026-12-08T10:00:00Z".parse().unwrap(),
            outcome: agent_core::state::GateOutcome::Failed {
                exit_code: std::num::NonZeroI32::new(1).unwrap(),
            },
            log: agent_core::config::AbsolutePath::from_str(tree.join("gate.log").to_str().unwrap()).unwrap(),
            check: None,
        },
    }
}

/// The holder merges `origin/main` over a pending release, resolving `WhatsNew.md` with `whatsnew`.
fn holder_merges_main_resolving_whatsnew(tree: &Path, whatsnew: &str) {
    super::rig::git(tree, &["fetch", "origin"]);
    let output = std::process::Command::new("git")
        .args(["merge", "--no-ff", "--no-commit", "origin/main"])
        .current_dir(tree)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fake")
        .env("GIT_AUTHOR_EMAIL", "fake@example.com")
        .env("GIT_COMMITTER_NAME", "Fake")
        .env("GIT_COMMITTER_EMAIL", "fake@example.com")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&output.stdout).into_owned() + &String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && said.contains("CONFLICT"),
        "the merge must conflict on WhatsNew.md: {said}"
    );
    std::fs::write(tree.join("WhatsNew.md"), whatsnew).unwrap();
    super::rig::git(tree, &["add", "WhatsNew.md"]);
    super::rig::git(
        tree,
        &[
            "-c",
            "user.name=Fake",
            "-c",
            "user.email=fake@example.com",
            "commit",
            "-q",
            "-m",
            "Merge main over release",
        ],
    );
}

#[tokio::test]
async fn a_failed_merge_gate_reverts_the_release_before_the_holder_gets_the_branch() {
    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    merge_look(&mut stepped.owner, &team).await;
    let release = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    let release_id = agent_core::state::CommitId::try_from(release.clone()).unwrap();
    assert!(!tree.join("changes/next.md").exists());

    let record = failed_gate_record(&tree, &release_id);
    stepped
        .owner
        .parts
        .store
        .save_gate_record(&publisher.task, &record)
        .await
        .unwrap();

    merge_look(&mut stepped.owner, &team).await;

    let head = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    assert_eq!(
        super::rig::git(&tree, &["log", "-1", "--format=%s"]),
        format!("Revert the release for #{}", pr.number)
    );
    assert_eq!(super::rig::git(&tree, &["rev-parse", "HEAD^1"]), release);
    assert!(tree.join("changes/next.md").exists());
    assert_eq!(super::rig::git(&rig.origin, &["rev-parse", pr.branch.as_str()]), head);
    let team_state = stepped.owner.parts.state.team(&team).unwrap();
    let fixing: Vec<_> = team_state
        .items()
        .iter()
        .filter(|item| matches!(item.phase(), ItemPhase::Fixing { .. }))
        .collect();
    assert_eq!(fixing.len(), 1);
    assert_eq!(fixing[0].base_gate_fix_passes().len(), 1);
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

#[tokio::test]
async fn a_release_the_holder_merged_a_moved_base_over_is_released_again() {
    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    merge_look(&mut stepped.owner, &team).await;

    for path in ["crates/agent/Cargo.toml", "Cargo.lock"] {
        let text = std::fs::read_to_string(rig.repo.join(path))
            .unwrap()
            .replace("0.10.0", "0.11.0");
        std::fs::write(rig.repo.join(path), text).unwrap();
    }
    let main_whatsnew = "# Changes\n\n## agent 0.11.0 — base — PR #999\n\n### Enhancements\n- [agent] Another release.\n\n## agent 0.10.0 — old\n\n### Enhancements\n- [agent] Old change.\n";
    std::fs::write(rig.repo.join("WhatsNew.md"), main_whatsnew).unwrap();
    super::rig::git(&rig.repo, &["add", "."]);
    super::rig::git(&rig.repo, &["commit", "-m", "Release another change"]);
    super::rig::git(&rig.repo, &["push", "origin", "HEAD:main"]);

    holder_merges_main_resolving_whatsnew(&tree, main_whatsnew);
    let merged = super::rig::git(&tree, &["rev-parse", "HEAD"]);

    merge_look(&mut stepped.owner, &team).await;
    assert!(still_approved(&stepped.owner, &team));
    // Reverting the stale release conflicts on WhatsNew.md because the holder's merge took main's notes:
    // the harness refuses to ship the stale release and asks the human instead of starting MergeBase.
    assert!(asks_the_human(&stepped.owner, &team));
    assert_eq!(super::rig::git(&tree, &["rev-parse", "HEAD"]), merged);
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

#[tokio::test]
async fn a_stale_release_under_a_clean_base_merge_is_reverted_and_released_again() {
    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    merge_look(&mut stepped.owner, &team).await;
    let old_release = super::rig::git(&tree, &["rev-parse", "HEAD"]);

    std::fs::write(rig.repo.join("README.md"), "Updated on main\n").unwrap();
    super::rig::git(&rig.repo, &["add", "README.md"]);
    super::rig::git(&rig.repo, &["commit", "-m", "Move main"]);
    super::rig::git(&rig.repo, &["push", "origin", "HEAD:main"]);
    let new_base = super::rig::git(&rig.repo, &["rev-parse", "HEAD"]);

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
            "-m",
            "Merge moved main over release",
            "origin/main",
        ],
    );

    merge_look(&mut stepped.owner, &team).await;
    assert_eq!(
        super::rig::git(&tree, &["log", "-1", "--format=%s"]),
        format!("Revert the release for #{}", pr.number)
    );
    assert!(tree.join("changes/next.md").exists());

    gate_and_merge(&mut stepped, &rig, &team).await;
    let new_release = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    assert_ne!(new_release, old_release);
    assert_eq!(
        super::rig::git(&tree, &["log", "-1", "--format=%s"]),
        format!("Release agent 0.11.0 for #{}", pr.number)
    );
    let ancestor = std::process::Command::new("git")
        .args(["merge-base", "--is-ancestor", &new_base, &new_release])
        .current_dir(&tree)
        .status()
        .unwrap();
    assert!(ancestor.success(), "the new release must sit on the new base");
    let notes = std::fs::read_to_string(tree.join("WhatsNew.md")).unwrap();
    assert_eq!(notes.matches(&format!("PR #{}", pr.number)).count(), 1);
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

/// Bus messages sent by the harness to `recipient`, oldest first.
fn harness_messages_to(rig: &Rig, recipient: &str) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")) else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|message| message["from"] == "agentbus" && message["to"] == recipient)
        .map(|message| message["text"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_conflicting_release_revert_messages_the_holder_with_pr_and_release() {
    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    merge_look(&mut stepped.owner, &team).await;
    let release = super::rig::git(&tree, &["rev-parse", "HEAD"]);

    for path in ["crates/agent/Cargo.toml", "Cargo.lock"] {
        let text = std::fs::read_to_string(rig.repo.join(path))
            .unwrap()
            .replace("0.10.0", "0.11.0");
        std::fs::write(rig.repo.join(path), text).unwrap();
    }
    let main_whatsnew = "# Changes\n\n## agent 0.11.0 — base — PR #999\n\n### Enhancements\n- [agent] Another release.\n\n## agent 0.10.0 — old\n\n### Enhancements\n- [agent] Old change.\n";
    std::fs::write(rig.repo.join("WhatsNew.md"), main_whatsnew).unwrap();
    super::rig::git(&rig.repo, &["add", "."]);
    super::rig::git(&rig.repo, &["commit", "-m", "Release another change"]);
    super::rig::git(&rig.repo, &["push", "origin", "HEAD:main"]);

    holder_merges_main_resolving_whatsnew(&tree, main_whatsnew);

    merge_look(&mut stepped.owner, &team).await;

    assert!(asks_the_human(&stepped.owner, &team));
    let messages = harness_messages_to(&rig, publisher.agent.as_str());
    let pr_tag = format!("#{}", pr.number);
    assert!(
        messages
            .iter()
            .any(|text| text.contains(&pr_tag) && text.contains(&release)),
        "expected a harness message to {} naming {pr_tag} and {release}; got {messages:?}",
        publisher.agent
    );
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

/// The observation path used to finish the receipt regression's pull request.
#[derive(Clone, Copy)]
enum ReceiptRoute {
    /// The harness prepares a Release commit and merges the gated head.
    Automatic,
    /// Approval discovers that GitHub has already merged the final head.
    AlreadyMerged,
    /// An external merge is observed while reviews remain open.
    InReview,
    /// An external merge is observed during a fix pass.
    Fixing,
}

/// Verify final-head evidence in the saved state for each production merge path.
async fn final_merge_receipt(route: ReceiptRoute) {
    let (rig, team) = approved_release(matches!(route, ReceiptRoute::Automatic)).await;
    let mut stepped = stepped(&rig).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    let reviewed = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    if matches!(route, ReceiptRoute::Automatic) {
        gate_and_merge(&mut stepped, &rig, &team).await;
        assert_eq!(
            super::rig::git(&tree, &["log", "-1", "--format=%s"]),
            format!("Release agent 0.11.0 for #{}", pr.number)
        );
    } else {
        let mut state = serde_json::to_value(&stepped.owner.parts.state).unwrap();
        let found = state["teams"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|found| found["id"] == serde_json::json!(team))
            .unwrap();
        let item = found["items"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|item| item["phase"]["phase"] == "approved")
            .unwrap();
        let item_id = item["id"].clone();
        match route {
            ReceiptRoute::Automatic => panic!("the automatic route was handled before this branch"),
            ReceiptRoute::AlreadyMerged => {}
            ReceiptRoute::InReview => item["phase"]["phase"] = serde_json::json!("in_review"),
            ReceiptRoute::Fixing => {
                let mut reviews = item["phase"]["reviews"].clone();
                reviews.as_array_mut().unwrap().first_mut().unwrap()["outcome"]["verdict"] =
                    serde_json::json!("REQUEST_CHANGES");
                item["fix_passes"] = serde_json::json!([{"requested_by":reviews}]);
                item["phase"] = serde_json::json!({"phase":"fixing", "assignee":publisher.agent,
                    "branch":pr.branch, "pr":pr});
            }
        }
        if matches!(route, ReceiptRoute::AlreadyMerged) {
            found["publication"] = serde_json::json!("integration");
        } else {
            let round = found["rounds"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|round| round["item"] == item_id)
                .unwrap();
            round["state"] = serde_json::json!({"status":"open"});
        }
        stepped.owner.parts.state = serde_json::from_value(state).unwrap();
        super::rig::git(&tree, &["commit", "--allow-empty", "-m", "Release receipt regression"]);
        super::rig::git(&tree, &["push", "origin", &format!("HEAD:{}", pr.branch)]);
        rig.github.merged_by_a_human(pr.number.get().get());
        match route {
            ReceiptRoute::Automatic => panic!("the automatic route was handled before this branch"),
            ReceiptRoute::AlreadyMerged => merge_look(&mut stepped.owner, &team).await,
            ReceiptRoute::InReview | ReceiptRoute::Fixing => {
                let pulls = stepped.owner.pulls.clone().unwrap();
                stepped
                    .owner
                    .complete_merged_elsewhere(&pulls, &team, &mut Look::default())
                    .await
                    .unwrap();
            }
        }
    }
    let head = super::rig::git(&tree, &["rev-parse", "HEAD"]);
    assert_ne!(head, reviewed);
    let commit = rig.remote_tip("main");
    let expected = serde_json::json!({"pr":pr,"head":head,"commit":commit});
    let saved = stepped.owner.parts.store.load().await.unwrap();
    for state in [&stepped.owner.parts.state, &saved] {
        let found = state.team(&team).unwrap();
        let value = serde_json::to_value(found).unwrap();
        let item = value["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["phase"]["completion"]["pr"] == serde_json::json!(pr))
            .unwrap();
        assert_eq!(item["phase"]["completion"]["merged_head"], serde_json::json!(head));
        assert_eq!(item["phase"]["completion"]["merge_commit"], serde_json::json!(commit));
        let round = value["rounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|round| round["item"] == item["id"])
            .unwrap();
        assert_eq!(round["merge_receipt"], expected);
    }
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

#[tokio::test]
async fn per_item_release_records_the_final_head_and_merge_commit() {
    final_merge_receipt(ReceiptRoute::Automatic).await;
}

#[tokio::test]
async fn an_already_merged_pr_records_its_final_head_and_merge_commit() {
    final_merge_receipt(ReceiptRoute::AlreadyMerged).await;
}

#[tokio::test]
async fn an_external_merge_records_its_final_head_and_merge_commit() {
    final_merge_receipt(ReceiptRoute::InReview).await;
}

#[tokio::test]
async fn an_external_merge_during_fixing_records_its_final_head_and_merge_commit() {
    final_merge_receipt(ReceiptRoute::Fixing).await;
}
