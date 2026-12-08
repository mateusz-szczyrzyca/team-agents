//! Reads and writes the harness-owned release in the approved holder's worktree.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use agent_core::config::{PublicationMode, RepoConfig};
use agent_core::decide::checks::versions::{code_changed_dirs, package_version};
use agent_core::decide::release_commits::{
    ReleaseCommit, ReleasedCrate, pending_release, release_commit_kind, release_subject, revert_subject,
};
use agent_core::decide::release_merge::ReleaseFacts;
use agent_core::fragment::parse_fragment;
use agent_core::ids::{AgentName, Clock, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::{AutopilotPrompt, Variables};
use agent_core::release_plan::{ReleaseCrate, ReleaseInput, is_owned_file, plan_release};
use agent_core::repo_path::RepoPath;
use agent_core::state::{CommitId, PrNumber, PullRequest};
use agent_runtime::agentbus::Outgoing;
use agent_runtime::git::{CommitIdentity, Git, GitError, Revision};
use agent_runtime::process::error_chain;
use agent_runtime::text_file::{read_text_file, replace_text_file};

use super::base_update::BaseStep;
use super::conflicts::ConflictStep;
use super::{Lead, PublishError};
use crate::daemon::owner::Owner;
use crate::daemon::owner::teams::BUS_SENDER;

/// Maximum size of an owned release text, in bytes.
pub(super) const RELEASE_TEXT_BYTES: usize = 8 * 1024 * 1024;

/// A failure preparing or applying the text edits of a release.
#[derive(Debug, thiserror::Error)]
pub(in crate::daemon::owner) enum ReleaseError {
    /// Git cannot read or commit the release's files.
    #[error("cannot read or commit release files")]
    Git(#[from] GitError),
    /// A required release file is absent from the tree.
    #[error("release file {path} is missing")]
    Missing {
        /// The required path.
        path: RepoPath,
    },
    /// A version cannot be read from the base manifest.
    #[error("base manifest {path} has no package version")]
    Version {
        /// The manifest.
        path: RepoPath,
    },
    /// The branch has the fragment but changes the code of no versioned crate, so there is nothing to raise.
    #[error("the pull request changes no versioned crate: there is no version to raise")]
    NoCrates,
    /// A constructed manifest path is invalid.
    #[error("invalid release path")]
    Path(#[from] agent_core::repo_path::InvalidRepoPath),
    /// The fragment does not follow the configured notes format.
    #[error("invalid release fragment")]
    Fragment(#[from] agent_core::fragment::FragmentError),
    /// The pure planner refused the input texts.
    #[error("cannot edit release texts")]
    Plan(#[from] agent_core::release::ReleaseError),
    /// An owned text cannot be read safely.
    #[error("cannot read release file {path:?}")]
    Read {
        /// The owned file.
        path: PathBuf,
        /// The bounded file reader failure.
        source: agent_runtime::text_file::TextFileError,
    },
    /// An owned text cannot be replaced atomically.
    #[error("cannot replace release file")]
    Replace(#[from] agent_runtime::text_file::ReplaceError),
    /// A release text cannot be written or removed.
    #[error("cannot write release file {path:?}")]
    Write {
        /// The file being changed.
        path: PathBuf,
        /// The filesystem failure.
        source: std::io::Error,
    },
}

/// The release commit and the raised crates recorded with its log event.
#[derive(Debug)]
pub(super) struct MadeRelease {
    /// The new commit that must be pushed and gated.
    pub(super) head: CommitId,
    /// Crate names with their new versions, in release order.
    pub(super) crates: String,
}

impl Owner {
    /// Reverts a previous harness release, restoring its fragment for the next release. On conflict, returns
    /// `on_conflict`, logging and messaging the holder with the pull request and release commit when escalating to
    /// the human.
    ///
    /// # Errors
    /// [`PublishError::Git`] when git cannot revert or push the branch.
    pub(super) async fn revert_release(
        &self,
        team: &TeamId,
        publisher: &Lead,
        pr: &PullRequest,
        git: &Git,
        (commit, tip): (&CommitId, CommitId),
        on_conflict: ConflictStep,
    ) -> Result<BaseStep, PublishError> {
        match git.revert_commit(commit, &revert_subject(pr.number)).await? {
            agent_runtime::git::RevertOutcome::Reverted { head } => {
                git.push_commit(&pr.branch, &head).await?;
                Ok(BaseStep::Wait)
            }
            agent_runtime::git::RevertOutcome::Conflicted => {
                if on_conflict == ConflictStep::AskHuman {
                    tracing::warn!(
                        event = LogEvent::GitCallFailed.as_str(),
                        team = %team,
                        pr = %pr.number,
                        commit = %commit,
                        "the release commit of an approved pull request cannot be reverted cleanly: the human is asked"
                    );
                    self.tell_holder_release_revert_conflict(team, publisher, pr, commit)
                        .await;
                }
                Ok(BaseStep::Conflict {
                    step: on_conflict,
                    head: tip,
                })
            }
        }
    }

    /// Sends the holder a harness bus message naming `pr` and `commit` when reverting a release conflicts on an
    /// `AskHuman` path, so the holder can include both in its question to the human.
    async fn tell_holder_release_revert_conflict(
        &self,
        team: &TeamId,
        publisher: &Lead,
        pr: &PullRequest,
        commit: &CommitId,
    ) {
        let Some(pulls) = self.pulls.as_ref() else {
            tracing::warn!(
                event = LogEvent::BusDown.as_str(),
                %team,
                task = %publisher.task,
                pr = %pr.number,
                commit = %commit,
                "cannot render release-revert conflict notice: pulls texts are absent"
            );
            return;
        };
        let text = match Variables::new()
            .with("pr", pr.number.to_string())
            .and_then(|values| values.with("release", commit.as_str()))
            .map_err(PublishError::from)
            .and_then(|values| Ok(pulls.texts.render(AutopilotPrompt::PrReleaseRevertConflict, &values)?))
        {
            Ok(text) => text,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    %team,
                    task = %publisher.task,
                    pr = %pr.number,
                    commit = %commit,
                    error = %error_chain(&error),
                    "cannot render release-revert conflict notice for the holder"
                );
                return;
            }
        };
        let (from, recipient): (AgentName, _) = match (BUS_SENDER.parse(), self.recipient_of(&publisher.task)) {
            (Ok(from), Ok(recipient)) => (from, recipient),
            (Err(error), _) => {
                tracing::error!(
                    %team,
                    task = %publisher.task,
                    error = %error_chain(&error),
                    "the harness has no name on the bus"
                );
                return;
            }
            (_, Err(error)) => {
                tracing::warn!(
                    event = LogEvent::BusDown.as_str(),
                    %team,
                    task = %publisher.task,
                    pr = %pr.number,
                    commit = %commit,
                    error = %error_chain(&error),
                    "the holder of a conflicting release revert has no bus recipient"
                );
                return;
            }
        };
        if let Err(error) = self
            .parts
            .bus
            .send(
                &from,
                &recipient,
                &Outgoing::Chat {
                    text: text.trim_end().to_owned(),
                },
            )
            .await
        {
            // AskHuman still proceeds via the conflict state so the human is not left unasked when the bus is down.
            tracing::warn!(
                event = LogEvent::BusDown.as_str(),
                %team,
                task = %publisher.task,
                pr = %pr.number,
                commit = %commit,
                error = %error_chain(&error),
                "cannot message the holder about a conflicting release revert"
            );
        }
    }

    /// Makes the release commit of `pr` from the base versions and pushes it; the gate runs on it in a later look. A
    /// release the texts refuse is not tried again: the human is asked.
    ///
    /// # Errors
    /// [`PublishError::Git`] when git cannot read, commit or push the release.
    pub(super) async fn make_release(
        &self,
        team: &TeamId,
        publisher: &Lead,
        pr: &PullRequest,
        git: &Git,
        (base, tip): (&CommitId, CommitId),
    ) -> Result<BaseStep, PublishError> {
        let made = match self.write_release(publisher, pr, git, base, &tip).await {
            Ok(made) => made,
            // The texts, not git, refused: looking again would refuse again, so the human is asked.
            Err(PublishError::Release(error)) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %team,
                    pr = %pr.number,
                    reason = %error_chain(&error),
                    "the release of an approved pull request cannot be made: the human is asked"
                );
                return Ok(BaseStep::Conflict {
                    step: ConflictStep::AskHuman,
                    head: tip,
                });
            }
            Err(error) => return Err(error),
        };
        git.push_commit(&pr.branch, &made.head).await?;
        tracing::info!(event = LogEvent::ReleaseCommitMade.as_str(), team = %team, pr = %pr.number,
            commit = %made.head, crates = %made.crates, "the release was committed and pushed before the merge gate");
        Ok(BaseStep::Wait)
    }

    /// The opt-in policy applies only to the publication mode kept on the team, even after configuration changes.
    pub(super) fn release_repo(&self, publisher: &Lead) -> Option<&RepoConfig> {
        let found = self.parts.state.find_task(&publisher.task)?;
        match found.team.publication() {
            PublicationMode::Integration => None,
            PublicationMode::PerItem => self
                .parts
                .settings
                .config
                .repo(&publisher.repo)
                .filter(|repo| repo.release.is_some()),
        }
    }

    /// Recognises only single-parent commits of this PR, made with the holder's harness identity, changing owned paths.
    ///
    /// # Errors
    /// [`PublishError::Git`] when commit metadata or changed paths cannot be read.
    pub(super) async fn release_commits(
        &self,
        publisher: &Lead,
        pr: PrNumber,
        git: &Git,
        base: &CommitId,
        tip: &CommitId,
    ) -> Result<Vec<(CommitId, ReleaseCommit)>, PublishError> {
        let Some(repo) = self.release_repo(publisher) else {
            return Ok(Vec::new());
        };
        let Some(release) = &repo.release else {
            return Ok(Vec::new());
        };
        let identity = CommitIdentity::for_agent(self.parts.settings.config.git(), &publisher.agent);
        let mut recognised = Vec::new();
        for commit in git.subjects_between(base, tip).await? {
            if commit.parents != 1 {
                continue;
            }
            let Some(kind) = release_commit_kind(&commit.subject) else {
                continue;
            };
            let (ReleaseCommit::Release { pr: number } | ReleaseCommit::Revert { pr: number }) = kind;
            if number != pr {
                continue;
            }
            let metadata = git.read_commit_metadata(&commit.commit).await?;
            if metadata.author_name != identity.name() || metadata.author_email != identity.email() {
                continue;
            }
            let paths = git.commit_paths_changed(&commit.commit).await?;
            if !paths.is_empty()
                && paths
                    .iter()
                    .all(|path| is_owned_file(release, &repo.versioned_dirs, path))
            {
                recognised.push((commit.commit, kind));
            }
        }
        Ok(recognised)
    }

    /// Reads the fragment and the last unreverted release at the current tip.
    ///
    /// # Errors
    /// [`PublishError::Git`] when commits or the fragment's presence cannot be read.
    pub(super) async fn release_facts(
        &self,
        publisher: &Lead,
        pr: &PullRequest,
        git: &Git,
        base: &CommitId,
        tip: &CommitId,
    ) -> Result<Option<ReleaseFacts>, PublishError> {
        let Some(repo) = self.release_repo(publisher) else {
            return Ok(None);
        };
        let release = repo.release.as_ref().ok_or(PublishError::Lost)?;
        let commits = self.release_commits(publisher, pr.number, git, base, tip).await?;
        Ok(Some(ReleaseFacts {
            fragment_in_head: git.tracks(&Revision::Commit(tip.clone()), &release.fragment).await?,
            pending_release: pending_release(&commits).cloned(),
        }))
    }

    /// Applies a pure release plan to the clean worktree, then commits only its owned paths.
    ///
    /// # Errors
    /// [`PublishError::Release`] when release files are absent, invalid or cannot be read or replaced;
    /// [`PublishError::Git`] when git cannot read or commit the release.
    pub(super) async fn write_release(
        &self,
        publisher: &Lead,
        pr: &PullRequest,
        git: &Git,
        base: &CommitId,
        tip: &CommitId,
    ) -> Result<MadeRelease, PublishError> {
        let repo = self.release_repo(publisher).ok_or(PublishError::Lost)?;
        let release = repo.release.as_ref().ok_or(PublishError::Lost)?;
        let files = git.range_changes(base, tip).await?;
        let rules = repo.checks.clone().unwrap_or_default();
        let dirs = code_changed_dirs(&rules, &repo.versioned_dirs, &files);
        if dirs.is_empty() {
            return Err(ReleaseError::NoCrates.into());
        }
        let mut crates = Vec::new();
        for dir in dirs {
            let path = RepoPath::try_from(format!("{dir}/Cargo.toml")).map_err(ReleaseError::from)?;
            let old = required(git, base, &path).await?;
            let version = package_version(&old).ok_or_else(|| ReleaseError::Version { path: path.clone() })?;
            let tag = dir.as_str().rsplit('/').next().ok_or(PublishError::Lost)?.to_owned();
            crates.push(ReleaseCrate {
                dir,
                tag,
                base: version,
                manifest: required(git, tip, &path).await?,
            });
        }
        let lock_path = RepoPath::try_from("Cargo.lock".to_owned()).map_err(ReleaseError::from)?;
        let lock = required(git, tip, &lock_path).await?;
        let notes = required(git, tip, &release.whatsnew).await?;
        let fragment = required(git, tip, &release.fragment).await?;
        let fragment = parse_fragment(&fragment, &release.tags).map_err(ReleaseError::from)?;
        let edits = plan_release(&ReleaseInput {
            crates: &crates,
            lock: &lock,
            whatsnew: &notes,
            fragment: &fragment,
            tags: &release.tags,
            date: self.parts.clock.now().date(),
            pr: pr.number,
        })
        .map_err(ReleaseError::from)?;
        let tree = git.toplevel().await?;
        let mut writes = vec![(lock_path, edits.lock), (release.whatsnew.clone(), edits.whatsnew)];
        for (dir, text) in edits.manifests {
            writes.push((
                RepoPath::try_from(format!("{dir}/Cargo.toml")).map_err(ReleaseError::from)?,
                text,
            ));
        }
        let mut paths: BTreeSet<RepoPath> = writes.iter().map(|(path, _)| path.clone()).collect();
        paths.insert(release.fragment.clone());
        let paths: Vec<RepoPath> = paths.into_iter().collect();
        let raised: Vec<_> = edits
            .raised
            .into_iter()
            .map(|raised| ReleasedCrate {
                tag: raised.name,
                version: raised.new,
            })
            .collect();
        let subject = release_subject(&raised, pr.number);
        let written = write_and_commit(git, tree.as_path(), (writes, &release.fragment), (&paths, &subject)).await;
        let head = match written {
            Ok(head) => head,
            Err(error) => {
                // The tree was clean when the release began: what was written for it is put back, so that the next look
                // does not wait for a holder who has no changes.
                if let Err(cleanup) = git.restore_paths(&paths).await {
                    tracing::warn!(
                        event = LogEvent::GitCallFailed.as_str(),
                        reason = %cleanup,
                        "cannot restore the files of a release that failed"
                    );
                }
                return Err(error);
            }
        };
        let crates = raised
            .iter()
            .map(|raised| format!("{} {}", raised.tag, raised.version))
            .collect::<Vec<_>>()
            .join(", ");
        Ok(MadeRelease { head, crates })
    }
}

/// Writes the owned texts, removes the fragment and commits `paths`; the caller restores `paths` when this fails.
///
/// # Errors
/// [`PublishError::Release`] when an owned file is missing or cannot be read, replaced or removed;
/// [`PublishError::Git`] when git cannot commit.
async fn write_and_commit(
    git: &Git,
    tree: &Path,
    (writes, fragment): (Vec<(RepoPath, String)>, &RepoPath),
    (paths, subject): (&[RepoPath], &str),
) -> Result<CommitId, PublishError> {
    for (path, text) in writes {
        let target = tree.join(path.as_str());
        let file = read_text_file(&target, RELEASE_TEXT_BYTES)
            .await
            .map_err(|source| ReleaseError::Read {
                path: target.clone(),
                source,
            })?
            .ok_or_else(|| ReleaseError::Missing { path: path.clone() })?;
        replace_text_file(&target, &text, file.mode)
            .await
            .map_err(ReleaseError::from)?;
    }
    let fragment_path = tree.join(fragment.as_str());
    tokio::fs::remove_file(&fragment_path)
        .await
        .map_err(|source| ReleaseError::Write {
            path: fragment_path,
            source,
        })?;
    Ok(git.commit_paths(paths, subject).await?)
}

/// Reads a required UTF-8 release file through git's bounded output reader.
async fn required(git: &Git, commit: &CommitId, path: &RepoPath) -> Result<String, ReleaseError> {
    git.file_at(&Revision::Commit(commit.clone()), path)
        .await?
        .ok_or_else(|| ReleaseError::Missing { path: path.clone() })
}
