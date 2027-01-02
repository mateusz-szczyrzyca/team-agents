//! Post-merge produced task list questions: check at merge commit, ask lead, settle answer, hold team open, recover.

use std::collections::HashSet;
use std::num::NonZeroU32;

use agent_core::decide::produced_list::{ProducedListAnswer as Ans, produced_list_answer};
use agent_core::ids::{AgentName, BranchName, ItemId, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::protocol::{AgentList, Failure, FailureKind, Reply, RunRequest};
use agent_core::questions::{Entry, QuestionsFile, Verdict};
use agent_core::repo_path::RepoPath;
use agent_core::state::{
    BrokenProducedListState as Broken, CommitId, MergeReceipt, PrNumber, ProducedListOutcome as Outcome,
    ProducedListQuestion, ProducedListQuestionState as Valid, ProducedListStart, Question, Timestamp,
};
use agent_core::status::TaskStatus;
use agent_core::task_list::{ProducedList, TaskList, check_like_run};
use agent_runtime::git::{CommitIdentity, GitError, Revision};
use agent_runtime::process::error_chain;
use tokio::sync::oneshot;

use super::follow_up::CoordinatorChoice;
use super::{Lead, Owner, OwnerError};
use crate::daemon::owner::{Asked, QuestionOrigin, start::next_number};
use crate::daemon::questions::{self, Judgement};

/// Option text shared by valid and broken produced-list questions.
const DISMISS_OPTION: &str = "b) Do not start it; the list stays in the repository.";

/// In-flight starts for approved produced task lists.
#[derive(Debug, Default)]
pub(in crate::daemon::owner) struct ProducedListStarts {
    /// The answers the owner awaits of new teams started from approved produced task lists.
    pub(in crate::daemon::owner) answers: tokio::task::JoinSet<ProducedListStartCompletion>,
    /// Produced task list starts currently in flight, by producing team, item and pull request.
    pub(in crate::daemon::owner) pending: HashSet<(TeamId, ItemId, PrNumber)>,
}

/// Why [`Owner::resolve_produced_start_commit`] could not pick a start commit.
#[derive(Debug, thiserror::Error)]
enum ResolveStartCommitError {
    /// Inspecting the `origin` remote failed for a reason other than a missing `origin`.
    #[error("cannot inspect origin remote")]
    OriginUrl(#[source] GitError),
    /// Fetching the base branch from `origin` failed.
    #[error("cannot fetch base {0}")]
    Fetch(BranchName, #[source] GitError),
    /// Resolving `origin/<base>` failed.
    #[error("cannot resolve origin/{0}")]
    RevParse(BranchName, #[source] GitError),
    /// Comparing the merge commit against `origin/<base>` failed.
    #[error("cannot compare merge commit {0} against origin/{1}")]
    IsAncestor(CommitId, BranchName, #[source] GitError),
}

/// Identifies the produced-list question whose approved start is running.
#[derive(Debug, Clone)]
pub(in crate::daemon::owner) struct ProducedStartOrigin {
    /// Producing team's lead task (owns the sidecar and questions file).
    pub(in crate::daemon::owner) task: TaskId,
    /// Producing team.
    pub(in crate::daemon::owner) team: TeamId,
    /// Producing item.
    pub(in crate::daemon::owner) item: ItemId,
    /// Merged pull request.
    pub(in crate::daemon::owner) pr: PrNumber,
    /// Merge commit (part of the sidecar key).
    pub(in crate::daemon::owner) commit: Option<CommitId>,
}

/// Outcome of starting a new team for an approved produced task list.
#[derive(Debug)]
pub(in crate::daemon::owner) struct ProducedListStartCompletion {
    /// Producing question this start belongs to.
    origin: ProducedStartOrigin,
    /// Reply from [`Owner::run_request_at`], or a local refusal before the request ran.
    answer: Result<Result<Reply, Failure>, oneshot::error::RecvError>,
}

/// Whether `o` is waiting for the human's answer.
fn is_waiting(o: &Outcome) -> bool {
    match o {
        Outcome::Valid { state, .. } => *state == Valid::Waiting,
        Outcome::Broken { state, .. } => *state == Broken::Waiting,
    }
}

/// Whether `o` is deferred until the lead can take it.
fn is_deferred(o: &Outcome) -> bool {
    match o {
        Outcome::Valid { state, .. } => *state == Valid::Deferred,
        Outcome::Broken { state, .. } => *state == Broken::Deferred,
    }
}

/// Whether `q` is still unresolved (deferred, waiting, or approved to start without a settled team).
fn is_unresolved(q: &ProducedListQuestion) -> bool {
    match &q.outcome {
        Outcome::Valid { state, .. } => match state {
            Valid::Deferred | Valid::Waiting => true,
            Valid::Start { .. } => !matches!(q.start, ProducedListStart::Started { .. }),
            Valid::Dismissed => false,
        },
        Outcome::Broken { state, .. } => matches!(state, Broken::Deferred | Broken::Waiting),
    }
}

/// Builds a deferred broken outcome with `error`.
fn broken(error: String) -> Outcome {
    Outcome::Broken {
        error,
        state: Broken::Deferred,
    }
}

/// Formats the short description, features, and item titles of a validated produced task list.
fn format_valid_details(text: &str) -> String {
    let list = match TaskList::parse(text) {
        Ok(list) => list,
        Err(error) => {
            tracing::warn!(event = LogEvent::QuestionsFileInvalid.as_str(), %error, "cannot parse produced list for display");
            return "Produced task list.".to_owned();
        }
    };
    let mut lines = Vec::new();
    let desc = list.display_short_desc();
    if !desc.is_empty() {
        lines.push(desc);
    }
    if !list.features().is_empty() && !lines.is_empty() {
        lines.push(String::new());
    }
    for f in list.features() {
        lines.push(format!("{}. {}", f.number, f.title));
        lines.extend(f.items.iter().map(|i| format!("  - {} {}", i.id, i.title)));
    }
    lines.join("\n")
}

/// Applies `answer` to a waiting `outcome`, returning `true` when the state changed.
fn apply_answer(outcome: &mut Outcome, answer: Ans) -> bool {
    match outcome {
        Outcome::Valid { recommended, state, .. } if *state == Valid::Waiting => {
            *state = match answer {
                Ans::Recommended => Valid::Start {
                    agents: recommended.clone(),
                },
                Ans::Run(agents) => Valid::Start { agents },
                Ans::Dismiss => Valid::Dismissed,
            };
            true
        }
        Outcome::Broken { state, .. } if *state == Broken::Waiting && answer == Ans::Dismiss => {
            *state = Broken::Dismissed;
            true
        }
        Outcome::Valid { .. } | Outcome::Broken { .. } => false,
    }
}

impl Owner {
    /// The produced-list question `number` of `task` that waits for the human's answer.
    fn waiting_produced_list(&self, task: &TaskId, number: NonZeroU32) -> Option<&ProducedListQuestion> {
        let qs = self.watch.produced_list_questions.get(task)?;
        qs.iter().find(|q| q.number == number && is_waiting(&q.outcome))
    }

    /// Whether question `number` of `task` is a produced-list question waiting for the human's answer.
    pub(in crate::daemon::owner) fn produced_list_question_waits(&self, task: &TaskId, number: NonZeroU32) -> bool {
        self.waiting_produced_list(task, number).is_some()
    }

    /// Whether `team` must stay open for an open produced-list question (deferred, waiting, or starting).
    pub(in crate::daemon::owner) fn produced_list_question_open(&self, team: &TeamId) -> bool {
        let open = |q: &ProducedListQuestion| q.team == *team && is_unresolved(q);
        let pending = &self.watch.produced_list_starts.pending;
        self.watch.produced_list_questions.values().flatten().any(open) || pending.iter().any(|(t, _, _)| t == team)
    }

    /// Finds the produced-list question matching `origin` in memory.
    fn find_produced_question(&self, origin: &ProducedStartOrigin) -> Option<ProducedListQuestion> {
        self.produced_list_of(&origin.task)
            .into_iter()
            .find(|e| e.team == origin.team && e.item == origin.item && e.pr == origin.pr && e.commit == origin.commit)
    }

    /// Durably records `started` as `reserved_team` on the produced-list question identified by `origin` before
    /// `state.json` is saved, so restart recovery correlates the exact team across a crash.
    pub(in crate::daemon::owner) async fn reserve_produced_list_team(
        &mut self,
        origin: Option<&ProducedStartOrigin>,
        started: &TeamId,
    ) -> Result<(), Failure> {
        let Some(origin) = origin else {
            return Ok(());
        };
        if let Some(mut question) = self.find_produced_question(origin) {
            question.start = ProducedListStart::Reserved { team: started.clone() };
            if let Err(error) = self.replace_produced_list(&origin.task, question).await {
                tracing::error!(
                    event = LogEvent::StateSaveFailed.as_str(),
                    team = %started,
                    error = %error_chain(&error),
                    "the produced-list correlation cannot be saved: the team is not started"
                );
                return Err(Failure {
                    kind: FailureKind::Internal,
                    message: format!(
                        "cannot save the produced-list start correlation: {}",
                        error_chain(&error)
                    ),
                });
            }
        }
        Ok(())
    }

    /// Reads and validates `p` at `commit`, returning the validated list text or a human-readable error.
    async fn read_produced_at_commit(
        &self,
        lead: &Lead,
        commit: &CommitId,
        p: &ProducedList,
    ) -> Result<String, String> {
        let path = p.as_str();
        let Some(source) = self.checkout_of_repo(&lead.repo).await else {
            return Err(format!("cannot read `{path}` at {commit}: no repository checkout"));
        };
        if !self.ensure_commit_available(lead, commit).await {
            return Err(format!("cannot fetch merge commit {commit} to read `{path}`"));
        }
        let id = CommitIdentity::for_agent(self.parts.settings.config.git(), &lead.agent);
        let git = self.git_for_checkout(&source, id);
        let content = git
            .file_at(&Revision::Commit(commit.clone()), p.path())
            .await
            .map_err(|e| format!("cannot read `{path}` at {commit}: {}", error_chain(&e)))?
            .ok_or_else(|| format!("produced task list `{path}` is missing at merge commit {commit}"))?;
        check_like_run(&content)
            .map_err(|e| format!("`agent run` refuses `{path}` at {commit}:\n{}", error_chain(&e)))?;
        Ok(content)
    }

    /// Records produced-list questions for merged `items` of `pr` and asks the first deferred one if the lead can take it.
    pub(super) async fn record_produced_list_questions(
        &mut self,
        team: &TeamId,
        pr: PrNumber,
        items: &[ItemId],
        receipt: Option<&MergeReceipt>,
    ) -> Result<(), OwnerError> {
        let Some(found) = self.parts.state.team(team) else {
            return Ok(());
        };
        let declared: Vec<_> = items
            .iter()
            .filter_map(|&id| match found.task_list().list().produced(id) {
                Ok(None) => None,
                Ok(Some(p)) => Some((id, Ok(p))),
                Err(e) => Some((id, Err(format!("invalid Produces: line: {e}")))),
            })
            .collect();
        if declared.is_empty() {
            return Ok(());
        }
        let rec = super::follow_up::team_roster_agents(found);
        let commit = receipt.and_then(|r| r.commit.clone());
        let lead = self.lead_of(team)?;
        let mut qs = self.produced_list_of(&lead.task);
        let mut changed = false;
        for (item, entry) in declared {
            if qs.iter().any(|e| e.item == item && e.pr == pr && e.commit == commit) {
                continue;
            }
            let (path, outcome) = match (entry, commit.as_ref()) {
                (Err(e), _) => (None, broken(e)),
                (Ok(p), None) => (
                    Some(p.path().clone()),
                    broken("merge receipt did not report a merge commit; list could not be read".into()),
                ),
                (Ok(p), Some(c)) => {
                    let outcome = match self.read_produced_at_commit(&lead, c, &p).await {
                        Ok(text) => match &rec {
                            Ok(a) => Outcome::Valid {
                                text,
                                recommended: a.clone(),
                                state: Valid::Deferred,
                            },
                            Err(e) => broken(format!("cannot build recommended agents: {e}")),
                        },
                        Err(e) => broken(e),
                    };
                    (Some(p.path().clone()), outcome)
                }
            };
            qs.push(ProducedListQuestion {
                number: NonZeroU32::MIN,
                team: team.clone(),
                item,
                pr,
                commit: commit.clone(),
                path,
                outcome,
                start: ProducedListStart::Idle,
                refusal: None,
            });
            changed = true;
        }
        if changed {
            self.put_produced_list(&lead.task, qs).await?;
        }
        self.ask_deferred_produced_list(&lead.task).await
    }

    /// Renders `q` through `TeamPrompt::NoticeProducedListQuestion`.
    fn render_produced_list_question(&self, task: &TaskId, q: &ProducedListQuestion) -> Result<String, OwnerError> {
        let (details, options, rec) = match &q.outcome {
            Outcome::Valid { text, recommended, .. } => {
                let agents: Vec<_> = recommended.as_slice().iter().map(AgentName::as_str).collect();
                let agents = agents.join(" ");
                let opts = format!(
                    "a) Start it with the recommended agents ({agents}).\nrun: <agent> ... — Start it with these agents instead.\n{DISMISS_OPTION}"
                );
                let rec = format!("a) — start the produced task list with the recommended agents ({agents}).");
                let list_details = format_valid_details(text);
                let details = match &q.refusal {
                    Some(refusal) => format!("The previous start was refused:\n\n{refusal}\n\n{list_details}"),
                    None => list_details,
                };
                (details, opts, rec)
            }
            Outcome::Broken { error, .. } => (
                format!("The produced task list could not be checked or failed its check:\n\n{error}"),
                DISMISS_OPTION.to_owned(),
                "b) — the produced task list could not be verified at the merge commit.".to_owned(),
            ),
        };
        let values = Variables::new()
            .with("task", task.as_str())?
            .with("item", q.item.to_string())?
            .with("pr", q.pr.to_string())?
            .with("team", q.team.as_str())?
            .with("path", q.path.as_ref().map_or("(invalid Produces:)", RepoPath::as_str))?
            .with("details", details)?
            .with("options", options)?
            .with("recommended", rec)?;
        let rendered = self
            .parts
            .team_texts
            .render(TeamPrompt::NoticeProducedListQuestion, &values)?;
        Ok(rendered)
    }

    /// Asks the first deferred produced-list question of `task` when the lead is at rest and has no other question open.
    pub(in crate::daemon::owner) async fn ask_deferred_produced_list(
        &mut self,
        task: &TaskId,
    ) -> Result<(), OwnerError> {
        let map = &self.watch.produced_list_questions;
        let next = map
            .get(task)
            .filter(|l| !l.iter().any(|q| is_waiting(&q.outcome)))
            .and_then(|l| l.iter().find(|q| is_deferred(&q.outcome)).cloned());
        let Some(mut q) = next else {
            return Ok(());
        };
        let st = self.parts.state.find_task(task).map(|f| f.member.status());
        if !matches!(st, Some(TaskStatus::Running | TaskStatus::Waiting | TaskStatus::Queued))
            || self.open_acceptance_question(task).is_some()
            || self.lead_is_busy(task)
        {
            return Ok(());
        }
        let now = Timestamp::now(&self.parts.clock)?;
        let number =
            next_number(&self.member_mut(task)?.1).ok_or_else(|| OwnerError::QuestionNumbers { task: task.clone() })?;
        let text = self.render_produced_list_question(task, &q)?;
        self.write_question_rendered(task, &text, number, now).await?;
        q.number = number;
        match &mut q.outcome {
            Outcome::Valid { state, .. } => *state = Valid::Waiting,
            Outcome::Broken { state, .. } => *state = Broken::Waiting,
        }
        self.replace_produced_list(task, q.clone()).await?;
        let located = self.locate(task)?;
        let mut events = Vec::new();
        let asked = self
            .ask(task, &located, now, &mut events, QuestionOrigin::Harness)
            .await?;
        let (status, notice) = match asked {
            Asked::Recorded(_) => (TaskStatus::Questions, None),
            Asked::Unusable { notice, .. } => {
                let mut rem = self.produced_list_of(task);
                rem.retain(|e| !(e.item == q.item && e.pr == q.pr && e.commit == q.commit));
                self.put_produced_list(task, rem).await?;
                (TaskStatus::Failed, Some(notice))
            }
        };
        let current = self.member_mut(task)?.1.status();
        if current == TaskStatus::Queued {
            self.move_to(task, &q.team, TaskStatus::Running, &mut events)?;
        }
        self.move_to(task, &q.team, status, &mut events)?;
        self.commit(task, &located, now, events, notice).await
    }

    /// Asks deferred produced-list questions of every lead of `team` that can take one now.
    pub(in crate::daemon::owner) async fn ask_deferred_produced_list_for_team(
        &mut self,
        team: &TeamId,
    ) -> Result<(), OwnerError> {
        let mut tasks = Vec::new();
        for (t, qs) in &self.watch.produced_list_questions {
            if qs.iter().any(|q| q.team == *team) {
                tasks.push(t.clone());
            }
        }
        for task in tasks {
            self.ask_deferred_produced_list(&task).await?;
        }
        Ok(())
    }

    /// Applies the human's answer `file` to produced-list question `number` of `task`.
    pub(in crate::daemon::owner) async fn settle_produced_list_answer(
        &mut self,
        task: &TaskId,
        number: NonZeroU32,
        file: &QuestionsFile,
    ) -> Result<(), OwnerError> {
        let Some(mut question) = self.waiting_produced_list(task, number).cloned() else {
            return Ok(());
        };
        let answer = match file.entries().first().and_then(Entry::verdict) {
            Some(Verdict::Own(own)) => produced_list_answer(own.as_str()),
            Some(Verdict::Accept) | None => None,
        };
        if let Some(answer) = answer
            && apply_answer(&mut question.outcome, answer)
        {
            question.refusal = None;
            self.replace_produced_list(task, question.clone()).await?;
            if let Outcome::Valid {
                text,
                state: Valid::Start { agents },
                ..
            } = &question.outcome
            {
                return Box::pin(self.start_produced_list(task, &question, text.clone(), agents.clone())).await;
            }
            return self.ask_deferred_produced_list(task).await;
        }
        Ok(())
    }

    /// Fetches the repository's base branch and picks a start commit at or after `merge_commit`.
    async fn resolve_produced_start_commit(
        &self,
        request: &RunRequest,
        merge_commit: Option<&CommitId>,
    ) -> Result<Option<CommitId>, ResolveStartCommitError> {
        let cfg = self.parts.settings.config_for(&request.repo);
        let Some(base) = cfg.repo(&request.repo).map(|r| r.base_branch.clone()) else {
            return Ok(merge_commit.cloned());
        };
        let Some(agent) = request.agents.as_slice().first() else {
            return Ok(merge_commit.cloned());
        };
        let id = CommitIdentity::for_agent(self.parts.settings.config.git(), agent);
        let git = self.git_for_checkout(&request.checkout, id);
        match git.origin_url().await {
            Ok(_) => {}
            Err(GitError::Failed { .. }) => {
                tracing::debug!("no origin remote when starting produced list; using merge commit");
                return Ok(merge_commit.cloned());
            }
            Err(source) => return Err(ResolveStartCommitError::OriginUrl(source)),
        }
        git.fetch(&base)
            .await
            .map_err(|source| ResolveStartCommitError::Fetch(base.clone(), source))?;
        let origin_tip = git
            .rev_parse(&Revision::RemoteBranch(base.clone()))
            .await
            .map_err(|source| ResolveStartCommitError::RevParse(base.clone(), source))?;
        let Some(commit) = merge_commit else {
            return Ok(Some(origin_tip));
        };
        match git
            .is_ancestor(&Revision::Commit(commit.clone()), &Revision::Commit(origin_tip.clone()))
            .await
        {
            Ok(true) => Ok(Some(origin_tip)),
            Ok(false) => Ok(Some(commit.clone())),
            Err(source) => Err(ResolveStartCommitError::IsAncestor(commit.clone(), base, source)),
        }
    }

    /// Starts the approved produced task list of `question` as a new team (not a follow-up).
    async fn start_produced_list(
        &mut self,
        task: &TaskId,
        question: &ProducedListQuestion,
        text: String,
        agents: AgentList,
    ) -> Result<(), OwnerError> {
        let key = (question.team.clone(), question.item, question.pr);
        if !self.watch.produced_list_starts.pending.insert(key.clone()) {
            return Ok(());
        }
        let path_name = question.path.as_ref().map_or("produced task list", RepoPath::as_str);
        let prepared = match self
            .team_run_request(&question.team, path_name, text, agents, CoordinatorChoice::ListOrFirst)
            .await
        {
            Ok(req) => self
                .resolve_produced_start_commit(&req, question.commit.as_ref())
                .await
                .map(|start| (req, start))
                .map_err(|error| error_chain(&error)),
            Err(refusal) => Err(refusal.to_string()),
        };
        let origin = ProducedStartOrigin {
            task: task.clone(),
            team: question.team.clone(),
            item: question.item,
            pr: question.pr,
            commit: question.commit.clone(),
        };
        let (reply, answer) = oneshot::channel();
        match prepared {
            Ok((request, start)) => {
                if let Err(error) = self.run_request_at(request, reply, start, Some(origin.clone())).await {
                    self.watch.produced_list_starts.pending.remove(&key);
                    return Err(error);
                }
            }
            Err(message) => super::super::deliver_answer(
                reply,
                Err(Failure {
                    kind: FailureKind::Refused,
                    message,
                }),
            ),
        }
        self.watch.produced_list_starts.answers.spawn(async move {
            ProducedListStartCompletion {
                origin,
                answer: answer.await,
            }
        });
        Ok(())
    }

    /// Settles the start of a produced task list team when its answer arrives: on refusal, re-asks the question with
    /// the refusal's text and the same verdicts; otherwise asks any next deferred question and looks at the team.
    ///
    /// # Errors
    /// [`OwnerError`] when the sidecar cannot be written or the re-asked question cannot be written.
    pub(in crate::daemon::owner) async fn produced_list_answer_done(
        &mut self,
        joined: Result<(tokio::task::Id, ProducedListStartCompletion), tokio::task::JoinError>,
    ) -> Result<(), OwnerError> {
        let (_, found) = joined.map_err(OwnerError::StageAnswer)?;
        let origin = found.origin;
        let pending = &mut self.watch.produced_list_starts.pending;
        pending.remove(&(origin.team.clone(), origin.item, origin.pr));
        let refusal = match found.answer {
            Ok(Ok(Reply::Started { team, .. })) => {
                if let Some(mut question) = self.find_produced_question(&origin) {
                    question.start = ProducedListStart::Started { team };
                    self.replace_produced_list(&origin.task, question).await?;
                }
                self.ask_deferred_produced_list(&origin.task).await?;
                self.look_at(&origin.team);
                return Ok(());
            }
            Ok(Ok(other)) => format!("the produced task list team was not started: the daemon replied {other:?}"),
            Ok(Err(failure)) => failure.message,
            Err(error) => format!(
                "the answer of starting the produced task list was lost: {}",
                error_chain(&error)
            ),
        };
        if let Some(mut question) = self.find_produced_question(&origin)
            && let Outcome::Valid { state, .. } = &mut question.outcome
            && matches!(state, Valid::Start { .. })
        {
            question.number = NonZeroU32::MIN;
            question.start = ProducedListStart::Idle;
            question.refusal = Some(refusal);
            *state = Valid::Deferred;
            self.replace_produced_list(&origin.task, question).await?;
            self.ask_deferred_produced_list(&origin.task).await?;
        }
        self.look_at(&origin.team);
        Ok(())
    }

    /// Clones the in-memory produced-list questions of `task`.
    fn produced_list_of(&self, task: &TaskId) -> Vec<ProducedListQuestion> {
        let map = &self.watch.produced_list_questions;
        map.get(task).cloned().unwrap_or_default()
    }

    /// Replaces the question matching `q`'s `(item, pr, commit)` in the sidecar of `task`.
    async fn replace_produced_list(&mut self, task: &TaskId, q: ProducedListQuestion) -> Result<(), OwnerError> {
        let mut qs = self.produced_list_of(task);
        for e in &mut qs {
            if e.item == q.item && e.pr == q.pr && e.commit == q.commit {
                *e = q.clone();
            }
        }
        self.put_produced_list(task, qs).await
    }

    /// Writes `qs` as `produced-lists.json` of `task` and keeps them in memory; an empty list removes it.
    async fn put_produced_list(&mut self, task: &TaskId, qs: Vec<ProducedListQuestion>) -> Result<(), OwnerError> {
        self.parts.store.save_produced_list_questions(task, &qs).await?;
        if qs.is_empty() {
            self.watch.produced_list_questions.remove(task);
        } else {
            self.watch.produced_list_questions.insert(task.clone(), qs);
        }
        Ok(())
    }

    /// Recovers produced-list questions from `produced-lists.json` after a daemon restart.
    pub(in crate::daemon::owner) async fn recover_produced_list_questions(&mut self) -> Result<(), OwnerError> {
        let mut tasks = Vec::new();
        for t in self.parts.state.teams() {
            tasks.extend(t.crew().roster().into_iter().map(|(_, m)| m.task().clone()));
        }
        for task in tasks {
            let qs = self.parts.store.load_produced_list_questions(&task).await?;
            if qs.is_empty() {
                continue;
            }
            self.watch.produced_list_questions.insert(task.clone(), qs.clone());
            for mut q in qs.iter().filter(|q| is_waiting(&q.outcome)).cloned() {
                let open = self
                    .parts
                    .state
                    .find_task(&task)
                    .and_then(|f| f.member.questions().iter().find(|a| a.number() == q.number))
                    .map(Question::is_open);
                match open {
                    None => {
                        q.number = NonZeroU32::MIN;
                        match &mut q.outcome {
                            Outcome::Valid { state, .. } => *state = Valid::Deferred,
                            Outcome::Broken { state, .. } => *state = Broken::Deferred,
                        }
                        self.replace_produced_list(&task, q).await?;
                    }
                    Some(true) => {}
                    Some(false) => {
                        let path = self.parts.store.home().questions_file(&task, q.number);
                        match questions::read(&path).await {
                            Ok(l) if matches!(questions::judge(&l.file), Judgement::Answered) => {
                                self.settle_produced_list_answer(&task, q.number, &l.file).await?;
                            }
                            Ok(_) => {}
                            Err(e) => {
                                tracing::warn!(event = LogEvent::QuestionsFileInvalid.as_str(), %task, error = %error_chain(&e), "produced-list file unreadable");
                            }
                        }
                    }
                }
            }
            for mut q in qs {
                if !matches!(q.start, ProducedListStart::Started { .. })
                    && let Outcome::Valid {
                        text,
                        state: Valid::Start { agents },
                        ..
                    } = &q.outcome
                {
                    match &q.start {
                        ProducedListStart::Reserved { team: reserved } if self.parts.state.team(reserved).is_some() => {
                            let team = q.team.clone();
                            q.start = ProducedListStart::Started { team: reserved.clone() };
                            self.replace_produced_list(&task, q).await?;
                            self.look_at(&team);
                        }
                        ProducedListStart::Reserved { .. } | ProducedListStart::Idle => {
                            if !q.start.is_idle() {
                                q.start = ProducedListStart::Idle;
                                self.replace_produced_list(&task, q.clone()).await?;
                            }
                            let (text, agents) = (text.clone(), agents.clone());
                            Box::pin(self.start_produced_list(&task, &q, text, agents)).await?;
                        }
                        ProducedListStart::Started { .. } => {}
                    }
                }
            }
            self.ask_deferred_produced_list(&task).await?;
        }
        Ok(())
    }
}
