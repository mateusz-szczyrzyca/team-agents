//! Asks a pool worker to check a round's diff against the repository's checklist before the round goes to its review, and
//! holds the round for the report up to `[workers] checklist_minutes`. The report reaches the lead as the answer to the
//! request, worded by `words_of`; what to do next is decided by `agent_core::decide::checklist`.

use std::path::Path;
use std::str::FromStr;

use crate::daemon::team::NoticeRenderError;
use agent_core::config::{AbsolutePath, Program};
use agent_core::decide::checklist::{ChecklistState, ChecklistStep, checklist_step, checklist_title};
use agent_core::ids::TaskId;
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::repo_path::RepoPath;
use agent_core::state::Timestamp;
use agent_runtime::agentbus::{DelegationStatus, HelperEntry, RequestId};
use agent_runtime::process::error_chain;
use agent_runtime::worker_request::{Pending, Settlement};

use super::super::Owner;
use super::super::gate::triage::{TriageRequest, ask_triage};
use super::PublishError;
use super::checks::{Held, Reviewing};
use super::publish::Site;

/// How a checklist ended, as the log names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    /// The worker's report came back and went to the lead.
    Reported,
    /// The worker's request failed or could not be done.
    Failed,
    /// The round went on while the worker was still reading.
    TimedOut,
    /// No request was made: the round went on without the checklist.
    NotAsked,
}

impl Outcome {
    /// The name of the outcome in the `outcome` field of `review_checklist_ended`.
    #[must_use]
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Reported => "reported",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::NotAsked => "not_asked",
        }
    }
}

/// Whole minutes from `asked` to `now`; `None` when the clock went back, because then the age is unknown.
fn minutes_since(now: Timestamp, asked: Timestamp) -> Option<u64> {
    let elapsed = std::time::Duration::try_from(now.as_utc() - asked.as_utc()).ok()?;
    Some(elapsed.as_secs() / 60)
}

/// Whole minutes waited from `asked` to `now`; `0` when the clock went back.
#[cfg_attr(not(test), expect(dead_code, reason = "wired in the GREEN commit for finding 13"))]
fn waited_minutes(_now: Timestamp, _asked: Timestamp) -> u64 {
    u64::MAX
}

/// The outcome a finished request has, or `None` while it is still out.
const fn finished(status: DelegationStatus) -> Option<Outcome> {
    match status {
        DelegationStatus::Done => Some(Outcome::Reported),
        DelegationStatus::Failed | DelegationStatus::Unclear => Some(Outcome::Failed),
        DelegationStatus::Queued | DelegationStatus::Starting | DelegationStatus::Running => None,
    }
}

/// The newest request of `task` whose text starts with the checklist `title`: the key the daemon finds it by.
fn newest_checklist<'a>(entries: &'a [HelperEntry], task: &TaskId, title: &str) -> Option<&'a HelperEntry> {
    entries
        .iter()
        .filter(|entry| entry.from_task == *task && entry.request.starts_with(title))
        .max_by_key(|entry| entry.id.number())
}

/// Writes `review_checklist_ended` for a round whose checklist did not reach the lead: `request` is named when one was made.
pub(in crate::daemon::owner) fn log_not_reported(
    task: &TaskId,
    request: Option<RequestId>,
    outcome: Outcome,
    error: Option<&str>,
) {
    if let Some(request) = request {
        tracing::info!(
            event = LogEvent::ReviewChecklistEnded.as_str(),
            task = %task,
            request = %request,
            outcome = outcome.as_str(),
            "the checklist of a round ended and the round goes on"
        );
    } else {
        tracing::info!(
            event = LogEvent::ReviewChecklistEnded.as_str(),
            task = %task,
            outcome = outcome.as_str(),
            error = error.unwrap_or_default(),
            "the checklist of a round was not asked and the round goes on"
        );
    }
}

