//! The numbered snapshots of a round that was merged are removed: when the round is closed as merged, and at the start of
//! the daemon for the rounds merged before this version removed them. A round closed otherwise keeps all of its snapshots:
//! they may be the only copy of uncommitted work.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::config::{AbsolutePath, RepoName};
use agent_core::ids::{RoundId, TeamId};
use agent_core::log::LogEvent;
use agent_core::snapshot_prune::PruneReason;
use agent_core::state::{Completion, ItemPhase, RoundEnd, Timestamp};
use agent_runtime::snapshot::PruneRule;
use agent_runtime::store::Home;

use super::Owner;
use super::snapshots::validate_worktree_path;

/// Which rounds a prune of numbered snapshots is for.
#[derive(Debug, Clone, Copy)]
enum RoundsOf {
    /// Merged rounds: every numbered snapshot of them goes, for the reason given.
    Merged(PruneReason),
    /// Open rounds: the newest `keep` of each task stay, whatever was pruned before.
    Open(NonZeroU32),
}

impl Owner {
    /// Removes the snapshots of the rounds closed as merged since the last call. A failure is a side effect: it is logged
    /// and the next start of the daemon tries again.
    pub(super) async fn prune_merged_rounds(&mut self) {
        if self.merged_unpruned.is_empty() {
            return;
        }
        let merged = std::mem::take(&mut self.merged_unpruned);
        self.prune_rounds(merged, RoundsOf::Merged(PruneReason::RoundMerged))
            .await;
    }

    /// Applies the retention to the open rounds of the state: at the start of the daemon, so that a removal that failed
    /// before, and a task that takes no snapshot now, are tried again. The newest `[snapshot] keep` of each task stay.
    pub(super) async fn prune_open_rounds(&self) {
        let open: Vec<(TeamId, RoundId)> = self
            .parts
            .state
            .teams()
            .iter()
            .flat_map(|team| {
                team.rounds()
                    .iter()
                    .filter(|round| round.is_open())
                    .map(|round| (team.id().clone(), round.id().clone()))
            })
            .collect();
        if open.is_empty() {
            return;
        }
        let keep = self.parts.settings.config.snapshot().keep_newest();
        self.prune_rounds(open, RoundsOf::Open(keep)).await;
    }

    /// The start's pruning: the rounds merged before this version, and the retention of the open rounds, which retries a
    /// removal that failed before.
    pub(super) async fn prune_at_start(&mut self) {
        self.remember_checkouts().await;
        self.prune_rounds_merged_earlier().await;
        self.prune_open_rounds().await;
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
        self.prune_rounds(merged, RoundsOf::Merged(PruneReason::MergedEarlier))
            .await;
    }

