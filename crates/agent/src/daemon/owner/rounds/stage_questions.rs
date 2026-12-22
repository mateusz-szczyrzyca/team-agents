//! The human's answer to a stage question at the fix-pass limit: asked once per tip, kept in `stage-questions.json`.

use std::num::NonZeroU32;
use std::str::FromStr;

use agent_core::config::StageName;
use agent_core::decide::round::RoundPolicy;
use agent_core::decide::security::answer_allows;
use agent_core::ids::{ItemId, TaskId, TeamId};
use agent_core::log::LogEvent;
use agent_core::prompt::{AutopilotPrompt, Variables};
use agent_core::protocol::EventKind;
use agent_core::questions::{Entry, QuestionsFile, quote};
use agent_core::review_findings::Report;
use agent_core::state::{
    CommitId, ItemPhase, PullRequest, StageCheckRecord, StageQuestion, StageQuestionState, Timestamp,
};
use agent_core::status::ItemStatus;
use agent_core::status::TaskStatus;

use agent_core::config::AbsolutePath;
use agent_runtime::git::{Git, GitError, Revision};
use agent_runtime::process::error_chain;
use agent_runtime::store::StoreError;

use super::Lead;
use super::publish::Site;
use super::stages::StageSendBack;
use super::{Owner, OwnerError};
use crate::daemon::owner::Located;
use crate::daemon::owner::start::next_number;
use crate::daemon::owner::teams::Look;
use crate::daemon::owner::{Asked, QuestionOrigin};
use crate::daemon::questions::{self, Judgement};

impl Owner {
    /// The stage question of the lead task `task` for the approved tip `tip`, whatever its stage, if one was asked.
    ///
    /// Tests only: production asks for the stage with [`Owner::stage_question_for`].
    #[cfg(test)]
    pub(super) fn stage_question_at(&self, task: &TaskId, tip: &CommitId) -> Option<&StageQuestion> {
        self.watch
            .stage_questions
            .get(task)?
            .iter()
            .find(|question| &question.tip == tip)
    }

    /// The stage question of the lead task `task` for the approved tip `tip` and the stage `stage`, if one was asked.
    ///
    /// A question of another stage at the same tip is not an answer for `stage`: its refusal or allowance judges the
    /// other stage's checks. A question whose report names no stage is not told apart by stage and answers any.
    pub(super) fn stage_question_for(&self, task: &TaskId, tip: &CommitId, stage: StageName) -> Option<&StageQuestion> {
        self.watch
            .stage_questions
            .get(task)?
            .iter()
            .find(|question| &question.tip == tip && report_stage(&question.report).is_none_or(|own| own == stage))
    }