/// The path of the home as an absolute path a request can name, or why it cannot be one.
fn absolute_of(path: &Path) -> Result<AbsolutePath, PublishError> {
    let text = path.to_str().ok_or_else(|| PublishError::Path {
        path: path.to_path_buf(),
        source: None,
    })?;
    AbsolutePath::from_str(text).map_err(|source| PublishError::Path {
        path: path.to_path_buf(),
        source: Some(source),
    })
}

/// What a checklist request is asked with: the repository's checklist file, the branch it is compared with and the
/// names of the pass.
struct Ask<'a> {
    /// The checklist file, a path in the repository.
    checklist: &'a RepoPath,
    /// The base branch of the round: the diff is taken from its merge base with the head.
    base: &'a agent_core::ids::BranchName,
    /// The title of the request, which is also its first line.
    title: &'a str,
    /// The items of the round, as the log names them.
    items: &'a str,
    /// The stage of the round, as the log names it.
    stage: &'a str,
}

impl Owner {
    /// The words of a report to the lead: the worker's summary as it is, or, for a request of a checklist this daemon made,
    /// the checklist report that tells the lead what to do.
    pub(in crate::daemon::owner) fn report_words(&self, pending: &Pending) -> Result<String, NoticeRenderError> {
        let Some((_, title)) = self.checklists_asked.get(&pending.request) else {
            return Ok(pending.summary.clone());
        };
        Ok(self.parts.team_texts.render(
            TeamPrompt::ReviewChecklistReport,
            &Variables::new()
                .with("title", title.as_str())?
                .with("report", pending.summary.as_str())?,
        )?)
    }

    /// Ends the checklist of a request whose answer went to the lead: the report is logged with its outcome, and the
    /// request is forgotten, so that a later look does not log it again.
    pub(in crate::daemon::owner) fn checklist_answered(&mut self, pending: &Pending, settlement: &Settlement) {
        if self.checklists_asked.remove(&pending.request).is_none() {
            return;
        }
        let outcome = match settlement {
            Settlement::Report => Outcome::Reported,
            _ => Outcome::Failed,
        };
        log_not_reported(&pending.requester_task, Some(pending.request), outcome, None);
    }

    /// Asks a worker for the checklist of the round's pass `stage` (`first round` or `fix pass N`), or reads the request
    /// already made for it, before the round goes to its review.
    ///
    /// `Ok(None)` lets the round go on; `Ok(Some(Held::Checklist))` holds it until the report comes or the wait is over.
    /// The checklist never replaces the review or the checks before it.
    ///
    /// # Errors
    /// [`PublishError`] when the bus cannot list the requests, or a text or path cannot be made.
    pub(super) async fn checklist_before_review(
        &mut self,
        site: Site<'_>,
        reviewing: &Reviewing<'_>,
        stage: &str,
        now: Timestamp,
    ) -> Result<Option<Held>, PublishError> {
        let lead = site.lead;
        let config = &self.parts.settings.config;
        let Some(repo) = config.repo(&lead.repo) else {
            return Ok(None);
        };
        let Some(checklist) = repo.worker_checklist.clone() else {
            return Ok(None);
        };
        let base = repo.base_branch.clone();
        let limit = config.workers().checklist_minutes();
        if config.worker_agents().is_empty() {
            return Ok(None);
        }
        let items = reviewing
            .items
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let title = checklist_title(&items, stage);
        let entries = self
            .parts
            .bus
            .helper_list(true)
            .await
            .map_err(|source| PublishError::Bus {
                task: lead.task.clone(),
                source,
            })?;
        let found = newest_checklist(&entries, &lead.task, &title);
        let status = match found {
            None => ChecklistState::NotAsked,
            Some(entry) if finished(entry.status).is_some() => ChecklistState::Ended,
            Some(entry) => ChecklistState::Out {
                waited_minutes: self
                    .checklists_asked
                    .get(&entry.id)
                    .and_then(|(asked, _)| minutes_since(now, *asked)),
            },
        };
        match checklist_step(status, limit) {
            ChecklistStep::Publish => {
                if let Some(entry) = found {
                    self.end_checklist(&lead.task, entry);
                }
                Ok(None)
            }
            ChecklistStep::Wait => Ok(Some(Held::Checklist)),
            ChecklistStep::Ask => {
                let ask = Ask {
                    checklist: &checklist,
                    base: &base,
                    title: &title,
                    items: &items,
                    stage,
                };
                Box::pin(self.ask_checklist(site, reviewing, &ask, now)).await
            }
        }
    }

