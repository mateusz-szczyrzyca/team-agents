//! The work of a list without items. A team on such a list has one round for the whole work and no pull request, so
//! nothing publishes what its lead committed. When the team closes with commits on the lead's branch, the human is
//! told, and the branch and the lead's worktree stay.

use std::fmt;
use std::str::FromStr;

use agent_core::ids::{AgentName, BranchName, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::{HarnessPrompt, Variables};
use agent_runtime::git::{Git, GitError, Revision};
use agent_runtime::process::error_chain;

use super::Owner;
use super::rounds::PublishError;
use crate::daemon::team::member_task_branch;

/// How many commits the lead's branch has that the base branch does not, as the human is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Commits {
    /// Git counted this many, and there is at least one.
    Counted(u64),
    /// Git could not count.
    Unknown,
}

impl fmt::Display for Commits {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Counted(count) => write!(out, "{count}"),
            Self::Unknown => out.write_str("an unknown number of"),
        }
    }
}

/// What the lead's branch holds that the base does not, found for the notice of the human.
#[derive(Debug)]
struct Unpublished {
    /// The lead's task.
    task: TaskId,
    /// The branch of the lead's task.
    branch: BranchName,
    /// How many commits it has past the base.
    commits: Commits,
}

/// Why the commits of the lead's branch could not be counted.
#[derive(Debug, thiserror::Error)]
enum CountError {
    /// The lead's task is not in the state.
    #[error("the lead's task {task} is not in the state")]
    LostTask {
        /// The task.
        task: TaskId,
    },
    /// The repository of the team is not in the configuration, so its base branch is not known.
    #[error("the repository of team {team} is not in the configuration")]
    LostRepo {
        /// The team.
        team: TeamId,
    },
    /// The agent name or the branch name of the lead's task is not valid.
    #[error("the lead's task {task} has no valid agent or branch name")]
    Names {
        /// The task.
        task: TaskId,
        /// What is wrong with the name.
        detail: String,
    },
    /// Git cannot be run in the lead's worktree.
    #[error("git cannot be run in the worktree of task {task}")]
    Worktree {
        /// The task.
        task: TaskId,
        /// Why not.
        #[source]
        source: Box<PublishError>,
    },
    /// Git could not count.
    #[error("git cannot count the commits of {branch}")]
    Git {
        /// The branch.
        branch: BranchName,
        /// What git said.
        #[source]
        source: GitError,
    },
}

impl Owner {
    /// Tells the human of the commits on the lead's branch of `team` when its list has no items and the lead's branch has
    /// commits past the base: one log record and one notification. A branch without commits is not worth a notice, and a
    /// count that fails is told as an unknown number, so that no team closes with commits without the human knowing.
    pub(super) async fn tell_of_unpublished_work(&mut self, team: &TeamId) {
        let Some(found) = self.parts.state.team(team) else {
            return;
        };
        if !found.items().is_empty() {
            return;
        }
        let Some((_, lead)) = found.crew().roster().into_iter().next() else {
            return;
        };
        let task = lead.task().clone();
        let counted = self.count_lead_commits(team, &task).await;
        let (branch, commits) = match counted {
            Ok((branch, 0)) => {
                tracing::debug!(team = %team, task = %task, branch = %branch, "the lead's branch has no commits past the base");
                return;
            }
            Ok((branch, count)) => (branch, Commits::Counted(count)),
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %team,
                    task = %task,
                    error = %error_chain(&error),
                    "the commits of the lead's branch cannot be counted: the human is told of an unknown number"
                );
                let Some(branch) = self.lead_branch(&task) else {
                    return;
                };
                (branch, Commits::Unknown)
            }
        };
        self.announce_unpublished(team, Unpublished { task, branch, commits })
            .await;
    }

    /// The branch of the lead's task, named after the agent its task was first given to.
    fn lead_branch(&self, task: &TaskId) -> Option<BranchName> {
        let found = self.parts.state.find_task(task)?;
        match member_task_branch(found.member) {
            Ok(branch) => Some(branch),
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::NotificationFailed.as_str(),
                    task = %task,
                    error = %error_chain(&error),
                    "the lead's branch has no valid name: the human cannot be told of its unpublished work"
                );
                None
            }
        }
    }

    /// Counts the commits the branch of `task` has past the base branch of `team`'s repository.
    async fn count_lead_commits(&self, team: &TeamId, task: &TaskId) -> Result<(BranchName, u64), CountError> {
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| CountError::LostTask { task: task.clone() })?;
        let repo = found.team.repo().clone();
        let names = |detail: String| CountError::Names {
            task: task.clone(),
            detail,
        };
        let agent = AgentName::from_str(found.member.agent().name()).map_err(|error| names(error_chain(&error)))?;
        let branch = member_task_branch(found.member).map_err(|error| names(error_chain(&error)))?;
        let base = self
            .parts
            .settings
            .config
            .repo(&repo)
            .map(|config| config.base_branch.clone())
            .ok_or_else(|| CountError::LostRepo { team: team.clone() })?;
        let git: Git = self
            .worktree_git(&repo, task, &agent)
            .map_err(|source| CountError::Worktree {
                task: task.clone(),
                source: Box::new(source),
            })?;
        let count = git
            .commits_ahead(&Revision::Branch(base), &Revision::Branch(branch.clone()))
            .await
            .map_err(|source| CountError::Git {
                branch: branch.clone(),
                source,
            })?;
        Ok((branch, count))
    }

    /// Writes the log record of unpublished work and sends the notification of the human.
    async fn announce_unpublished(&mut self, team: &TeamId, work: Unpublished) {
        tracing::warn!(
            event = LogEvent::ItemlessWorkUnpublished.as_str(),
            team = %team,
            task = %work.task,
            branch = %work.branch,
            commits = %work.commits,
            "a team on a list without items closed with commits that nothing publishes"
        );
        let values = Variables::new()
            .with("team", team.as_str())
            .and_then(|v| v.with("task", work.task.as_str()))
            .and_then(|v| v.with("branch", work.branch.as_str()))
            .and_then(|v| v.with("commits", work.commits.to_string()));
        let rendered = values.map_err(|error| error_chain(&error)).and_then(|values| {
            self.parts
                .texts
                .render(HarnessPrompt::NoticeItemlessWorkUnpublished, &values)
                .map_err(|error| error_chain(&error))
        });
        match rendered {
            Ok(text) => {
                let (title, body) = text.split_once('\n').unwrap_or((text.as_str(), ""));
                self.deliver(title, body.trim(), "notice of unpublished work").await;
            }
            Err(error) => tracing::warn!(
                event = LogEvent::NotificationFailed.as_str(),
                team = %team,
                error = %error,
                "cannot render the notice of unpublished work"
            ),
        }
    }
}
