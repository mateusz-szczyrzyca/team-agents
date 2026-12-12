//! The snapshots the daemon takes when it starts: one of each task whose run a restart or stop cut, when the round the run
//! worked for is still open. What the run left in the worktree is kept before anything else touches it; a snapshot that
//! fails is logged and the daemon goes on.

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_core::history::{Record, SnapshotRecord};
use agent_core::ids::{RoundId, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::snapshot_prune::{HeldSnapshot, PruneReason, SnapshotPrune};
use agent_core::state::{RunEnd, RunState, Timestamp};
use agent_runtime::git::{CommitIdentity, Snapshot as GitSnapshot};
use agent_runtime::history::Reader;
use agent_runtime::process::error_chain;
use agent_runtime::snapshot::{PruneRule, PrunedSnapshots, prune_numbered_snapshots_with_git, take_snapshot_with_git};
use tracing::Instrument;

use super::Owner;
use super::removal::checkout_of;

/// One megabyte, in bytes: the unit of `[snapshot] warn_mb`.
const MEGABYTE: u64 = 1024 * 1024;

/// A task whose last run was cut by a crash or a graceful stop while working for an open round.
struct CutTask {
    /// The team the task belongs to.
    team: TeamId,
    /// The open round the interrupted run worked for.
    round: RoundId,
    /// The task whose worktree is to be snapshotted.
    task: TaskId,
    /// The worktree path on disk, before configuration path validation.
    path: PathBuf,
    /// When a graceful stop ended the run (`None` when an unclean crash left the run in `Running` until `recover`).
    graceful_end: Option<Timestamp>,
}

impl Owner {
    /// Takes a snapshot of each task whose last run was cut by a crash (`interrupted`) or by a graceful stop of the daemon
    /// and whose round is still open, and records it in the history as of `now`.
    pub(super) async fn snapshot_interrupted(&mut self, interrupted: &[TaskId], now: Timestamp) {
        let warn_bytes = self.parts.settings.config.snapshot().warn_mb.saturating_mul(MEGABYTE);
        let history_path = self.parts.store.home().history_file();
        for target in self.cut_tasks(interrupted) {
            if let Some(ended_at) = target.graceful_end
                && already_snapshotted(&history_path, &target.round, &target.task, ended_at)
            {
                continue;
            }
            let span = tracing::error_span!(
                "snapshot",
                team = %target.team,
                round = %target.round,
                task = %target.task
            );
            let worktree = match validate_worktree_path(&target.path) {
                Ok(worktree) => worktree,
                Err(cause) => {
                    let _entered = span.enter();
                    tracing::warn!(
                        event = LogEvent::SnapshotFailed.as_str(),
                        task = %target.task,
                        round = %target.round,
                        error = %cause,
                        "a snapshot of an interrupted run cannot be taken: the daemon goes on without it"
                    );
                    continue;
                }
            };
            let git = self.task_git_with_identity(
                &target.task,
                &worktree,
                CommitIdentity::new(CHECKOUT_NAME.to_owned(), CHECKOUT_EMAIL.to_owned(), None),
            );
            match take_snapshot_with_git(&git, &target.round, &target.task, now, warn_bytes)
                .instrument(span.clone())
                .await
            {
                Ok(record) => {
                    let reference = format!(
                        "refs/agents/snapshots/{}/{}/{}",
                        target.round, target.task, record.number
                    );
                    self.cut_snapshots.insert(target.task.clone(), reference);
                    self.history.record(Record::Snapshot(Box::new(record)));
                    self.prune_after_snapshot(&worktree, &target.round, &target.task, now)
                        .instrument(span.clone())
                        .await;
                }
                Err(error) => {
                    let _entered = span.enter();
                    tracing::warn!(
                        event = LogEvent::SnapshotFailed.as_str(),
                        task = %target.task,
                        round = %target.round,
                        error = error_chain(&error),
                        "a snapshot of an interrupted run cannot be taken: the daemon goes on without it"
                    );
                }
            }
        }
    }

    /// Records a snapshot that a producer took with `Git::snapshot` itself, not through [`take_snapshot_with_git`]: a bringing over
    /// or a worker's recovery. Then the task's older ones beyond `[snapshot] keep` are removed, as after any snapshot. A
    /// clock that gives no time is logged and nothing is recorded or removed: the next snapshot of the task tries again.
    pub(super) async fn note_snapshot(
        &self,
        worktree: &AbsolutePath,
        round: &RoundId,
        task: &TaskId,
        snapshot: GitSnapshot,
    ) {
        let now = match Timestamp::now(&self.parts.clock) {
            Ok(now) => now,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::SnapshotFailed.as_str(),
                    task = %task,
                    round = %round,
                    error = %error,
                    "a snapshot taken for a request cannot be recorded: the clock gives no time"
                );
                return;
            }
        };
        let record = SnapshotRecord {
            round: round.clone(),
            task: task.clone(),
            number: snapshot.number,
            at: now,
            commit: snapshot.commit,
            head: snapshot.head,
            bytes: snapshot.bytes,
        };
        self.history.record(Record::Snapshot(Box::new(record)));
        self.prune_after_snapshot(worktree, round, task, now).await;
    }

    /// Removes the snapshots of `task` in `round` beyond the newest `[snapshot] keep`, once a new one is taken and recorded.
    /// The snapshot a briefing was built from and the agent has not been told of stays. A failure is a side effect: it is
    /// logged, nothing fails, and the next snapshot of the task tries again.
    pub(super) async fn prune_after_snapshot(
        &self,
        worktree: &AbsolutePath,
        round: &RoundId,
        task: &TaskId,
        now: Timestamp,
    ) {
        let in_use: Vec<HeldSnapshot> = self
            .cut_snapshots
            .get(task)
            .and_then(|reference| held_snapshot(reference, round, task))
            .into_iter()
            .collect();
        let rule = PruneRule::Task {
            round,
            task,
            keep: self.parts.settings.config.snapshot().keep_newest(),
            in_use: &in_use,
        };
        self.prune(worktree, rule, PruneReason::BeyondKeep, now).await;
    }

    /// Removes the numbered snapshots `rule` names from the repository of `worktree`, tells the history what went and logs
    /// what could not; returns what was removed.
    pub(super) async fn prune(
        &self,
        worktree: &AbsolutePath,
        rule: PruneRule<'_>,
        reason: PruneReason,
        now: Timestamp,
    ) -> Vec<PrunedSnapshots> {
        self.remember_checkout(worktree).await;
        let git = self.git_for_checkout(
            worktree,
            CommitIdentity::new(CHECKOUT_NAME.to_owned(), CHECKOUT_EMAIL.to_owned(), None),
        );
        let report = prune_numbered_snapshots_with_git(&git, rule).await;
        if let Some(failure) = &report.failure {
            tracing::warn!(
                event = LogEvent::SnapshotFailed.as_str(),
                error = %error_chain(failure),
                "old snapshots cannot be pruned: they stay, and the next prune tries again"
            );
        }
        let prunes = report
            .removed
            .iter()
            .map(|pruned| SnapshotPrune {
                round: pruned.round.clone(),
                task: pruned.task.clone(),
                at: now,
                numbers: pruned.numbers.clone(),
                reason,
            })
            .collect();
        self.history.write_snapshot_prunes(prunes);
        report.removed
    }

    /// Records the checkout of the repository `worktree` belongs to, in the home, so that its numbered snapshots can still
    /// be pruned once every worktree of the repository is gone. Only a change of the record is written. A failure is logged
    /// and the prune goes on: the next prune records it again.
    pub(super) async fn remember_checkout(&self, worktree: &AbsolutePath) {
        // Legacy worktrees have no independent identity: only the saved checkout is trusted.
        match super::removal::has_record(self.parts.store.home(), worktree.as_path()).await {
            Ok(true) => {}
            Ok(false) => return,
            Err(failure) => {
                tracing::warn!(
                    event = LogEvent::SnapshotFailed.as_str(),
                    worktree = %worktree.as_path().display(),
                    error = %failure.message,
                    "the checkout of the repository cannot be inspected"
                );
                return;
            }
        }
        let Some((repo, task)) = self.parts.store.home().worktree_of(worktree.as_path()) else {
            return;
        };
        let git = self.task_git_with_identity(
            &task,
            worktree,
            CommitIdentity::new(CHECKOUT_NAME.to_owned(), CHECKOUT_EMAIL.to_owned(), None),
        );
        let checkout = match checkout_of(&git).await {
            Ok(checkout) => checkout,
            Err(failure) => {
                tracing::warn!(
                    event = LogEvent::SnapshotFailed.as_str(),
                    repo = %repo,
                    error = %failure.message,
                    "the checkout of the repository is not recorded: its snapshots are pruned from a worktree only"
                );
                return;
            }
        };
        let file = self.parts.store.home().snapshot_checkout_file(&repo);
        if let Err(error) = write_checkout(&file, checkout.as_path()).await {
            tracing::warn!(
                event = LogEvent::SnapshotFailed.as_str(),
                repo = %repo,
                error = %error,
                file = %file.display(),
                "the checkout of the repository cannot be recorded: its snapshots stay if its worktrees go"
            );
        }
    }

    /// Every task in the state whose last run was cut by an unclean crash (`interrupted`) or by a graceful stop
    /// (`RunEnd::NoStatus { exit_code: None }`) and worked for a round that is still open.
    fn cut_tasks(&self, interrupted: &[TaskId]) -> Vec<CutTask> {
        let mut targets = Vec::new();
        for team in self.parts.state.teams() {
            let crew = team.crew().roster().into_iter().map(|(_, member)| member);
            for member in crew.chain(team.reviewers().iter()) {
                let task = member.task();
                let Some(run) = member.runs().last() else {
                    continue;
                };
                let graceful_end = if interrupted.contains(task) {
                    None
                } else if let RunState::Ended {
                    at,
                    end: RunEnd::NoStatus { exit_code: None },
                } = run.state()
                {
                    Some(*at)
                } else {
                    continue;
                };
                let Some(round) = run
                    .rounds()
                    .iter()
                    .rev()
                    .find(|round| team.round(round).is_some_and(agent_core::state::Round::is_open))
                    .cloned()
                else {
                    continue;
                };
                targets.push(CutTask {
                    team: team.id().clone(),
                    round,
                    task: task.clone(),
                    path: self.parts.store.home().worktree_dir(team.repo(), task),
                    graceful_end,
                });
            }
        }
        targets
    }
}