    /// Ends the checklist of a request the round goes on without. A finished report is logged when its answer goes to the
    /// lead; a failure and a wait that ran out are logged here, once, and the request is forgotten.
    fn end_checklist(&mut self, task: &TaskId, entry: &HelperEntry) {
        if !self.checklists_asked.contains_key(&entry.id) {
            return;
        }
        match finished(entry.status) {
            Some(Outcome::Reported) => {}
            Some(outcome) => {
                self.checklists_asked.remove(&entry.id);
                log_not_reported(task, Some(entry.id), outcome, None);
            }
            None => {
                self.checklists_asked.remove(&entry.id);
                log_not_reported(task, Some(entry.id), Outcome::TimedOut, None);
            }
        }
    }

    /// Makes the request of the checklist and records it, or ends the checklist when it cannot be asked.
    async fn ask_checklist(
        &mut self,
        site: Site<'_>,
        reviewing: &Reviewing<'_>,
        ask: &Ask<'_>,
        now: Timestamp,
    ) -> Result<Option<Held>, PublishError> {
        let lead = site.lead;
        let worktree_path = self.parts.store.home().worktree_dir(&lead.repo, &lead.task);
        if !worktree_path.join(ask.checklist.as_str()).is_file() {
            log_not_reported(
                &lead.task,
                None,
                Outcome::NotAsked,
                Some("the checklist file is missing in the worktree"),
            );
            return Ok(None);
        }
        let text = self.parts.team_texts.render(
            TeamPrompt::ReviewChecklistRequest,
            &Variables::new()
                .with("title", ask.title)?
                .with("checklist", ask.checklist.as_str())?
                .with("base", ask.base.as_str())?
                .with("head", reviewing.ready.tip.as_str())?,
        )?;
        let directory = self.parts.engine.agent_binary_dir();
        let dispatcher_path = directory.as_path().join("agent");
        let dispatcher_text = dispatcher_path.to_str().ok_or_else(|| PublishError::Path {
            path: dispatcher_path.clone(),
            source: None,
        })?;
        let dispatcher = Program::from_str(dispatcher_text).map_err(|source| PublishError::Path {
            path: dispatcher_path.clone(),
            source: Some(source),
        })?;
        let request = TriageRequest {
            git: reviewing.ready.git.clone(),
            bus: self.parts.bus.clone(),
            workers: self.parts.settings.config.worker_agents().to_vec(),
            team: site.team.clone(),
            requester: lead.agent.clone(),
            task: lead.task.clone(),
            repo: lead.repo.clone(),
            worktree: absolute_of(&worktree_path)?,
            dispatcher,
            text,
        };
        match ask_triage(request).await {
            Ok(request_id) => {
                self.checklists_asked.insert(request_id, (now, ask.title.to_owned()));
                tracing::info!(
                    event = LogEvent::ReviewChecklistAsked.as_str(),
                    task = %lead.task,
                    request = %request_id,
                    items = %ask.items,
                    stage = %ask.stage,
                    "a worker checks the round's diff against the checklist before the review"
                );
                Ok(Some(Held::Checklist))
            }
            Err(refusal) => {
                let error = error_chain(&refusal);
                log_not_reported(&lead.task, None, Outcome::NotAsked, Some(error.as_str()));
                Ok(None)
            }
        }
    }
}

#[cfg(test)]
mod tests;
