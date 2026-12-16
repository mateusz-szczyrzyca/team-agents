//! The base tip one `team_life` pass reads from the server, and the merges that forget it within the pass.

use std::path::Path;
use std::sync::Arc;

use agent_core::config::Secrets;
use agent_core::history::MaxTextBytes;
use agent_core::ids::TeamId;
use agent_core::log::LogLevel;
use agent_core::state::{CommitId, ItemPhase, MergeMode};
use agent_runtime::autopilot_prompts::AutopilotPrompts;
use agent_runtime::checks_prompts::ChecksPrompts;
use agent_runtime::clock::SharedClock;
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Setup, TracingReporter};
use agent_runtime::settings::Settings;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use super::fake_github::MergeAnswer;
use super::rig::{ONE, Rig, git, investigator, normal};
use crate::daemon::owner::Owner;
use crate::daemon::owner::fixture::Daemon;
use crate::daemon::owner::teams::Look;

/// Builds the Pulls of the rounds from the prompts of the repository and the settings of `settings`.
async fn pulls_for(settings: &Settings) -> super::Pulls {
    let prompts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = settings.config.language();
    super::Pulls::new(
        Arc::new(AutopilotPrompts::load(&prompts, language).await.unwrap()),
        Arc::new(ChecksPrompts::load(&prompts, language).await.unwrap()),
        settings,
    )
    .unwrap()
    .unwrap()
}

/// A bare owner of the stopped daemon of `rig`: its state, its settings and its clock are the rig's.
async fn owner_of(rig: &Rig) -> (Owner, super::Pulls) {
    let settings = Arc::new(Settings::load(&rig.home).await.unwrap());
    let mut daemon = Daemon::new(&rig.state(), None);
    daemon.home = rig.home.clone();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.parts.settings = Arc::clone(&settings);
    owner.parts.clock = rig.history_test_clock();
    let pulls = pulls_for(&settings).await;
    (owner, pulls)
}

/// A rig whose one item is in review, with its pull request open and the daemon stopped.
async fn pr_in_review() -> (Rig, TeamId) {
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
    rig.stop().await.unwrap();
    (rig, team)
}

/// The server reads the outside calls of the history at `path` made by git in the owner: the lookups (`ls-remote`)
/// and the fetches of one commit (`--no-write-fetch-head`), as (lookups, fetches).
fn base_calls(path: &Path) -> (usize, usize) {
    let db = rusqlite::Connection::open(path).unwrap();
    let mut statement = db
        .prepare("SELECT args FROM outside_calls WHERE tool = 'git' AND operation = 'fetch' ORDER BY id")
        .unwrap();
    let rows: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let mut lookups = 0;
    let mut fetches = 0;
    for text in rows {
        let args: Vec<String> = serde_json::from_str(&text).unwrap();
        lookups += usize::from(args.iter().any(|arg| arg == "ls-remote"));
        fetches += usize::from(args.iter().any(|arg| arg == "--no-write-fetch-head"));
    }
    (lookups, fetches)
}

/// Runs `pass` with the owner's outside calls recorded, and returns the server calls of the history, as
/// [`base_calls`] counts them.
async fn recorded_calls<F: std::future::Future<Output = ()>>(clock: SharedClock, pass: F) -> (usize, usize) {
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
    let layer = HistoryLayer::new(LogLevel::Info, clock, Secrets::default(), Some(started.history.clone()));
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    pass.with_subscriber(dispatch).await;
    started.writer.close().unwrap();
    base_calls(&path)
}

#[tokio::test]
async fn a_team_life_pass_asks_the_server_once_for_the_base_of_a_merged_pr() {
    let (rig, team) = pr_in_review().await;
    let (mut owner, pulls) = owner_of(&rig).await;
    owner.set_pulls(pulls);
    owner.look_at(&team);
    rig.github.merged_by_a_human(1);

    let calls = recorded_calls(
        owner.parts.clock.clone(),
        Box::pin(async {
            owner.team_life().await.unwrap();
        }),
    )
    .await;

    // The merge completes the item in this pass: fetching the merged base and carrying the round after it both read the
    // base, and the second read is the one the pass keeps.
    let state = owner.parts.state.team(&team).unwrap();
    assert!(matches!(
        state.item("1.1".parse().unwrap()).unwrap().phase(),
        ItemPhase::Done { .. }
    ));
    assert_eq!(calls, (1, 1));
}

#[tokio::test]
async fn a_merged_pr_completion_reads_the_base_tip_after_the_merge_within_a_pass() {
    let (rig, team) = pr_in_review().await;
    let (mut owner, pulls) = owner_of(&rig).await;
    let lead = owner.lead_of(&team).unwrap();
    let tree = rig.worktree(&lead.task);
    let lead_git = owner.worktree_git(&lead.repo, &lead.task, &lead.agent).unwrap();
    let main: agent_core::ids::BranchName = "main".parse().unwrap();

    // The pass reads the base before the merge, so the pass keeps the old tip; the merge is then seen in the same pass.
    owner.base_tips.open();
    let before: CommitId = rig.remote_tip("main").parse().unwrap();
    assert_eq!(owner.base_tip(&lead.repo, &lead_git, &main).await.unwrap(), before);
    rig.github.merged_by_a_human(1);
    let merged: CommitId = rig.remote_tip("main").parse().unwrap();
    assert_ne!(merged, before);

    let calls = recorded_calls(
        owner.parts.clock.clone(),
        Box::pin(async {
            owner
                .complete_merged_elsewhere(&pulls, &team, &mut Look::default())
                .await
                .unwrap();
        }),
    )
    .await;
    assert_eq!(
        git(&tree, &["rev-parse", "refs/remotes/origin/main"]),
        rig.remote_tip("main")
    );
    // Without the forget the completion reads the kept old tip: no server call at all.
    assert_eq!(calls, (1, 1));
}

#[tokio::test]
async fn a_pr_the_owner_merges_from_approval_fetches_the_base_tip_after_the_merge_within_a_pass() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        1,
        false,
    )
    .await;
    // The daemon's own merge is refused until the test runs the merge itself, so the item stays approved.
    rig.github.answer_merges(MergeAnswer::Refuse(503));
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    rig.stop().await.unwrap();
    rig.github.answer_merges(MergeAnswer::Allow);

    let (mut owner, pulls) = owner_of(&rig).await;
    let lead = owner.lead_of(&team).unwrap();
    let tree = rig.worktree(&lead.task);
    let lead_git = owner.worktree_git(&lead.repo, &lead.task, &lead.agent).unwrap();
    let main: agent_core::ids::BranchName = "main".parse().unwrap();

    owner.base_tips.open();
    let before: CommitId = rig.remote_tip("main").parse().unwrap();
    let calls = recorded_calls(
        owner.parts.clock.clone(),
        Box::pin(async {
            assert_eq!(owner.base_tip(&lead.repo, &lead_git, &main).await.unwrap(), before);
            owner.merge_approved(&pulls, &team, &mut Look::default()).await.unwrap();
        }),
    )
    .await;
    let merged: CommitId = rig.remote_tip("main").parse().unwrap();
    assert_ne!(merged, before);
    assert_eq!(
        git(&tree, &["rev-parse", "refs/remotes/origin/main"]),
        rig.remote_tip("main")
    );
    assert_eq!(calls, (2, 2));
}
