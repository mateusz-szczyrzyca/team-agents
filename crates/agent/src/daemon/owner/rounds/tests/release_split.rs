//! The release checks of a round with a release commit in force: the round is checked by the production checks, with
//! the release commit the harness made on the branch of a per-item PR.

use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use agent_core::config::AbsolutePath;
use agent_core::ids::TeamId;
use agent_core::state::{CommitId, GateOutcome, GateRecord, GateResult, GateTree, ItemPhase, MergeMode};
use agent_runtime::agentbus::AgentBus;
use agent_runtime::autopilot_prompts::AutopilotPrompts;
use agent_runtime::checks_prompts::ChecksPrompts;
use agent_runtime::git::{CommitIdentity, Git};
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
use crate::daemon::owner::rounds::checks::{Held, Reviewing};
use crate::daemon::owner::rounds::publish::{Ready, Site};
use crate::daemon::owner::teams::Look;
use crate::daemon::owner::{MAX_RUNS, Owner, OwnerParts, Pulls};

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

/// The git of the lead's worktree, read as the round reads it.
fn git_of(tree: &Path) -> Git {
    let identity = CommitIdentity::new("Fixture Author".to_owned(), "fixture@example.com".to_owned(), None);
    Git::new(AbsolutePath::from_str(tree.to_str().unwrap()).unwrap(), identity)
}

/// The head of the worktree `tree`.
fn head_of(tree: &Path) -> CommitId {
    CommitId::try_from(super::rig::git(tree, &["rev-parse", "HEAD"])).unwrap()
}

/// A gate record for `tip` whose gate failed: the round reads only the tip and the tree of the record.
fn failed_gate_on(tree: &Path, tip: &CommitId) -> GateRecord {
    GateRecord {
        tree: GateTree::Clean,
        result: GateResult {
            head: tip.clone(),
            finished_at: "2026-12-07T10:00:00Z".parse().unwrap(),
            outcome: GateOutcome::Failed {
                exit_code: std::num::NonZeroI32::new(1).unwrap(),
            },
            log: AbsolutePath::from_str(tree.join("gate.log").to_str().unwrap()).unwrap(),
            check: None,
        },
    }
}

/// Runs the round of the approved PR of `team` on the branch as it is now: the production checks, with the release
/// commit that the merge look made in force or not.
async fn round_held(stepped: &mut Stepped, rig: &Rig, team: &TeamId) -> Option<Held> {
    let (pr, items) = stepped.owner.approved_pull_requests(team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    let tip = head_of(&tree);
    let ready = Ready {
        git: git_of(&tree),
        tip: tip.clone(),
        record: failed_gate_on(&tree, &tip),
    };
    let body = rig
        .github
        .pulls()
        .into_iter()
        .find(|remote| remote.number.to_string() == pr.number.to_string())
        .map(|remote| remote.body)
        .unwrap();
    let pulls = stepped.owner.pulls.clone().unwrap();
    let site = Site {
        pulls: &pulls,
        team,
        lead: &publisher,
    };
    let reviewing = Reviewing {
        items: &items,
        ready: &ready,
        branch: &pr.branch,
        pr: pr.number,
        description: &body,
    };
    let now = "2026-12-07T10:00:00Z".parse().unwrap();
    stepped.owner.check_before_review(site, &reviewing, now).await.unwrap()
}

#[tokio::test]
async fn a_release_in_force_after_a_failed_gate_goes_to_review_without_release_issues() {
    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    merge_look(&mut stepped.owner, &team).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    assert_eq!(
        super::rig::git(&tree, &["log", "-1", "--format=%s"]),
        format!("Release agent 0.11.0 for #{}", pr.number)
    );

    assert_eq!(round_held(&mut stepped, &rig, &team).await, None);
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

#[tokio::test]
async fn a_team_commit_after_the_release_that_edits_whatsnew_goes_back_to_the_lead() {
    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    merge_look(&mut stepped.owner, &team).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    std::fs::write(tree.join("WhatsNew.md"), "# Changes\n\n## agent 0.11.1 — edited\n").unwrap();
    super::rig::git(&tree, &["commit", "-am", "Edit the notes"]);

    assert_eq!(round_held(&mut stepped, &rig, &team).await, Some(Held::WakeLead));
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}

#[tokio::test]
async fn a_reverted_release_is_checked_over_the_whole_round_as_before() {
    let (rig, team) = approved_release(true).await;
    let mut stepped = stepped(&rig).await;
    merge_look(&mut stepped.owner, &team).await;
    let (pr, _) = stepped.owner.approved_pull_requests(&team).pop().unwrap();
    let publisher = stepped.owner.pr_publisher(&team, &pr).unwrap().unwrap();
    let tree = rig.home.worktree_dir(&publisher.repo, &publisher.task);
    // The revert is made with the identity of the release commit, the holder's, as the harness would make it.
    let name = super::rig::git(&tree, &["log", "-1", "--format=%an"]);
    let email = super::rig::git(&tree, &["log", "-1", "--format=%ae"]);
    super::rig::git(&tree, &["revert", "--no-commit", "HEAD"]);
    let output = std::process::Command::new("git")
        .args(["-c", "commit.gpgsign=false", "commit", "-q", "--no-verify", "-m"])
        .arg(format!("Revert the release for #{}", pr.number))
        .current_dir(&tree)
        .env("GIT_AUTHOR_NAME", &name)
        .env("GIT_AUTHOR_EMAIL", &email)
        .env("GIT_COMMITTER_NAME", &name)
        .env("GIT_COMMITTER_EMAIL", &email)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));

    // The revert undoes the release: the round is checked as before, and a clean round goes to review.
    assert_eq!(round_held(&mut stepped, &rig, &team).await, None);
    drop(stepped.owner);
    crate::daemon::history::close(stepped.writer).await;
}