    /// Writes the question of `held` to its lead task and waits; asked once for each task, stage and tip.
    ///
    /// # Errors
    /// [`OwnerError`] when the question cannot be written, kept or asked, or the task is gone.
    pub(super) async fn ask_stage_question(
        &mut self,
        site: &Site<'_>,
        pr: &PullRequest,
        items: &[ItemId],
        tip: &CommitId,
        failed: &[StageCheckRecord],
        report: &Report,
    ) -> Result<(), OwnerError> {
        let task = &site.lead.task;
        let team = site.team;
        // A report without a stage place is the after_pr_published report it always was.
        let stage = report_stage(report).unwrap_or(StageName::AfterPrPublished);
        let now = Timestamp::now(&self.parts.clock)?;
        if self.stage_question_for(task, tip, stage).is_some() {
            return Ok(());
        }
        // A lead that still runs keeps its status until its run ends: the question waits for a later look.
        if self.member_mut(task)?.1.status() == TaskStatus::Running {
            return Ok(());
        }
        let number =
            next_number(&self.member_mut(task)?.1).ok_or_else(|| OwnerError::QuestionNumbers { task: task.clone() })?;
        let checks = failed
            .iter()
            .map(|record| record.check.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let findings = report
            .findings
            .iter()
            .map(|finding| quote(&finding.text))
            .collect::<Vec<_>>()
            .join("\n\n");
        let values = Variables::new()
            .with("task", task.as_str())?
            .with("stage", stage.as_str())?
            .with("pr", pr.number.to_string())?
            .with("commit", tip.as_str())?
            .with("checks", checks)?
            .with("findings", findings)?;
        let text = site.pulls.texts().render(AutopilotPrompt::StageQuestion, &values)?;
        self.write_question_rendered(task, &text, number, now).await?;
        let question = StageQuestion {
            number,
            tip: tip.clone(),
            pr: pr.number,
            items: items.to_vec(),
            report: report.clone(),
            state: StageQuestionState::Waiting,
            applied: false,
        };
        let stored = self.put_stage_question(task, number, Some(question)).await;
        // A question the file cannot hold is not asked: the merge waits, and nothing is recorded as waiting.
        if !self.held_when_file_full(task, tip, stored)? {
            return Ok(());
        }
        let located = self.locate(task)?;
        let mut events = Vec::new();
        let (status, notice) = match self
            .ask(task, &located, now, &mut events, QuestionOrigin::Harness)
            .await?
        {
            Asked::Recorded(notice) => (TaskStatus::Questions, notice),
            Asked::Unusable { notice, .. } => {
                // Nothing can answer this question, so its unrecorded sidecar must not keep the merge waiting for it.
                self.put_stage_question(task, number, None).await?;
                (TaskStatus::Failed, Some(notice))
            }
        };
        // The lead takes the question's status the way a checker does: from Queued through Running.
        match self.member_mut(task)?.1.status() {
            TaskStatus::Running | TaskStatus::Waiting => self.move_to(task, team, status, &mut events)?,
            TaskStatus::Queued => {
                self.move_to(task, team, TaskStatus::Running, &mut events)?;
                self.move_to(task, team, status, &mut events)?;
            }
            TaskStatus::Stopped
            | TaskStatus::Questions
            | TaskStatus::Paused
            | TaskStatus::Failed
            | TaskStatus::Done => {}
        }
        self.commit(task, &located, now, events, notice).await
    }

    /// Whether the question `number` of `task` is a stage question still waiting for its answer.
    pub(in crate::daemon::owner) fn stage_question_waits(&self, task: &TaskId, number: NonZeroU32) -> bool {
        self.stage_question_numbered(task, number)
            .is_some_and(|question| question.state == StageQuestionState::Waiting)
    }

    /// Passes on the outcome of a write of the stage questions file. A write the file cannot take because it is full
    /// is held instead: it is logged once per tip with the file's path, size and limit, nothing is written and the
    /// caller goes on. Returns whether the write was made. Any other error is returned as it is.
    ///
    /// # Errors
    /// [`OwnerError`] when the write failed for another reason than the size of the file.
    pub(super) fn held_when_file_full(
        &mut self,
        task: &TaskId,
        tip: &CommitId,
        outcome: Result<(), OwnerError>,
    ) -> Result<bool, OwnerError> {
        match outcome {
            Ok(()) => Ok(true),
            Err(OwnerError::Store(StoreError::StageQuestionsTooLarge { path, bytes, limit })) => {
                if self.watch.stage_file_full_warned.insert((task.clone(), tip.clone())) {
                    tracing::warn!(
                        event = LogEvent::StateSaveFailed.as_str(),
                        task = %task,
                        commit = %tip,
                        path = %path.display(),
                        bytes,
                        limit,
                        "the stage questions file is full; the stage question is held and the merge waits"
                    );
                }
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    /// Returns the lead that was asked a stage question to waiting, with no run: the answer is applied by the team's
    /// next look, the way a lead's run that ended waits for its item. Goes through `Queued` and `Running` in one step
    /// (the table has no `Questions -> Waiting`), so that the scheduler never sees the queued lead.
    ///
    /// # Errors
    /// [`OwnerError`] when the task is gone or a transition is refused.
    pub(in crate::daemon::owner) fn wait_after_stage_answer(
        &mut self,
        task: &TaskId,
        located: &Located,
        events: &mut Vec<EventKind>,
    ) -> Result<(), OwnerError> {
        self.move_to(task, &located.team, TaskStatus::Queued, events)?;
        self.move_to(task, &located.team, TaskStatus::Running, events)?;
        self.move_maybe_idle(task, &located.team, TaskStatus::Waiting, None, events)
    }

    /// Replaces the stage question numbered `number` of `task` with `question`, or removes it when `question` is `None`,
    /// and writes the list; the file is written before memory changes.
    ///
    /// # Errors
    /// [`OwnerError`] when the file cannot be written.
    async fn put_stage_question(
        &mut self,
        task: &TaskId,
        number: NonZeroU32,
        question: Option<StageQuestion>,
    ) -> Result<(), OwnerError> {
        let mut questions = self.watch.stage_questions.get(task).cloned().unwrap_or_default();
        questions.retain(|kept| kept.number != number);
        questions.extend(question);
        self.parts.store.save_stage_questions(task, &questions).await?;
        self.watch.stage_questions.insert(task.clone(), questions);
        Ok(())
    }

    /// The stage question numbered `number` in the lead task `task`, if one was asked there.
    pub(in crate::daemon::owner) fn stage_question_numbered(
        &self,
        task: &TaskId,
        number: NonZeroU32,
    ) -> Option<&StageQuestion> {
        self.watch
            .stage_questions
            .get(task)?
            .iter()
            .find(|question| question.number == number)
    }

    /// Records the human's answer `file` to the stage question `number` of `task` for all its items, then applies it.
    /// An answer given before is left as it is.
    ///
    /// # Errors
    /// [`OwnerError`] when the questions file, the state or a fix pass cannot be written.
    pub(in crate::daemon::owner) async fn settle_stage_answer(
        &mut self,
        located: &Located,
        task: &TaskId,
        number: NonZeroU32,
        file: &QuestionsFile,
    ) -> Result<(), OwnerError> {
        let Some(question) = self.stage_question_numbered(task, number).cloned() else {
            return Ok(());
        };
        if question.state != StageQuestionState::Waiting {
            return Ok(());
        }
        // The same words as the security question allow: `a` or `allow`; any other answer refuses.
        let state = if answer_allows(file.entries().first().and_then(Entry::verdict)) {
            StageQuestionState::Allowed
        } else {
            StageQuestionState::Refused
        };
        let answered = StageQuestion { state, ..question };
        self.put_stage_question(task, number, Some(answered.clone())).await?;
        self.apply_stage_answer(located, task, answered).await
    }

    /// Applies the answer of `question` once: a refusal renews the items' allowance and sends them back. A refusal
    /// whose items did not all go back stays unapplied; the merge path applies it again.
    pub(super) async fn apply_stage_answer(
        &mut self,
        located: &Located,
        task: &TaskId,
        question: StageQuestion,
    ) -> Result<(), OwnerError> {
        if question.applied {
            return Ok(());
        }
        if question.state == StageQuestionState::Refused
            && !self.send_back_refused_stage(located, task, &question).await?
        {
            return Ok(());
        }
        let number = question.number;
        let applied = StageQuestion {
            applied: true,
            ..question
        };
        self.put_stage_question(task, number, Some(applied)).await
    }

    /// Renews the fix-pass allowance of the items of a refused stage question and sends them back with its findings.
    /// Only the items still approved on the question's pull request and tip are renewed, so a replay after a restart
    /// renews nothing again; an item that does not go back keeps its allowance. Returns whether every item went back.
    async fn send_back_refused_stage(
        &mut self,
        located: &Located,
        task: &TaskId,
        question: &StageQuestion,
    ) -> Result<bool, OwnerError> {
        let team = &located.team;
        let policy = self
            .parts
            .state
            .team(team)
            .map(|found| RoundPolicy::new(found.merge(), self.parts.settings.config_for(found.repo()).review()))
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        // The task that asked the question published the pull request: its review names it, in a per-item team too.
        let publisher = self.publisher_of(team, task)?;
        let pending = match self.pending_refusal(team, question, &publisher).await {
            Ok(pending) => pending,
            Err(OwnerError::StageTips(error)) => {
                // Git cannot judge the refusal now: it stays unapplied and is judged again in a later look, so the
                // restart and the look go on instead of failing.
                tracing::warn!(
                    event = LogEvent::GitCallFailed.as_str(),
                    team = %team,
                    task = %task,
                    reason = %error_chain(&error),
                    "the refusal of a stage question cannot be judged: it is looked at again in a while"
                );
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        let mut started = Vec::new();
        for (id, pr) in &pending {
            let before = self.set_extra_fix_passes(team, *id, |extra| extra.saturating_add(policy.fix_passes))?;
            match self.send_back_for_stage(team, *id, &publisher, pr, &question.report)? {
                StageSendBack::Started => started.push(*id),
                StageSendBack::Limit | StageSendBack::NoMember => {
                    if let Some(before) = before {
                        self.set_extra_fix_passes(team, *id, |_| before)?;
                    }
                }
            }
        }
        if started.is_empty() {
            return Ok(pending.is_empty());
        }
        let all_went_back = started.len() == pending.len();
        let mut look = Look {
            changed: true,
            ..Look::default()
        };
        for id in started {
            let round = self.round_of_item(team, id)?;
            look.events.push(EventKind::ItemStatus {
                team: team.clone(),
                item: id,
                round,
                status: ItemStatus::InProgress,
            });
        }
        self.look_at(team);
        self.finish_look(team, look).await?;
        Ok(all_went_back)
    }

    /// The items of `question` still approved on its pull request and tip, with their pull request.
    pub(super) async fn pending_refusal(
        &self,
        team: &TeamId,
        question: &StageQuestion,
        publisher: &Lead,
    ) -> Result<Vec<(ItemId, PullRequest)>, OwnerError> {
        let found = self
            .parts
            .state
            .team(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        // A before_pr_merged question judges the merge result of the approved tip: the tip is then compared as an
        // ancestor of that merge. Other stages judge the very tip they were asked at.
        let git = if report_stage(&question.report) == Some(StageName::BeforePrMerged) {
            Some(self.stage_tips_git(publisher).map_err(OwnerError::StageTips)?)
        } else {
            None
        };
        let mut pending = Vec::new();
        for id in &question.items {
            let Some(item) = found.item(*id) else {
                continue;
            };
            let ItemPhase::Approved { pr, .. } = item.phase() else {
                continue;
            };
            if pr.number != question.pr {
                continue;
            }
            // An item with no recorded security check has no tip of its own to compare with.
            let same_tip = match item.security.as_ref() {
                None => true,
                Some(check) => judges(git.as_ref(), &check.tip, &question.tip).await?,
            };
            // A review of a newer tip than the refused one makes the refusal's findings stale.
            let reviewed = item
                .findings()
                .and_then(|ledger| ledger.verification())
                .and_then(|context| context.reviewed_head.as_ref());
            let same_review = match reviewed {
                None => true,
                Some(head) => judges(git.as_ref(), head, &question.tip).await?,
            };
            if same_tip && same_review {
                pending.push((*id, pr.clone()));
            }
        }
        Ok(pending)
    }

    /// Sets the extra fix passes of item `id` to what `change` makes of them; returns what they were before, or `None`
    /// when the item has no verification context, which has no allowance to change.
    fn set_extra_fix_passes(
        &mut self,
        team: &TeamId,
        id: ItemId,
        change: impl FnOnce(u32) -> u32,
    ) -> Result<Option<u32>, OwnerError> {
        let mut team_mut = self
            .parts
            .state
            .team_mut(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        let mut item = team_mut.item_mut(id).ok_or_else(|| OwnerError::LostItem {
            team: team.clone(),
            item: id,
        })?;
        let Some(context) = item.findings_mut().and_then(|ledger| ledger.verification_mut()) else {
            return Ok(None);
        };
        let before = context.extra_fix_passes;
        context.extra_fix_passes = change(before);
        Ok(Some(before))
    }

    /// Loads the stage questions of every team's lead after a restart. A question still waiting is reconciled with
    /// its task first; then the answers not yet applied are applied.
    ///
    /// # Errors
    /// [`OwnerError`] when a team has no lead, a file cannot be read or written, or an answer cannot be applied.
    pub(in crate::daemon::owner) async fn recover_stage_questions(&mut self) -> Result<(), OwnerError> {
        // A question is kept by the task that asked it: the lead, or the member that published the pull request.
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
            let questions = self.parts.store.load_stage_questions(&task).await?;
            self.watch.stage_questions.insert(task.clone(), questions.clone());
            for question in questions {
                let located = self.locate(&task)?;
                let tip = question.tip.clone();
                // A file that is full holds the answer until a restart with room in it; the look and the restart go on.
                if question.state == StageQuestionState::Waiting {
                    let reconciled = self.reconcile_waiting_question(&located, &task, question).await;
                    self.held_when_file_full(&task, &tip, reconciled)?;
                } else if !question.applied {
                    let applied = self.apply_stage_answer(&located, &task, question).await;
                    self.held_when_file_full(&task, &tip, applied)?;
                }
            }
        }
        Ok(())
    }

    /// Reconciles a question still marked waiting with the lead's own record of it, which may be newer: settles it
    /// from its questions file when the lead's question is answered there, drops it when the lead never recorded it
    /// (so the check asks again), and keeps it while the question is open.
    async fn reconcile_waiting_question(
        &mut self,
        located: &Located,
        task: &TaskId,
        question: StageQuestion,
    ) -> Result<(), OwnerError> {
        let asked = self.parts.state.find_task(task).and_then(|found| {
            found
                .member
                .questions()
                .iter()
                .find(|asked| asked.number() == question.number)
                .map(agent_core::state::Question::is_open)
        });
        match asked {
            None => self.put_stage_question(task, question.number, None).await,
            Some(true) => Ok(()),
            Some(false) => {
                let path = self.parts.store.home().questions_file(task, question.number);
                match questions::read(&path).await {
                    Ok(loaded) if matches!(questions::judge(&loaded.file), Judgement::Answered) => {
                        self.settle_stage_answer(located, task, question.number, &loaded.file)
                            .await
                    }
                    Ok(_) => {
                        tracing::warn!(event = LogEvent::QuestionsFileInvalid.as_str(), task = %task, number = question.number.get(), "the answered question has no answer in its file; the stage question keeps waiting");
                        Ok(())
                    }
                    Err(problem) => {
                        tracing::warn!(event = LogEvent::QuestionsFileInvalid.as_str(), task = %task, number = question.number.get(), error = %error_chain(&problem), "the file of the answered question cannot be read; the stage question keeps waiting");
                        Ok(())
                    }
                }
            }
        }
    }
}

/// The stage a stage question judges, read from the place of its first finding (`stage/check`); `None` when the place
/// names no stage.
fn report_stage(report: &Report) -> Option<StageName> {
    let (stage, _check) = report.findings.first()?.place.split_once('/')?;
    StageName::ALL.into_iter().find(|candidate| candidate.as_str() == stage)
}

/// Whether the approved `tip` is what the question judges: the same commit, or, when `git` is given (a `before_pr_merged`
/// question), an ancestor of the merge result `judged`.
async fn judges(git: Option<&Git>, tip: &CommitId, judged: &CommitId) -> Result<bool, OwnerError> {
    if tip == judged {
        return Ok(true);
    }
    let Some(git) = git else {
        return Ok(false);
    };
    git.is_ancestor(&Revision::Commit(tip.clone()), &Revision::Commit(judged.clone()))
        .await
        .map_err(|source| OwnerError::StageTips(StageTipsError::Git(source)))
}

impl Owner {
    /// Git in the worktree of the task that published the pull request of a stage question, to compare its tips.
    fn stage_tips_git(&self, publisher: &Lead) -> Result<Git, StageTipsError> {
        let path = self.parts.store.home().worktree_dir(&publisher.repo, &publisher.task);
        let text = path
            .to_str()
            .ok_or_else(|| StageTipsError::NotUtf8 { path: path.clone() })?;
        let worktree = AbsolutePath::from_str(text).map_err(|source| StageTipsError::NotAbsolute {
            path: path.clone(),
            source,
        })?;
        Ok(self.task_git_for(&publisher.task, &worktree, &publisher.agent))
    }
}

/// Why the tips of a stage question cannot be compared in git.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StageTipsError {
    /// The worktree path is not valid UTF-8, so it cannot name a git worktree.
    #[error("the worktree {path:?} of a stage question has a path that is not UTF-8")]
    NotUtf8 {
        /// The worktree whose path was read.
        path: std::path::PathBuf,
    },
    /// The worktree path is not absolute, so it cannot name a git worktree.
    #[error("the worktree {path:?} of a stage question is not an absolute path")]
    NotAbsolute {
        /// The worktree whose path was read.
        path: std::path::PathBuf,
        /// Why the path is not absolute.
        source: agent_core::config::InvalidValue,
    },
    /// Git refused to decide whether an approved tip is an ancestor of a merge result.
    #[error("git cannot tell whether an approved tip is in a stage question's merge result")]
    Git(#[from] GitError),
}

#[cfg(test)]
mod tests;
