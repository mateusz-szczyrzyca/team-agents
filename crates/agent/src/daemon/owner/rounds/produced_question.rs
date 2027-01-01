//! Post-merge produced task list questions: reading and checking an item's `Produces:` file at the merge commit,
//! asking the producing team's lead, settling the human's answer, holding the producing team open while a question is
//! open, and recovering open questions after a daemon restart.

use std::num::NonZeroU32;

use agent_core::decide::produced_list::{ProducedListAnswer, produced_list_answer};
use agent_core::ids::{AgentName, ItemId, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::prompt::{TeamPrompt, Variables};
use agent_core::protocol::{AgentList, AgentListError};
use agent_core::questions::{Entry, QuestionsFile, Verdict};
use agent_core::state::{
    BrokenProducedListState, CommitId, MergeReceipt, PrNumber, ProducedListOutcome, ProducedListQuestion,
    ProducedListQuestionState, Timestamp,
};
use agent_core::status::TaskStatus;
use agent_core::task_list::{ProducedList, TaskList, check_like_run};
use agent_runtime::git::{CommitIdentity, Revision};
use agent_runtime::process::error_chain;

use super::{Lead, Owner, OwnerError};
use crate::daemon::owner::start::next_number;
use crate::daemon::owner::{Asked, QuestionOrigin};
use crate::daemon::questions::{self, Judgement};

/// Whether `outcome` is waiting for the human's answer.
fn is_waiting(outcome: &ProducedListOutcome) -> bool {
    matches!(
        outcome,
        ProducedListOutcome::Valid {
            state: ProducedListQuestionState::Waiting,
            ..
        } | ProducedListOutcome::Broken {
            state: BrokenProducedListState::Waiting,
            ..
        }
    )
}

/// Whether `outcome` is deferred until the lead can take it.
fn is_deferred(outcome: &ProducedListOutcome) -> bool {
    matches!(
        outcome,
        ProducedListOutcome::Valid {
            state: ProducedListQuestionState::Deferred,
            ..
        } | ProducedListOutcome::Broken {
            state: BrokenProducedListState::Deferred,
            ..
        }
    )
}

/// Whether `outcome` keeps the producing team open (deferred or waiting for the human's answer).
fn is_open(outcome: &ProducedListOutcome) -> bool {
    is_deferred(outcome) || is_waiting(outcome)
}

/// Transitions `outcome` to `Waiting`.
fn mark_waiting(outcome: &mut ProducedListOutcome) {
    match outcome {
        ProducedListOutcome::Valid { state, .. } => *state = ProducedListQuestionState::Waiting,
        ProducedListOutcome::Broken { state, .. } => *state = BrokenProducedListState::Waiting,
    }
}

/// Transitions `outcome` back to `Deferred`.
fn mark_deferred(outcome: &mut ProducedListOutcome) {
    match outcome {
        ProducedListOutcome::Valid { state, .. } => *state = ProducedListQuestionState::Deferred,
        ProducedListOutcome::Broken { state, .. } => *state = BrokenProducedListState::Deferred,
    }
}

/// Formats the short description, features, and item titles of a validated produced task list.
fn format_valid_details(text: &str) -> String {
    let list = match TaskList::parse(text) {
        Ok(list) => list,
        Err(error) => {
            tracing::warn!(%error, "cannot parse previously validated produced task list for display");
            return "Produced task list.".to_owned();
        }
    };
    let mut lines: Vec<String> = Vec::new();
    let desc = list.display_short_desc();
    if !desc.is_empty() {
        lines.push(desc);
    }
    if !list.features().is_empty() {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        for feature in list.features() {
            lines.push(format!("{}. {}", feature.number, feature.title));
            for item in &feature.items {
                lines.push(format!("  - {} {}", item.id, item.title));
            }
        }
    }
    lines.join("\n")
}

/// Formats `agents` as a space-separated list.
fn format_agents(agents: &AgentList) -> String {
    agents
        .as_slice()
        .iter()
        .map(AgentName::as_str)
        .collect::<Vec<_>>()
        .join(" ")
}

impl Owner {
    /// The produced-list question `number` of `task` that waits for the human's answer.
    fn waiting_produced_list(&self, task: &TaskId, number: NonZeroU32) -> Option<&ProducedListQuestion> {
        self.watch
            .produced_list_questions
            .get(task)?
            .iter()
            .find(|question| question.number == number && is_waiting(&question.outcome))
    }

    /// Whether question `number` of `task` is a produced-list question waiting for the human's answer.
    pub(in crate::daemon::owner) fn produced_list_question_waits(&self, task: &TaskId, number: NonZeroU32) -> bool {
        self.waiting_produced_list(task, number).is_some()
    }

    /// Whether `team` must stay open for an open produced-list question (deferred or waiting for the human's answer).
    pub(in crate::daemon::owner) fn produced_list_question_open(&self, team: &TeamId) -> bool {
        self.watch.produced_list_questions.values().any(|questions| {
            questions
                .iter()
                .any(|question| question.team == *team && is_open(&question.outcome))
        })
    }

    /// The producing team's roster, coordinator first, deduplicated into an [`AgentList`].
    fn recommended_agents(&self, team: &TeamId) -> Result<AgentList, AgentListError> {
        let mut names: Vec<AgentName> = Vec::new();
        if let Some(found) = self.parts.state.team(team) {
            for (role, member) in found.crew().roster() {
                if matches!(role, Role::Solo | Role::Coordinator | Role::Member | Role::Worker) {
                    let name = member.agent().agent_name();
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
            }
        }
        AgentList::try_from(names)
    }

    /// Reads and checks `produced` at `commit`, returning the [`ProducedListOutcome`] to record.
    async fn check_produced_at_commit(
        &self,
        lead: &Lead,
        commit: &CommitId,
        produced: &ProducedList,
        recommended: Result<&AgentList, &AgentListError>,
    ) -> ProducedListOutcome {
        let Some(source) = self.checkout_of_repo(&lead.repo).await else {
            return ProducedListOutcome::Broken {
                error: format!(
                    "cannot read `{}` at merge commit {commit}: no repository checkout is known",
                    produced.as_str()
                ),
                state: BrokenProducedListState::Deferred,
            };
        };
        if !self.ensure_commit_available(lead, commit).await {
            return ProducedListOutcome::Broken {
                error: format!("cannot fetch merge commit {commit} to read `{}`", produced.as_str()),
                state: BrokenProducedListState::Deferred,
            };
        }
        let identity = CommitIdentity::for_agent(self.parts.settings.config.git(), &lead.agent);
        let git = self.git_for_checkout(&source, identity);
        let revision = Revision::Commit(commit.clone());
        match git.file_at(&revision, produced.path()).await {
            Err(error) => ProducedListOutcome::Broken {
                error: format!(
                    "cannot read `{}` at merge commit {commit}: {}",
                    produced.as_str(),
                    error_chain(&error)
                ),
                state: BrokenProducedListState::Deferred,
            },
            Ok(None) => ProducedListOutcome::Broken {
                error: format!(
                    "produced task list `{}` is missing at merge commit {commit}",
                    produced.as_str()
                ),
                state: BrokenProducedListState::Deferred,
            },
            Ok(Some(content)) => match check_like_run(&content) {
                Ok(_) => match recommended {
                    Ok(agents) => ProducedListOutcome::Valid {
                        text: content,
                        recommended: agents.clone(),
                        state: ProducedListQuestionState::Deferred,
                    },
                    Err(error) => ProducedListOutcome::Broken {
                        error: format!(
                            "cannot build recommended agent roster for `{}` at merge commit {commit}: {error}",
                            produced.as_str()
                        ),
                        state: BrokenProducedListState::Deferred,
                    },
                },
                Err(error) => ProducedListOutcome::Broken {
                    error: format!(
                        "`agent run` refuses `{}` at merge commit {commit}:\n{}",
                        produced.as_str(),
                        error_chain(&error)
                    ),
                    state: BrokenProducedListState::Deferred,
                },
            },
        }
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
        let declared: Vec<(ItemId, ProducedList)> = {
            let Some(found) = self.parts.state.team(team) else {
                return Ok(());
            };
            let list = found.task_list().list();
            let mut found_items = Vec::new();
            for &item_id in items {
                match list.produced(item_id) {
                    Ok(None) => {}
                    Ok(Some(produced)) => found_items.push((item_id, produced)),
                    Err(error) => {
                        tracing::warn!(
                            event = LogEvent::GitCallFailed.as_str(),
                            team = %team,
                            item = %item_id,
                            error = %error,
                            "ignoring invalid Produces: line during post-merge check"
                        );
                    }
                }
            }
            found_items
        };
        if declared.is_empty() {
            return Ok(());
        }
        let Some(commit) = receipt.and_then(|r| r.commit.as_ref()) else {
            tracing::warn!(
                event = LogEvent::GitCallFailed.as_str(),
                team = %team,
                pr = %pr,
                "cannot check produced task list after merge: merge receipt has no commit"
            );
            return Ok(());
        };
        let lead = self.lead_of(team)?;
        let recommended = self.recommended_agents(team);
        let mut questions = self
            .watch
            .produced_list_questions
            .get(&lead.task)
            .cloned()
            .unwrap_or_default();
        let mut changed = false;
        for (item_id, produced) in declared {
            if questions
                .iter()
                .any(|entry| entry.item == item_id && entry.pr == pr && entry.commit == *commit)
            {
                continue;
            }
            let outcome = self
                .check_produced_at_commit(&lead, commit, &produced, recommended.as_ref())
                .await;
            questions.push(ProducedListQuestion {
                number: NonZeroU32::MIN,
                team: team.clone(),
                item: item_id,
                pr,
                commit: commit.clone(),
                path: produced.path().clone(),
                outcome,
            });
            changed = true;
        }
        if changed {
            self.put_produced_list_questions(&lead.task, questions).await?;
        }
        self.ask_deferred_produced_list(&lead.task).await
    }

    /// Renders `question` through `TeamPrompt::NoticeProducedListQuestion`.
    fn render_produced_list_question(
        &self,
        task: &TaskId,
        question: &ProducedListQuestion,
    ) -> Result<String, OwnerError> {
        let (details, options, recommended) = match &question.outcome {
            ProducedListOutcome::Valid { text, recommended, .. } => {
                let agents = format_agents(recommended);
                let details = format_valid_details(text);
                let options = format!(
                    "a) Start it with the recommended agents ({agents}).\n\
                     run: <agent> ... — Start it with these agents instead.\n\
                     b) Do not start it; the list stays in the repository."
                );
                let rec = format!("a) — start the produced task list with the recommended agents ({agents}).");
                (details, options, rec)
            }
            ProducedListOutcome::Broken { error, .. } => {
                let details = format!(
                    "The produced task list failed its check at merge commit {} and cannot be started:\n\n{error}",
                    question.commit
                );
                let options = "b) Do not start it; the list stays in the repository.".to_owned();
                let rec =
                    "b) — the produced task list is invalid at the merge commit and cannot be started.".to_owned();
                (details, options, rec)
            }
        };
        let values = Variables::new()
            .with("task", task.as_str())?
            .with("item", question.item.to_string())?
            .with("pr", question.pr.to_string())?
            .with("team", question.team.as_str())?
            .with("path", question.path.as_str())?
            .with("details", details)?
            .with("options", options)?
            .with("recommended", recommended)?;
        Ok(self
            .parts
            .team_texts
            .render(TeamPrompt::NoticeProducedListQuestion, &values)?)
    }

    /// Asks the first deferred produced-list question of `task` when the lead is at rest and has no other question
    /// open; otherwise the question keeps waiting for a later look.
    ///
    /// # Errors
    /// [`OwnerError`] when the question cannot be rendered, written, recorded, or asked.
    pub(in crate::daemon::owner) async fn ask_deferred_produced_list(
        &mut self,
        task: &TaskId,
    ) -> Result<(), OwnerError> {
        let Some(questions) = self.watch.produced_list_questions.get(task) else {
            return Ok(());
        };
        let waiting = questions.iter().any(|question| is_waiting(&question.outcome));
        let Some(mut question) = questions
            .iter()
            .find(|question| is_deferred(&question.outcome))
            .cloned()
        else {
            return Ok(());
        };
        let can_take = self.parts.state.find_task(task).is_some_and(|found| {
            matches!(
                found.member.status(),
                TaskStatus::Running | TaskStatus::Waiting | TaskStatus::Queued
            )
        });
        if waiting || !can_take || self.open_acceptance_question(task).is_some() || self.lead_is_busy(task) {
            return Ok(());
        }
        let now = Timestamp::now(&self.parts.clock)?;
        let number =
            next_number(&self.member_mut(task)?.1).ok_or_else(|| OwnerError::QuestionNumbers { task: task.clone() })?;
        let text = self.render_produced_list_question(task, &question)?;
        self.write_question_rendered(task, &text, number, now).await?;
        question.number = number;
        mark_waiting(&mut question.outcome);
        self.replace_produced_list(task, question.clone()).await?;
        let located = self.locate(task)?;
        let mut events = Vec::new();
        let (status, notice) = match self
            .ask(task, &located, now, &mut events, QuestionOrigin::Harness)
            .await?
        {
            Asked::Recorded(_) => (TaskStatus::Questions, None),
            Asked::Unusable { notice, .. } => {
                let remaining: Vec<ProducedListQuestion> = self
                    .watch
                    .produced_list_questions
                    .get(task)
                    .map(|list| {
                        list.iter()
                            .filter(|entry| {
                                !(entry.item == question.item
                                    && entry.pr == question.pr
                                    && entry.commit == question.commit)
                            })
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                self.put_produced_list_questions(task, remaining).await?;
                (TaskStatus::Failed, Some(notice))
            }
        };
        let team = question.team.clone();
        match self.member_mut(task)?.1.status() {
            TaskStatus::Running | TaskStatus::Waiting => self.move_to(task, &team, status, &mut events)?,
            TaskStatus::Queued => {
                self.move_to(task, &team, TaskStatus::Running, &mut events)?;
                self.move_to(task, &team, status, &mut events)?;
            }
            TaskStatus::Stopped
            | TaskStatus::Questions
            | TaskStatus::Paused
            | TaskStatus::Failed
            | TaskStatus::Done => {}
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
        let tasks: Vec<TaskId> = self
            .watch
            .produced_list_questions
            .iter()
            .filter(|(_, questions)| questions.iter().any(|question| question.team == *team))
            .map(|(task, _)| task.clone())
            .collect();
        for task in tasks {
            self.ask_deferred_produced_list(&task).await?;
        }
        Ok(())
    }

    /// Applies the human's answer `file` to produced-list question `number` of `task`: `a` records `Start` with the
    /// recommended agents, `run: <agents...>` records `Start` with those agents, and `b` records `Dismissed`.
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
        let updated = match (&mut question.outcome, answer) {
            (
                ProducedListOutcome::Valid {
                    recommended,
                    state: state @ ProducedListQuestionState::Waiting,
                    ..
                },
                Some(ProducedListAnswer::Recommended),
            ) => {
                *state = ProducedListQuestionState::Start {
                    agents: recommended.clone(),
                };
                true
            }
            (
                ProducedListOutcome::Valid {
                    state: state @ ProducedListQuestionState::Waiting,
                    ..
                },
                Some(ProducedListAnswer::Run(agents)),
            ) => {
                *state = ProducedListQuestionState::Start { agents };
                true
            }
            (
                ProducedListOutcome::Valid {
                    state: state @ ProducedListQuestionState::Waiting,
                    ..
                },
                Some(ProducedListAnswer::Dismiss),
            ) => {
                *state = ProducedListQuestionState::Dismissed;
                true
            }
            (
                ProducedListOutcome::Broken {
                    state: state @ BrokenProducedListState::Waiting,
                    ..
                },
                Some(ProducedListAnswer::Dismiss),
            ) => {
                *state = BrokenProducedListState::Dismissed;
                true
            }
            _ => false,
        };
        if updated {
            self.replace_produced_list(task, question).await?;
            self.ask_deferred_produced_list(task).await?;
        }
        Ok(())
    }

    /// Replaces the question matching `question`'s `(item, pr, commit)` in the sidecar of `task`.
    async fn replace_produced_list(&mut self, task: &TaskId, question: ProducedListQuestion) -> Result<(), OwnerError> {
        let mut questions = self
            .watch
            .produced_list_questions
            .get(task)
            .cloned()
            .unwrap_or_default();
        for entry in &mut questions {
            if entry.item == question.item && entry.pr == question.pr && entry.commit == question.commit {
                *entry = question.clone();
            }
        }
        self.put_produced_list_questions(task, questions).await
    }

    /// Writes `questions` as the `produced-lists.json` sidecar of `task` and keeps them in the watch; an empty list
    /// removes the sidecar.
    async fn put_produced_list_questions(
        &mut self,
        task: &TaskId,
        questions: Vec<ProducedListQuestion>,
    ) -> Result<(), OwnerError> {
        self.parts.store.save_produced_list_questions(task, &questions).await?;
        if questions.is_empty() {
            self.watch.produced_list_questions.remove(task);
        } else {
            self.watch.produced_list_questions.insert(task.clone(), questions);
        }
        Ok(())
    }

    /// Recovers produced-list questions from `produced-lists.json` after a daemon restart: a waiting question whose
    /// answer is already in its file is settled, a waiting question missing from the lead's state is deferred again,
    /// and deferred questions are asked when their lead can take them.
    ///
    /// # Errors
    /// [`OwnerError`] when a sidecar cannot be read or written, or a question cannot be asked.
    pub(in crate::daemon::owner) async fn recover_produced_list_questions(&mut self) -> Result<(), OwnerError> {
        let tasks: Vec<TaskId> = self
            .parts
            .state
            .teams()
            .iter()
            .flat_map(|team| {
                team.crew()
                    .roster()
                    .into_iter()
                    .map(|(_, member)| member.task().clone())
            })
            .collect();
        for task in tasks {
            let questions = self.parts.store.load_produced_list_questions(&task).await?;
            if questions.is_empty() {
                continue;
            }
            self.watch
                .produced_list_questions
                .insert(task.clone(), questions.clone());
            for question in questions {
                if is_waiting(&question.outcome) {
                    self.reconcile_waiting_produced_list(&task, question).await?;
                }
            }
            self.ask_deferred_produced_list(&task).await?;
        }
        Ok(())
    }

    /// Reconciles a waiting produced-list question with the lead's record of it and with its file.
    async fn reconcile_waiting_produced_list(
        &mut self,
        task: &TaskId,
        mut question: ProducedListQuestion,
    ) -> Result<(), OwnerError> {
        let open = self.parts.state.find_task(task).and_then(|found| {
            found
                .member
                .questions()
                .iter()
                .find(|asked| asked.number() == question.number)
                .map(agent_core::state::Question::is_open)
        });
        let Some(open) = open else {
            // The lead has no such question: defer again so it is not dropped.
            question.number = NonZeroU32::MIN;
            mark_deferred(&mut question.outcome);
            return self.replace_produced_list(task, question).await;
        };
        if open {
            // Still open: open-question adoption settles any answer in the file through the live path.
            return Ok(());
        }
        let path = self.parts.store.home().questions_file(task, question.number);
        match questions::read(&path).await {
            Ok(loaded) if matches!(questions::judge(&loaded.file), Judgement::Answered) => {
                self.settle_produced_list_answer(task, question.number, &loaded.file)
                    .await
            }
            Ok(_) => Ok(()),
            Err(problem) => {
                tracing::warn!(
                    event = LogEvent::QuestionsFileInvalid.as_str(),
                    task = %task,
                    number = question.number.get(),
                    error = %error_chain(&problem),
                    "the file of the produced-list question cannot be read; the question keeps waiting"
                );
                Ok(())
            }
        }
    }
}
