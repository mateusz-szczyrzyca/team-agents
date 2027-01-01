//! Post-merge produced task list questions: reading and checking an item's `Produces:` file at the merge commit,
//! asking the producing team's lead, settling the human's answer, holding the producing team open while a question is
//! open, and recovering open questions after a daemon restart.

use std::num::NonZeroU32;

use agent_core::decide::produced_list::{ProducedListAnswer as Ans, produced_list_answer};
use agent_core::ids::{AgentName, ItemId, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::protocol::{AgentList, AgentListError};
use agent_core::questions::{Entry, QuestionsFile, Verdict};
use agent_core::state::{
    BrokenProducedListState as Broken, CommitId, MergeReceipt, PrNumber, ProducedListOutcome as Outcome,
    ProducedListQuestion, ProducedListQuestionState as Valid, Question, Timestamp,
};
use agent_core::status::TaskStatus;
use agent_core::task_list::{ProducedList, TaskList, check_like_run};
use agent_runtime::git::{CommitIdentity, Revision};
use agent_runtime::process::error_chain;

use super::{Lead, Owner, OwnerError};
use crate::daemon::owner::start::next_number;
use crate::daemon::owner::{Asked, QuestionOrigin};
use crate::daemon::questions::{self, Judgement};

/// Option text shared by valid and broken produced-list questions.
const DISMISS_OPTION: &str = "b) Do not start it; the list stays in the repository.";

/// Whether `outcome` is waiting for the human's answer.
fn is_waiting(outcome: &Outcome) -> bool {
    match outcome {
        Outcome::Valid { state, .. } => *state == Valid::Waiting,
        Outcome::Broken { state, .. } => *state == Broken::Waiting,
    }
}

/// Whether `outcome` is deferred until the lead can take it.
fn is_deferred(outcome: &Outcome) -> bool {
    match outcome {
        Outcome::Valid { state, .. } => *state == Valid::Deferred,
        Outcome::Broken { state, .. } => *state == Broken::Deferred,
    }
}

/// Sets `outcome` to `Waiting` (`waiting == true`) or `Deferred` (`waiting == false`).
fn set_open_state(outcome: &mut Outcome, waiting: bool) {
    match outcome {
        Outcome::Valid { state, .. } => *state = if waiting { Valid::Waiting } else { Valid::Deferred },
        Outcome::Broken { state, .. } => *state = if waiting { Broken::Waiting } else { Broken::Deferred },
    }
}

/// Formats the short description, features, and item titles of a validated produced task list.
fn format_valid_details(text: &str) -> String {
    let list = match TaskList::parse(text) {
        Ok(list) => list,
        Err(error) => {
            tracing::warn!(%error, "cannot parse validated produced task list for display");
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
        let list = self.watch.produced_list_questions.get(task)?;
        list.iter().find(|q| q.number == number && is_waiting(&q.outcome))
    }

    /// Whether question `number` of `task` is a produced-list question waiting for the human's answer.
    pub(in crate::daemon::owner) fn produced_list_question_waits(&self, task: &TaskId, number: NonZeroU32) -> bool {
        self.waiting_produced_list(task, number).is_some()
    }

    /// Whether `team` must stay open for an open produced-list question (deferred or waiting for the human's answer).
    pub(in crate::daemon::owner) fn produced_list_question_open(&self, team: &TeamId) -> bool {
        let mut iter = self.watch.produced_list_questions.values().flatten();
        iter.any(|q| q.team == *team && (is_deferred(&q.outcome) || is_waiting(&q.outcome)))
    }

    /// The producing team's roster, coordinator first, deduplicated into an [`AgentList`].
    fn recommended_agents(&self, team: &TeamId) -> Result<AgentList, AgentListError> {
        let mut names = Vec::new();
        for (role, m) in self.parts.state.team(team).into_iter().flat_map(|t| t.crew().roster()) {
            let name = m.agent().agent_name();
            if matches!(role, Role::Solo | Role::Coordinator | Role::Member | Role::Worker) && !names.contains(&name) {
                names.push(name);
            }
        }
        AgentList::try_from(names)
    }

    /// Reads and validates `produced` at `commit`, returning the validated list text or a human-readable error.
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
        let git = self.git_for_checkout(
            &source,
            CommitIdentity::for_agent(self.parts.settings.config.git(), &lead.agent),
        );
        let content = git
            .file_at(&Revision::Commit(commit.clone()), p.path())
            .await
            .map_err(|e| format!("cannot read `{path}` at {commit}: {}", error_chain(&e)))?
            .ok_or_else(|| format!("produced task list `{path}` is missing at merge commit {commit}"))?;
        check_like_run(&content)
            .map_err(|e| format!("`agent run` refuses `{path}` at {commit}:\n{}", error_chain(&e)))?;
        Ok(content)
    }

    /// Records produced-list questions for merged `items` of `pr` that declare `Produces:`, persists them to
    /// `produced-lists.json`, and asks the first deferred question when the lead can take it.
    ///
    /// # Errors
    /// [`OwnerError`] when the lead is missing, the sidecar cannot be written, or the question cannot be asked.
    pub(super) async fn record_produced_list_questions(
        &mut self,
        team: &TeamId,
        pr: PrNumber,
        items: &[ItemId],
        receipt: Option<&MergeReceipt>,
    ) -> Result<(), OwnerError> {
        let mut declared = Vec::new();
        if let Some(found) = self.parts.state.team(team) {
            for &id in items {
                match found.task_list().list().produced(id) {
                    Ok(None) => {}
                    Ok(Some(p)) => declared.push((id, p)),
                    Err(e) => {
                        tracing::warn!(event = LogEvent::GitCallFailed.as_str(), %team, %id, %e, "invalid Produces:");
                    }
                }
            }
        }
        if declared.is_empty() {
            return Ok(());
        }
        let Some(commit) = receipt.and_then(|r| r.commit.as_ref()) else {
            tracing::warn!(event = LogEvent::GitCallFailed.as_str(), %team, %pr, "merge receipt has no commit");
            return Ok(());
        };
        let lead = self.lead_of(team)?;
        let recommended = self.recommended_agents(team);
        let map = &self.watch.produced_list_questions;
        let mut qs = map.get(&lead.task).cloned().unwrap_or_default();
        let mut changed = false;
        for (item, produced) in declared {
            if qs.iter().any(|e| e.item == item && e.pr == pr && e.commit == *commit) {
                continue;
            }
            let checked = self
                .read_produced_at_commit(&lead, commit, &produced)
                .await
                .and_then(|t| {
                    recommended
                        .as_ref()
                        .map(|a| (t, a.clone()))
                        .map_err(|e| format!("cannot build recommended agents: {e}"))
                });
            let outcome = match checked {
                Ok((text, recommended)) => Outcome::Valid {
                    text,
                    recommended,
                    state: Valid::Deferred,
                },
                Err(error) => Outcome::Broken {
                    error,
                    state: Broken::Deferred,
                },
            };
            qs.push(ProducedListQuestion {
                number: NonZeroU32::MIN,
                team: team.clone(),
                item,
                pr,
                commit: commit.clone(),
                path: produced.path().clone(),
                outcome,
            });
            changed = true;
        }
        if changed {
            self.put_produced_list_questions(&lead.task, qs).await?;
        }
        self.ask_deferred_produced_list(&lead.task).await
    }

    /// Renders `q` through `TeamPrompt::NoticeProducedListQuestion`.
    fn render_produced_list_question(&self, task: &TaskId, q: &ProducedListQuestion) -> Result<String, OwnerError> {
        let (details, options, rec) = match &q.outcome {
            Outcome::Valid { text, recommended, .. } => {
                let names: Vec<_> = recommended.as_slice().iter().map(AgentName::as_str).collect();
                let agents = names.join(" ");
                let opts = format!(
                    "a) Start it with the recommended agents ({agents}).\nrun: <agent> ... — Start it with these agents instead.\n{DISMISS_OPTION}"
                );
                let rec = format!("a) — start the produced task list with the recommended agents ({agents}).");
                (format_valid_details(text), opts, rec)
            }
            Outcome::Broken { error, .. } => {
                let c = &q.commit;
                let details = format!("The produced task list failed its check at merge commit {c}:\n\n{error}");
                let rec = "b) — the produced task list is invalid at the merge commit.".to_owned();
                (details, DISMISS_OPTION.to_owned(), rec)
            }
        };
        let values = Variables::new()
            .with("task", task.as_str())?
            .with("item", q.item.to_string())?
            .with("pr", q.pr.to_string())?
            .with("team", q.team.as_str())?
            .with("path", q.path.as_str())?
            .with("details", details)?
            .with("options", options)?
            .with("recommended", rec)?;
        let texts = &self.parts.team_texts;
        Ok(texts.render(TeamPrompt::NoticeProducedListQuestion, &values)?)
    }

    /// Asks the first deferred produced-list question of `task` when the lead is at rest and has no other question open.
    ///
    /// # Errors
    /// [`OwnerError`] when the question cannot be rendered, written, recorded, or asked.
    pub(in crate::daemon::owner) async fn ask_deferred_produced_list(
        &mut self,
        task: &TaskId,
    ) -> Result<(), OwnerError> {
        let Some(list) = self.watch.produced_list_questions.get(task) else {
            return Ok(());
        };
        let next = (!list.iter().any(|q| is_waiting(&q.outcome)))
            .then(|| list.iter().find(|q| is_deferred(&q.outcome)).cloned())
            .flatten();
        let Some(mut q) = next else {
            return Ok(());
        };
        let st = self.parts.state.find_task(task).map(|f| f.member.status());
        let ok = matches!(st, Some(TaskStatus::Running | TaskStatus::Waiting | TaskStatus::Queued));
        if !ok || self.open_acceptance_question(task).is_some() || self.lead_is_busy(task) {
            return Ok(());
        }
        let now = Timestamp::now(&self.parts.clock)?;
        let number =
            next_number(&self.member_mut(task)?.1).ok_or_else(|| OwnerError::QuestionNumbers { task: task.clone() })?;
        let text = self.render_produced_list_question(task, &q)?;
        self.write_question_rendered(task, &text, number, now).await?;
        q.number = number;
        set_open_state(&mut q.outcome, true);
        self.replace_produced_list(task, q.clone()).await?;
        let located = self.locate(task)?;
        let mut events = Vec::new();
        let (status, notice) = match self
            .ask(task, &located, now, &mut events, QuestionOrigin::Harness)
            .await?
        {
            Asked::Recorded(_) => (TaskStatus::Questions, None),
            Asked::Unusable { notice, .. } => {
                let map = &self.watch.produced_list_questions;
                let mut rem = map.get(task).cloned().unwrap_or_default();
                rem.retain(|e| !(e.item == q.item && e.pr == q.pr && e.commit == q.commit));
                self.put_produced_list_questions(task, rem).await?;
                (TaskStatus::Failed, Some(notice))
            }
        };
        let current = self.member_mut(task)?.1.status();
        if current == TaskStatus::Queued {
            self.move_to(task, &q.team, TaskStatus::Running, &mut events)?;
        }
        if matches!(current, TaskStatus::Running | TaskStatus::Waiting | TaskStatus::Queued) {
            self.move_to(task, &q.team, status, &mut events)?;
        }
        self.commit(task, &located, now, events, notice).await
    }

    /// Asks deferred produced-list questions of every lead of `team` that can take one now.
    ///
    /// # Errors
    /// [`OwnerError`] when a question cannot be asked.
    pub(in crate::daemon::owner) async fn ask_deferred_produced_list_for_team(
        &mut self,
        team: &TeamId,
    ) -> Result<(), OwnerError> {
        let map = &self.watch.produced_list_questions;
        let tasks: Vec<_> = map
            .iter()
            .filter(|(_, qs)| qs.iter().any(|q| q.team == *team))
            .map(|(t, _)| t.clone())
            .collect();
        for task in tasks {
            self.ask_deferred_produced_list(&task).await?;
        }
        Ok(())
    }

    /// Applies the human's answer `file` to produced-list question `number` of `task`.
    ///
    /// # Errors
    /// [`OwnerError`] when the sidecar cannot be written or the next deferred question cannot be asked.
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
            self.replace_produced_list(task, question).await?;
            self.ask_deferred_produced_list(task).await?;
        }
        Ok(())
    }

    /// Replaces the question matching `q`'s `(item, pr, commit)` in the sidecar of `task`.
    async fn replace_produced_list(&mut self, task: &TaskId, q: ProducedListQuestion) -> Result<(), OwnerError> {
        let map = &self.watch.produced_list_questions;
        let mut qs = map.get(task).cloned().unwrap_or_default();
        for e in &mut qs {
            if e.item == q.item && e.pr == q.pr && e.commit == q.commit {
                *e = q.clone();
            }
        }
        self.put_produced_list_questions(task, qs).await
    }

    /// Writes `qs` as `produced-lists.json` of `task` and keeps them in memory; an empty list removes it.
    async fn put_produced_list_questions(
        &mut self,
        task: &TaskId,
        qs: Vec<ProducedListQuestion>,
    ) -> Result<(), OwnerError> {
        self.parts.store.save_produced_list_questions(task, &qs).await?;
        if qs.is_empty() {
            self.watch.produced_list_questions.remove(task);
        } else {
            self.watch.produced_list_questions.insert(task.clone(), qs);
        }
        Ok(())
    }

    /// Recovers produced-list questions from `produced-lists.json` after a daemon restart.
    ///
    /// # Errors
    /// [`OwnerError`] when a sidecar cannot be read or written, or a question cannot be asked.
    pub(in crate::daemon::owner) async fn recover_produced_list_questions(&mut self) -> Result<(), OwnerError> {
        let mut tasks = Vec::new();
        for team in self.parts.state.teams() {
            tasks.extend(team.crew().roster().into_iter().map(|(_, m)| m.task().clone()));
        }
        for task in tasks {
            let qs = self.parts.store.load_produced_list_questions(&task).await?;
            if qs.is_empty() {
                continue;
            }
            self.watch.produced_list_questions.insert(task.clone(), qs.clone());
            for mut q in qs {
                if !is_waiting(&q.outcome) {
                    continue;
                }
                let asked = self.parts.state.find_task(&task).map(|f| f.member.questions());
                let open = asked
                    .and_then(|l| l.iter().find(|a| a.number() == q.number))
                    .map(Question::is_open);
                match open {
                    None => {
                        q.number = NonZeroU32::MIN;
                        set_open_state(&mut q.outcome, false);
                        self.replace_produced_list(&task, q).await?;
                    }
                    Some(true) => {}
                    Some(false) => {
                        let path = self.parts.store.home().questions_file(&task, q.number);
                        match questions::read(&path).await {
                            Ok(loaded) if matches!(questions::judge(&loaded.file), Judgement::Answered) => {
                                self.settle_produced_list_answer(&task, q.number, &loaded.file).await?;
                            }
                            Ok(_) => {}
                            Err(e) => {
                                tracing::warn!(event = LogEvent::QuestionsFileInvalid.as_str(), %task, error = %error_chain(&e), "produced-list question file unreadable");
                            }
                        }
                    }
                }
            }
            self.ask_deferred_produced_list(&task).await?;
        }
        Ok(())
    }
}
