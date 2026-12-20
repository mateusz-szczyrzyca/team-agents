//! Asks a pool worker to check a round's diff against the repository's checklist before the round goes to its review, and
//! holds the round for the report up to `[workers] checklist_minutes`. The report reaches the lead as the answer to the
//! request, worded by `words_of`; what to do next is decided by `agent_core::decide::checklist`.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::str::FromStr;

use crate::daemon::team::NoticeRenderError;
use agent_core::config::{AbsolutePath, Program};
use agent_core::decide::checklist::{ChecklistState, ChecklistStep, checklist_step, checklist_title};
use agent_core::decide::round::Stage;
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

/// In-memory bookkeeping of the checklists this daemon asked or ended as `not_asked`; empty after a restart.
#[derive(Debug, Default)]
pub(in crate::daemon::owner) struct State {
    /// Requests this daemon made for passes of rounds, with when each was asked and its title.
    asked: HashMap<RequestId, (Timestamp, String)>,
    /// Passes (`(task, title)`) whose checklist already ended as `not_asked`, so later looks do not retry or log again.
    not_asked: HashSet<(TaskId, String)>,
}

/// How a checklist ended, as the log names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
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
    const fn as_str(self) -> &'static str {
        match self {
            Self::Reported => "reported",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::NotAsked => "not_asked",
        }
    }
}

/// Whole minutes waited from `asked` to `now`; `0` when the clock went back, so a backwards jump does not skip the wait.
fn waited_minutes(now: Timestamp, asked: Timestamp) -> u64 {
    let delta = now.as_utc() - asked.as_utc();
    if delta.is_negative() {
        return 0;
    }
    delta.unsigned_abs().as_secs() / 60
}

/// The pass label of `stage` used in the checklist title and `review_checklist_asked` log field.
fn stage_label(stage: Stage) -> Cow<'static, str> {
    match stage {
        Stage::First => Cow::Borrowed("first round"),
        Stage::Fixing { pass, .. } => Cow::Owned(format!("fix pass {pass}")),
    }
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

/// Writes `review_checklist_ended` for a round whose checklist finished, timed out or was not asked: `request` is
/// named when one was made.
fn log_ended(task: &TaskId, request: Option<RequestId>, outcome: Outcome, error: Option<&str>) {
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
        let Some((_, title)) = self.checklists.asked.get(&pending.request) else {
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
        if self.checklists.asked.remove(&pending.request).is_none() {
            return;
        }
        let outcome = match settlement {
            Settlement::Report => Outcome::Reported,
            Settlement::Brought { .. }
            | Settlement::Conflict { .. }
            | Settlement::Again { .. }
            | Settlement::Returned { .. }
            | Settlement::ReturnedAfterTries { .. } => Outcome::Failed,
        };
        log_ended(&pending.requester_task, Some(pending.request), outcome, None);
    }

    /// Asks a worker for the checklist of the round's pass `stage` (`Stage::First` or `Stage::Fixing`), or reads the
    /// request already made for it, before the round goes to its review.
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
        stage: &Stage,
        now: Timestamp,
    ) -> Result<Option<Held>, PublishError> {
        let lead = site.lead;
        // The bounds belong to the repository the lead publishes on: its rules file holds its own wait.
        let config = self.parts.settings.config_for(&lead.repo);
        let Some(repo) = config.repo(&lead.repo).cloned() else {
            return Ok(None);
        };
        let Some(checklist) = repo.worker_checklist.clone() else {
            return Ok(None);
        };
        let base = repo.base_branch.clone();
        let limit = config.workers().checklist_minutes();
        if self.parts.settings.config.worker_agents().is_empty() {
            return Ok(None);
        }
        let items = reviewing
            .items
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let stage_name = stage_label(*stage);
        let title = checklist_title(&items, &stage_name);
        let pass_key = (lead.task.clone(), title.clone());
        if self.checklists.not_asked.contains(&pass_key) {
            return Ok(None);
        }
        let worktree_path = self.parts.store.home().worktree_dir(&lead.repo, &lead.task);
        let checklist_path = worktree_path.join(checklist.as_str());
        let file_missing = match tokio::fs::metadata(&checklist_path).await {
            Ok(meta) if meta.is_file() => None,
            Ok(_) => Some("the checklist path in the worktree is not a regular file".to_owned()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Some("the checklist file is missing in the worktree".to_owned())
            }
            Err(err) => Some(format!("cannot read checklist metadata: {err}")),
        };
        if let Some(reason) = file_missing {
            self.checklists.not_asked.insert(pass_key);
            log_ended(&lead.task, None, Outcome::NotAsked, Some(&reason));
            return Ok(None);
        }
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
                    .checklists
                    .asked
                    .get(&entry.id)
                    .map(|(asked, _)| waited_minutes(now, *asked)),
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
                    stage: &stage_name,
                };
                Box::pin(self.ask_checklist(site, reviewing, &worktree_path, &ask, now)).await
            }
        }
    }

    /// Ends the checklist of a request the round goes on without. A finished report is logged when its answer goes to the
    /// lead; a failure and a wait that ran out are logged here, once, and the request is forgotten.
    fn end_checklist(&mut self, task: &TaskId, entry: &HelperEntry) {
        if !self.checklists.asked.contains_key(&entry.id) {
            return;
        }
        match finished(entry.status) {
            Some(Outcome::Reported) => {}
            Some(outcome) => {
                self.checklists.asked.remove(&entry.id);
                log_ended(task, Some(entry.id), outcome, None);
            }
            None => {
                self.checklists.asked.remove(&entry.id);
                log_ended(task, Some(entry.id), Outcome::TimedOut, None);
            }
        }
    }

    /// Makes the request of the checklist and records it, or ends the checklist when it cannot be asked.
    async fn ask_checklist(
        &mut self,
        site: Site<'_>,
        reviewing: &Reviewing<'_>,
        worktree_path: &Path,
        ask: &Ask<'_>,
        now: Timestamp,
    ) -> Result<Option<Held>, PublishError> {
        let lead = site.lead;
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
            worktree: absolute_of(worktree_path)?,
            dispatcher,
            text,
        };
        match ask_triage(request).await {
            Ok(request_id) => {
                self.checklists.asked.insert(request_id, (now, ask.title.to_owned()));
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
                self.checklists
                    .not_asked
                    .insert((lead.task.clone(), ask.title.to_owned()));
                log_ended(&lead.task, None, Outcome::NotAsked, Some(error.as_str()));
                Ok(None)
            }
        }
    }
}

#[cfg(test)]
mod tests;
