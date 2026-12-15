//! Conflict snapshots distinguish remote base merges from unreviewed side branches.

use std::path::PathBuf;
use std::sync::Arc;

use agent_core::state::{CommitId, PullRequest};

use super::{Owner, Pulls, Site};
use crate::daemon::owner::fixture::{Daemon, Sinks};
use crate::daemon::owner::rounds::rig::git as raw;
use crate::fixtures::{at, repo, solo_state, task, team_id};

/// An isolated owner and recorded checkout with a local bare origin.
struct World {
    /// Owns the temporary home and checkout identity.
    _daemon: Daemon,
    /// Owner whose snapshot decisions are exercised.
    owner: Owner,
    /// Keeps the owner's receivers open until the test ends.
    _sinks: Sinks,
    /// Loaded publication prompts.
    pulls: Pulls,
    /// Lead's recorded checkout.
    checkout: PathBuf,
    /// Pull request branch under review.
    pr: PullRequest,
    /// Last approved branch commit.
    approved: CommitId,
}

impl World {
    async fn new() -> Self {
        let daemon = Daemon::new(&solo_state(), None);
        let secrets = daemon.home.root().join("secrets.toml");
        std::fs::write(&secrets, "github_token = \"ghp_test_token_0123\"\n").unwrap();
        std::fs::set_permissions(&secrets, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        let (owner, sinks) = daemon.bare_owner().await;
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
        let language = owner.parts.settings.config.language();
        let pulls = Pulls::new(
            Arc::new(
                agent_runtime::autopilot_prompts::AutopilotPrompts::load(&root, language)
                    .await
                    .unwrap(),
            ),
            Arc::new(
                agent_runtime::checks_prompts::ChecksPrompts::load(&root, language)
                    .await
                    .unwrap(),
            ),
            &owner.parts.settings,
        )
        .unwrap()
        .unwrap();
        let checkout = daemon.home.worktree_dir(&repo(), &task(1));
        crate::recorded_worktree::create(&daemon.home, &checkout, "Original\n");
        let origin = daemon.home.root().join("origin.git");
        raw(&checkout, &["init", "-q", "--bare", origin.to_str().unwrap()]);
        raw(&checkout, &["remote", "add", "origin", origin.to_str().unwrap()]);
        raw(&checkout, &["push", "-q", "origin", "main"]);
        raw(&checkout, &["checkout", "-qb", "topic"]);
        std::fs::write(checkout.join("approved.txt"), "Approved\n").unwrap();
        raw(&checkout, &["add", "approved.txt"]);
        raw(&checkout, &["commit", "-qm", "Approved work"]);
        let approved = raw(&checkout, &["rev-parse", "HEAD"]).parse().unwrap();
        Self {
            _daemon: daemon,
            owner: owner.with_pulls(pulls.clone()),
            _sinks: sinks,
            pulls,
            checkout,
            pr: PullRequest {
                number: crate::fixtures::pr(1).number,
                branch: "topic".parse().unwrap(),
                opened_at: at(1),
            },
            approved,
        }
    }

    async fn changes(&mut self) -> Vec<agent_core::repo_path::RepoPath> {
        let lead = self.owner.lead_of(&team_id(0)).unwrap();
        let tip = raw(&self.checkout, &["rev-parse", "HEAD"]).parse().unwrap();
        self.owner
            .read_conflict_changes(
                Site {
                    pulls: &self.pulls,
                    team: &team_id(0),
                    lead: &lead,
                },
                &self.pr,
                &self.approved,
                &tip,
            )
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn clean_non_base_merge_is_reported_as_unreviewed_lead_edits() {
    let mut world = World::new().await;
    raw(&world.checkout, &["checkout", "-qb", "side", "main"]);
    std::fs::write(world.checkout.join("unreviewed.txt"), "Unreviewed side work\n").unwrap();
    raw(&world.checkout, &["add", "unreviewed.txt"]);
    raw(&world.checkout, &["commit", "-qm", "Side work"]);
    raw(&world.checkout, &["checkout", "-q", "topic"]);
    raw(&world.checkout, &["merge", "-q", "--no-ff", "side", "-m", "Merge side"]);

    assert_eq!(world.changes().await, vec!["unreviewed.txt".parse().unwrap()]);
}

#[tokio::test]
async fn conflicted_merge_of_new_remote_base_excludes_base_only_files() {
    let mut world = World::new().await;
    assert_eq!(world.changes().await, Vec::new());
    raw(&world.checkout, &["checkout", "-q", "main"]);
    std::fs::write(world.checkout.join("README.md"), "New base\n").unwrap();
    std::fs::write(world.checkout.join("base-only.txt"), "Only from base\n").unwrap();
    raw(&world.checkout, &["add", "."]);
    raw(&world.checkout, &["commit", "-qm", "Advance remote base"]);
    raw(&world.checkout, &["push", "-q", "origin", "main"]);
    let remote: CommitId = raw(&world.checkout, &["rev-parse", "HEAD"]).parse().unwrap();
    raw(&world.checkout, &["checkout", "-q", "topic"]);
    std::fs::write(world.checkout.join("README.md"), "Lead edit\n").unwrap();
    raw(&world.checkout, &["add", "README.md"]);
    raw(&world.checkout, &["commit", "-qm", "Lead edit"]);
    let merge = std::process::Command::new("git")
        .arg("-C")
        .arg(&world.checkout)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
            "merge",
            "--no-ff",
            "main",
            "-m",
            "Merge base",
        ])
        .output()
        .unwrap();
    assert_eq!(merge.status.code(), Some(1));
    std::fs::write(world.checkout.join("README.md"), "Resolution\n").unwrap();
    raw(&world.checkout, &["add", "README.md"]);
    raw(&world.checkout, &["commit", "-qm", "Resolve base conflict"]);

    assert_eq!(world.changes().await, vec!["README.md".parse().unwrap()]);
    assert_eq!(
        world.owner.watch.conflict_bases.get(&(team_id(0), world.pr.number)),
        Some(&remote)
    );
}