/// The numbered snapshot `reference` names, when it is one of `task` in `round`; a checkpoint's snapshot has no number.
fn held_snapshot(reference: &str, round: &RoundId, task: &TaskId) -> Option<HeldSnapshot> {
    let rest = reference.strip_prefix(&format!("refs/agents/snapshots/{round}/{task}/"))?;
    // Not a number: the reference of another kind of snapshot, which no prune touches.
    let Ok(number) = rest.parse() else {
        return None;
    };
    Some(HeldSnapshot {
        task: task.clone(),
        number,
    })
}

/// The name git is given for the commits of the look at a checkout, which commits nothing.
const CHECKOUT_NAME: &str = "team-agents";

/// The e-mail address git is given for the look at a checkout, which commits nothing.
const CHECKOUT_EMAIL: &str = "team-agents@team-agents.invalid";

/// Writes `checkout` into `file` unless the file already says so: a temporary file that is then renamed over it, so that a
/// reader sees the old text or the new one.
///
/// # Errors
/// [`std::io::Error`] when the directory, the temporary file or the rename fails.
async fn write_checkout(file: &Path, checkout: &Path) -> std::io::Result<()> {
    let text = format!("{}\n", checkout.display());
    if tokio::fs::read_to_string(file).await.is_ok_and(|found| found == text) {
        return Ok(());
    }
    if let Some(parent) = file.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let temporary = PathBuf::from(format!("{}.tmp", file.display()));
    tokio::fs::write(&temporary, text).await?;
    tokio::fs::rename(&temporary, file).await
}

/// Validates `path` as an [`AbsolutePath`], returning the human-readable cause when `path` is not valid UTF-8 or not an
/// absolute path.
pub(super) fn validate_worktree_path(path: &Path) -> Result<AbsolutePath, String> {
    let Some(text) = path.to_str() else {
        return Err(format!("the worktree path {} is not valid UTF-8", path.display()));
    };
    AbsolutePath::from_str(text).map_err(|error| error_chain(&error))
}

/// Whether `history_path` already records a snapshot of `task` in `round` taken at or after `ended_at`.
fn already_snapshotted(history_path: &Path, round: &RoundId, task: &TaskId, ended_at: Timestamp) -> bool {
    let Ok(reader) = Reader::open(history_path) else {
        return false;
    };
    let Ok(snapshots) = reader.snapshots_of_round(round) else {
        return false;
    };
    snapshots
        .iter()
        .any(|snapshot| &snapshot.task == task && snapshot.at >= ended_at)
}