    /// Removes the numbered snapshots `scope` names of `rounds`, each with the team it belongs to, from the repository of
    /// its team: one look at the references of a repository serves all of its rounds.
    async fn prune_rounds(&self, rounds: Vec<(TeamId, RoundId)>, scope: RoundsOf) {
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
            let Some(worktree) = self.checkout_of_repo(&repo).await else {
                tracing::warn!(
                    event = LogEvent::SnapshotFailed.as_str(),
                    repo = %repo,
                    "the snapshots of the rounds of the repository are kept: no worktree or recorded checkout of it is left"
                );
                continue;
            };
            let (rule, reason) = match scope {
                RoundsOf::Merged(reason) => (PruneRule::Rounds(&set), reason),
                RoundsOf::Open(keep) => (PruneRule::Open { rounds: &set, keep }, PruneReason::BeyondKeep),
            };
            let removed = self.prune(&worktree, rule, reason, now).await;
            let RoundsOf::Merged(reason) = scope else {
                continue;
            };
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

    /// A checkout to run git in for `repo`: a worktree of it that is on disk, else the checkout the daemon recorded for it
    /// (see `remember_checkout`). None when neither is left.
    pub(super) async fn checkout_of_repo(&self, repo: &RepoName) -> Option<AbsolutePath> {
        if let Some(worktree) = self.worktree_of_repo(repo).await {
            return Some(worktree);
        }
        self.recorded_checkout_of_repo(repo).await
    }

    /// The checkout the daemon recorded for `repo` (see `remember_checkout`), when it is still on disk.
    pub(super) async fn recorded_checkout_of_repo(&self, repo: &RepoName) -> Option<AbsolutePath> {
        let file = self.parts.store.home().snapshot_checkout_file(repo);
        let text = match tokio::fs::read_to_string(&file).await {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::SnapshotFailed.as_str(),
                    repo = %repo,
                    error = %error,
                    file = %file.display(),
                    "the recorded checkout of the repository cannot be read"
                );
                return None;
            }
        };
        let checkout = match AbsolutePath::from_str(text.trim_end()) {
            Ok(checkout) => checkout,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::SnapshotFailed.as_str(),
                    repo = %repo,
                    error = %agent_runtime::process::error_chain(&error),
                    file = %file.display(),
                    "the recorded checkout of the repository is not an absolute path"
                );
                return None;
            }
        };
        match tokio::fs::try_exists(checkout.as_path()).await {
            Ok(true) => Some(checkout),
            // A checkout that is gone holds no snapshot any more to prune from; the caller says so.
            Ok(false) => None,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::SnapshotFailed.as_str(),
                    repo = %repo,
                    error = %error,
                    directory = %checkout.as_path().display(),
                    "the recorded checkout of the repository cannot be looked at"
                );
                None
            }
        }
    }

    /// Records the checkout of every repository that has a task worktree on disk, so that its merged rounds can still be
    /// pruned once every worktree is gone. Called at the start and before the merged worktrees are removed.
    pub(super) async fn remember_checkouts(&self) {
        let root = self.parts.store.home().worktrees_dir();
        for repo in directory_entries(&root).await {
            if let Some(worktree) = worktree_in(self.parts.store.home(), &repo).await {
                self.remember_checkout(&worktree).await;
            }
        }
    }

    /// A worktree of `repo` that is on disk: git runs there, and the references it works on are the repository's. None when
    /// no worktree of the repository is left, or when the directory cannot be read.
    async fn worktree_of_repo(&self, repo: &RepoName) -> Option<AbsolutePath> {
        let home = self.parts.store.home();
        worktree_in(home, &home.worktrees_dir().join(repo.as_str())).await
    }
}

/// The first worktree in `directory` that is on disk and has an identity record, as an absolute path: an entry without a
/// `.git` is no worktree, and one without a record was made before records existed and git is refused there (#809); both
/// are skipped, so git never runs where it would fail. None when there is none, or when the directory cannot be read.
async fn worktree_in(home: &Home, directory: &Path) -> Option<AbsolutePath> {
    let mut entries = match tokio::fs::read_dir(directory).await {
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
        match super::removal::has_record(home, &path).await {
            Ok(true) => {}
            // A legacy worktree: the recorded checkout or a recorded worktree serves instead.
            Ok(false) => continue,
            Err(failure) => {
                tracing::warn!(
                    event = LogEvent::SnapshotFailed.as_str(),
                    error = %failure.message,
                    directory = %path.display(),
                    "the identity record of a worktree cannot be looked at: another is tried for its merged snapshots"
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

/// The entries of `dir`, or none when it does not exist. A failure to read it is logged, and the entries read before it are
/// returned: the caller works with what it has, and the next start lists the directory again.
async fn directory_entries(dir: &Path) -> Vec<PathBuf> {
    let mut entries = Vec::new();
    let mut listing = match tokio::fs::read_dir(dir).await {
        Ok(listing) => listing,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return entries,
        Err(error) => {
            tracing::warn!(
                event = LogEvent::SnapshotFailed.as_str(),
                error = %error,
                directory = %dir.display(),
                "a directory of the worktrees cannot be listed: the checkouts in it are not recorded"
            );
            return entries;
        }
    };
    loop {
        match listing.next_entry().await {
            Ok(Some(entry)) => entries.push(entry.path()),
            Ok(None) => return entries,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::SnapshotFailed.as_str(),
                    error = %error,
                    directory = %dir.display(),
                    "a directory of the worktrees cannot be read to the end: the checkouts after the failure are not recorded"
                );
                return entries;
            }
        }
    }
}
