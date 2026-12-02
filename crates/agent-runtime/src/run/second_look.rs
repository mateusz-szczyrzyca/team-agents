//! The second look at the commits of a run, when its process is gone: the guard's hook can be got past, so every commit
//! the run made is judged again by the same rule, and a commit it would have refused is named.

use agent_core::config::{Checks, CommitGuard, RepoConfig};
use agent_core::log::LogEvent;
use agent_core::repo_path::RepoPath;
use agent_core::state::CommitId;

use super::{EngineParts, RunJob, launch};
use crate::commit_guard::{Bypassed, judge_run};
use crate::git::{GitError, Revision};
use crate::process::error_chain;

/// How many characters of a commit's hash the note of the run keeps.
const SHORT_HASH: usize = 7;

/// How long git may take to say where the run ended, in seconds.
const LOOKUP_SECONDS: u64 = 10;

/// The repository of `job` and its checks when the second look applies to the run: it is in a task worktree of a
/// repository whose guard is on and whose checks name test files.
fn applies<'a>(parts: &'a EngineParts, job: &RunJob) -> Option<(&'a RepoConfig, &'a Checks)> {
    let (repo_name, _task) = parts.store.home().worktree_of(job.working_dir.as_path())?;
    let repo = parts.config.repo(&repo_name)?;
    let checks = guarded_checks(repo)?;
    Some((repo, checks))
}

/// The commit the worktree of `job` is at before the run starts, when the second look applies to it; `None` otherwise,
/// so that a run it does not apply to costs no git call. A commit that cannot be read is logged: that run is not judged.
pub(super) async fn start_of(parts: &EngineParts, job: &RunJob) -> Option<CommitId> {
    applies(parts, job)?;
    match launch::lookup_git(&job.working_dir)
        .with_deadline(tokio::time::Instant::now() + std::time::Duration::from_secs(LOOKUP_SECONDS))
        .rev_parse(&Revision::Head)
        .await
    {
        Ok(head) => Some(head),
        Err(error) => {
            tracing::warn!(
                event = LogEvent::GitCallFailed.as_str(),
                task = %job.task,
                run = %job.run,
                error = %error_chain(&error),
                "the commits of the run will not be judged again: its start cannot be read"
            );
            None
        }
    }
}

/// Judges the commits of `job` after `from` (what [`start_of`] gave) again. Each commit the guard would have refused is
/// logged as `commit_guard_bypassed` and listed in the run's note. A failure of git is logged and the run goes on.
pub(super) async fn record_bypassed(parts: &EngineParts, job: &RunJob, from: &CommitId) {
    let Some((repo, checks)) = applies(parts, job) else {
        return;
    };
    let home = parts.store.home();
    let git = launch::lookup_git(&job.working_dir)
        .with_deadline(tokio::time::Instant::now() + std::time::Duration::from_secs(LOOKUP_SECONDS));
    let found = match run_commits(&git, checks, repo, from).await {
        Ok(found) => found,
        Err(error) => {
            tracing::warn!(
                event = LogEvent::GitCallFailed.as_str(),
                task = %job.task,
                run = %job.run,
                error = %error,
                "the commits of the run could not be judged again"
            );
            return;
        }
    };
    if found.is_empty() {
        return;
    }
    for bypassed in &found {
        tracing::warn!(
            event = LogEvent::CommitGuardBypassed.as_str(),
            task = %job.task,
            run = %job.run,
            commit = %bypassed.commit,
            paths = %joined(&bypassed.paths),
            "a commit of the run got past the commit guard"
        );
    }
    let path = home.commit_guard_bypassed_file(&job.task, &job.run);
    if let Err(error) = tokio::fs::write(&path, note(&found)).await {
        tracing::warn!(
            event = LogEvent::GitCallFailed.as_str(),
            task = %job.task,
            run = %job.run,
            error = %error_chain(&error),
            "cannot write the commit-guard-bypassed note"
        );
    }
}

/// The checks of `repo` when the second look applies to it: its guard is on and the checks name test files.
fn guarded_checks(repo: &RepoConfig) -> Option<&Checks> {
    let checks = repo.checks.as_ref()?;
    if repo.commit_guard == CommitGuard::Disabled || checks.test_paths.as_slice().is_empty() {
        return None;
    }
    Some(checks)
}

/// The commits the guard would refuse among those from `from` to where the worktree of `git` is now.
async fn run_commits(
    git: &crate::git::Git,
    checks: &Checks,
    repo: &RepoConfig,
    from: &CommitId,
) -> Result<Vec<Bypassed>, SecondLookError> {
    let to = git.rev_parse(&Revision::Head).await.map_err(SecondLookError::Head)?;
    judge_run(git, checks, &repo.base_branch, from, &to)
        .await
        .map_err(SecondLookError::Judge)
}

/// Why the commits of a run could not be judged again.
#[derive(Debug, thiserror::Error)]
enum SecondLookError {
    /// Git could not say where the run ended.
    #[error("cannot read where the run ended: {}", error_chain(.0))]
    Head(GitError),
    /// The commits could not be read or judged.
    #[error("cannot judge the commits of the run: {}", error_chain(.0))]
    Judge(crate::commit_guard::GuardError),
}

/// The paths of `paths`, separated by a space.
fn joined(paths: &[RepoPath]) -> String {
    paths.iter().map(ToString::to_string).collect::<Vec<_>>().join(" ")
}

/// The text of the note: a line `<short hash> <path>` for each path of each commit.
fn note(found: &[Bypassed]) -> String {
    found
        .iter()
        .flat_map(|bypassed| {
            let hash = bypassed.commit.to_string();
            let short = hash.get(..SHORT_HASH).unwrap_or(&hash).to_owned();
            bypassed
                .paths
                .iter()
                .map(move |path| format!("{short} {path}\n"))
                .collect::<Vec<_>>()
        })
        .collect()
}
