//! The numbered snapshots of a round that was merged are removed: when the round is closed as merged, and at the start of
//! the daemon for the rounds merged before this version removed them. A round closed otherwise keeps all of its snapshots:
//! they may be the only copy of uncommitted work.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use agent_core::config::{AbsolutePath, RepoName};
use agent_core::ids::{RoundId, TeamId};
use agent_core::log::LogEvent;
use agent_core::snapshot_prune::PruneReason;
use agent_core::state::{Completion, ItemPhase, RoundEnd, Timestamp};
use agent_runtime::history::log_decision;
use agent_runtime::snapshot::PruneRule;

use super::Owner;
use super::snapshots::validate_worktree_path;

impl Owner {
    /// Removes the snapshots of the rounds closed as merged since the last call. A failure is a side effect: it is logged
    /// and the next start of the daemon tries again.
    pub(super) async fn prune_merged_rounds(&mut self) {
        if self.merged_unpruned.is_empty() {
            return;
        }
        let merged = std::mem::take(&mut self.merged_unpruned);
        self.prune_rounds(merged, PruneReason::RoundMerged).await;
    }

    /// Removes the snapshots of every round of the state that was merged: the start's catch-up for rounds that were merged
    /// before this version removed their snapshots at the merge. What is removed is not there at the next start.
    pub(super) async fn prune_rounds_merged_earlier(&mut self) {
        let merged: Vec<(TeamId, RoundId)> = self
            .parts
            .state
            .teams()
            .iter()
            .flat_map(|team| {
                let ended_merged = team
                    .rounds()
                    .iter()
                    .filter(|round| round.ended() == Some(RoundEnd::Merged))
                    .map(|round| round.id().clone());
                // A pull request the human merged leaves its round approved: the item is what says it was merged.
                let item_merged = team
                    .items()
                    .iter()
                    .filter(|item| {
                        matches!(
                            item.phase(),
                            ItemPhase::Done {
                                completion: Completion::Merged { .. }
                            }
                        )
                    })
                    .filter_map(|item| team.round_of(item.id()))
                    .filter(|round| round.ended() == Some(RoundEnd::Approved))
                    .map(|round| round.id().clone());
                ended_merged.chain(item_merged).map(|round| (team.id().clone(), round))
            })
            .collect();
        self.prune_rounds(merged, PruneReason::MergedEarlier).await;
    }

    /// Removes the numbered snapshots of `rounds`, each with the team it belongs to, from the repository of its team: one
    /// look at the references of a repository serves all of its rounds.
    async fn prune_rounds(&self, rounds: Vec<(TeamId, RoundId)>, reason: PruneReason) {
        let now = match Timestamp::now(&self.parts.clock) {
            Ok(now) => now,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::SnapshotFailed.as_str(),
                    error = %agent_runtime::process::error_chain(&error),
                    "the snapshots of merged rounds are not pruned: the clock cannot be read"
                );
                return;
            }
        };
        let mut by_repo: BTreeMap<RepoName, (BTreeSet<RoundId>, BTreeMap<RoundId, TeamId>)> = BTreeMap::new();
        for (team, round) in rounds {
            let Some(found) = self.parts.state.team(&team) else {
                continue;
            };
            let (set, teams) = by_repo.entry(found.repo().clone()).or_default();
            set.insert(round.clone());
            teams.insert(round, team);
        }
        for (repo, (set, teams)) in by_repo {
            let Some(worktree) = self.worktree_of_repo(&repo).await else {
                log_decision(
                    "snapshot_prune",
                    &format!("repo={repo}"),
                    "kept: no worktree of the repository is left to run git in",
                );
                continue;
            };
            let removed = self.prune(&worktree, PruneRule::Rounds(&set), reason, now).await;
            for pruned in removed {
                let Some(team) = teams.get(&pruned.round) else {
                    continue;
                };
                let span = tracing::error_span!("round", team = %team, rounds = %pruned.round);
                let _entered = span.enter();
                tracing::info!(
                    event = LogEvent::RoundChanged.as_str(),
                    team = %team,
                    round = %pruned.round,
                    change = "snapshots_pruned",
                    count = pruned.numbers.len(),
                    reason = <&str>::from(reason),
                    "the snapshots of a merged round are removed"
                );
            }
        }
    }

    /// A worktree of `repo` that is on disk: git runs there, and the references it works on are the repository's. None when
    /// no worktree of the repository is left, or when the directory cannot be read.
    async fn worktree_of_repo(&self, repo: &RepoName) -> Option<AbsolutePath> {
        let directory = self.parts.store.home().worktrees_dir().join(repo.as_str());
        let mut entries = match tokio::fs::read_dir(&directory).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::SnapshotFailed.as_str(),
                    error = %error,
                    directory = %directory.display(),
                    "the worktrees of a repository cannot be listed: its merged snapshots stay until the next start"
                );
                return None;
            }
        };
        let mut found: BTreeSet<PathBuf> = BTreeSet::new();
        loop {
            match entries.next_entry().await {
                Ok(Some(entry)) => {
                    found.insert(entry.path());
                }
                Ok(None) => break,
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::SnapshotFailed.as_str(),
                        error = %error,
                        directory = %directory.display(),
                        "the worktrees of a repository cannot be listed: its merged snapshots stay until the next start"
                    );
                    return None;
                }
            }
        }
        for path in found {
            match tokio::fs::try_exists(path.join(".git")).await {
                Ok(true) => {}
                // A directory that is no worktree is not one to run git in.
                Ok(false) => continue,
                Err(error) => {
                    tracing::warn!(
                        event = LogEvent::SnapshotFailed.as_str(),
                        error = %error,
                        directory = %path.display(),
                        "a worktree of a repository cannot be looked at: another is tried for its merged snapshots"
                    );
                    continue;
                }
            }
            if let Ok(worktree) = validate_worktree_path(&path) {
                return Some(worktree);
            }
        }
        None
    }
}
