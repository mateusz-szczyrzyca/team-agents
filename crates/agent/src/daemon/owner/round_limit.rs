//! The limit of a round, `[limits] round_minutes`: the run of a task whose item has gone on longer than the limit without
//! its pull request in review is cut. An overdue member that its lead cannot use (a per-item team, or a sandboxed lead) gets
//! one new session of its own first. A second overdue of the same round stops the task and asks the human in its
//! questions file (one more session, or stay stopped). Any other task is handed over through `[replacement]` as a task whose
//! runs went bad is — to another agent, briefed in a new session, or to the lead. With nobody to take it over the task fails
//! and the human is told.
//!
//! What the daemon keeps between the cut and the end of the run is in memory only: a restart of the daemon resumes the cut
//! run as any interrupted run, and the next look cuts it again when the round is still overdue.

use agent_core::config::{PublicationMode, SandboxMode};
use agent_core::decide::commit_reminder::is_reminded;
use agent_core::decide::ladder::Trouble;
use agent_core::decide::round_limit::{HumanWait, Overdue, RoundClock, RunMark, round_overdue_with_waits};
use agent_core::history::CheckpointCause;
use agent_core::ids::{ItemId, RoundId, TaskId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::prompt::{HarnessPrompt, Variables};
use agent_core::protocol::EventKind;
use agent_core::state::{
    ItemPhase, Question, QuestionState, Round, RoundCut, RunEnd, RunState, State, StopCause, TaskRef, Timestamp,
};
use agent_core::status::{RunOutcome, TaskStatus};
use agent_runtime::process::error_chain;

use super::start::next_number;
use super::takeover::Takeover;
use super::{Asked, Located, Owner, OwnerError};
use crate::commands::board_done_check::{self, Answer};
use crate::daemon::notice::Notice;

/// A cut of a run whose round is overdue, kept from the cut until the run has ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OverdueCut {
    /// The round that is overdue.
    pub(super) round: RoundId,
    /// The item the round is for.
    pub(super) item: ItemId,
    /// The whole minutes the round had gone on at the cut, counted from the start of its clock.
    pub(super) minutes: u64,
    /// `[limits] round_minutes` at the cut.
    pub(super) limit: u32,
}

/// The round of `task` that its run works for and its holder works on with no pull request yet, with what its clock reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Timed {
    /// The round.
    pub(super) round: RoundId,
    /// The item the round is for.
    pub(super) item: ItemId,
    /// When the round was opened.
    pub(super) opened_at: Timestamp,
    /// When the holder took the task over; `None` when it held it from the start.
    pub(super) held_since: Option<Timestamp>,
    /// The task's runs, oldest first.
    pub(super) runs: Vec<RunMark>,
    /// Every question wait, including check questions, the questions of the team's lead when the task is a member, and
    /// wait for the lead's publication. `HumanWait` also carries recorded daemon outages and each DONE-to-next-run gap;
    /// `None` leaves that wait open. The gate spans of the task are added by the owner, which holds them.
    pub(super) waits: Vec<HumanWait>,
}

impl Timed {
    /// The clock of the round, as the decision reads it.
    pub(super) fn clock(&self) -> RoundClock<'_> {
        RoundClock {
            opened_at: self.opened_at,
            held_since: self.held_since,
            runs: &self.runs,
        }
    }
}

/// The round whose time limit applies to the run going of `task`: an open round the run works for whose item is in
/// progress with the task's agent as its assignee. None for a worker and a reviewer, a task with no run going, a round in
/// review, approved, fixed or closed, and an item another agent works on.
pub(super) fn timed_round(state: &State, task: &TaskId) -> Option<Timed> {
    let found = state.find_task(task)?;
    if !is_reminded(found.role) {
        return None;
    }
    let run = found.member.current_run()?;
    let holder = found.member.agent().agent_name();
    let round = run
        .rounds()
        .iter()
        .filter_map(|id| found.team.round(id))
        .filter(|round| Round::is_open(round))
        .find(|round| {
            round.item().and_then(|item| found.team.item(item)).is_some_and(
                |item| matches!(item.phase(), ItemPhase::InProgress { assignee, .. } if *assignee == holder),
            )
        })?;
    let runs = found
        .member
        .runs()
        .iter()
        .map(|run| RunMark {
            started_at: run.started_at(),
            stopped: matches!(
                run.state(),
                RunState::Ended {
                    end: RunEnd::Stopped,
                    ..
                }
            ) && !state.commit_cut(task, run.id()),
        })
        .collect();
    Some(Timed {
        round: round.id().clone(),
        item: round.item()?,
        opened_at: round.opened_at(),
        held_since: found.member.past_holders().last().map(|holding| holding.until),
        runs,
        waits: question_waits(found.member.questions())
            .chain(lead_waits(&found))
            .chain(done_waits(found.member.runs()))
            .chain(state.outages().iter().map(|outage| HumanWait {
                asked_at: outage.from,
                answered_at: Some(outage.to),
            }))
            .collect(),
    })
}

/// The intervals a list of questions puts the human's time out of the round: from each question to its answer, or open.
fn question_waits(questions: &[Question]) -> impl Iterator<Item = HumanWait> + '_ {
    questions.iter().map(|question| HumanWait {
        asked_at: question.asked_at(),
        answered_at: match question.state() {
            QuestionState::Open => None,
            QuestionState::Answered { at, .. } => Some(*at),
        },
    })
}

/// The waits of the questions the lead of the team put to the human: its member's round waits for them, as it waits for
/// the member's own questions (#309). Nothing for the lead itself, a solo task or a worker.
fn lead_waits(found: &TaskRef<'_>) -> Vec<HumanWait> {
    match (found.role, found.team.crew().coordinator()) {
        (Role::Member, Some(lead)) => question_waits(lead.questions()).collect(),
        _ => Vec::new(),
    }
}

/// The intervals after reporting DONE while the task waits for the lead's publication or its next run.
fn done_waits(mut runs: &[agent_core::state::Run]) -> Vec<HumanWait> {
    let mut waits = Vec::new();
    while let Some((run, rest)) = runs.split_first() {
        if let RunState::Ended {
            at,
            end: RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        } = run.state()
        {
            waits.push(HumanWait {
                asked_at: *at,
                answered_at: rest.first().map(agent_core::state::Run::started_at),
            });
        }
        runs = rest;
    }
    waits
}

impl Owner {
    /// Drops the spans of the gates of `task` that are over: no round is timed for it now, so they count for nothing.
    /// The span of a gate still in flight stays, since the round the gate waits in is the one that counts it.
    fn forget_closed_gate_spans(&mut self, task: &TaskId) {
        let emptied = match self.shift_tracking.gate_spans.get_mut(task) {
            Some(spans) => {
                spans.retain(|span| span.answered_at.is_none());
                spans.is_empty()
            }
            None => false,
        };
        if emptied {
            self.shift_tracking.gate_spans.remove(task);
        }
    }

    /// Cuts the run going of `task` when the round it works on is over `[limits] round_minutes`: as a stop of the human
    /// does but without a halt, so that the end of the run hands the task over (see [`Owner::hand_over_overdue`]). A run
    /// the human halts, or the daemon cut already, is left alone.
    pub(super) fn cut_overdue_round(&mut self, task: &TaskId) {
        let limit = self.parts.settings.config.limits().round_minutes;
        if limit == 0
            || self.overdue_cuts.contains_key(task)
            || self.halts.contains_key(task)
            || self.commit_cuts.contains_key(task)
            || self.done_exempt.contains(task)
            || self.shift_tracking.gate_answer_tasks.values().any(|gate| gate == task)
        {
            return;
        }
        let Some(mut timed) = timed_round(&self.parts.state, task) else {
            self.forget_closed_gate_spans(task);
            return;
        };
        // A span of a gate of the task is the human's time as the questions are: the span of the gate in flight
        // stops the clock, and the spans of finished gates left out of the round. Spans that ended before the round
        // opened cannot count again, so they are dropped.
        if let Some(spans) = self.shift_tracking.gate_spans.get_mut(task) {
            spans.retain(|span| {
                span.answered_at
                    .is_none_or(|end| end.as_utc() >= timed.opened_at.as_utc())
            });
            timed.waits.extend(spans.iter().copied());
        }
        let now = match Timestamp::now(&self.parts.clock) {
            Ok(now) => now,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::DaemonTaskFailed.as_str(),
                    task = %task,
                    operation = "round_limit",
                    error = %error_chain(&error),
                    "the clock gives no time: the round was not timed"
                );
                return;
            }
        };
        let Overdue::Due { minutes, since } = round_overdue_with_waits(&timed.clock(), &timed.waits, now, limit) else {
            return;
        };
        let waited = (now.as_utc() - since.as_utc())
            .whole_minutes()
            .unsigned_abs()
            .saturating_sub(minutes);
        agent_runtime::history::log_decision(
            "round_overdue",
            &format!(
                "task={task}, round={}, item={}, since={since}, limit={limit}, waited={waited}",
                timed.round, timed.item
            ),
            &format!("cut after {minutes} minutes"),
        );
        self.stop_causes.insert(task.clone(), StopCause::RoundOverdue);
        self.overdue_cuts.insert(
            task.clone(),
            OverdueCut {
                round: timed.round,
                item: timed.item,
                minutes,
                limit,
            },
        );
        if let Some(cancel) = self.cancels.get(task) {
            cancel.cancel();
        }
    }

    /// Makes the round of `task` exempt from `[limits] round_minutes` when its newest ended run reported DONE with a
    /// gate that passed at the worktree's tip, until the run that follows ends: called in [`Owner::start`] before the
    /// run is recorded, so that a message that wakes a member that waits for its lead does not fail it. `rounds` are the
    /// rounds the run works for; the first of them is the one a decision names. Non-exempt tasks leave the set.
    pub(super) async fn time_done_run(&mut self, task: &TaskId, rounds: &[RoundId]) {
        // A task whose newest ended run was not a DONE has no wait for its lead: it is timed like any other run.
        let done = self.parts.state.find_task(task).is_some_and(|found| {
            match found.member.runs().iter().rev().find(|run| !run.is_running()) {
                Some(run) => matches!(
                    run.state(),
                    RunState::Ended {
                        end: RunEnd::Reported {
                            outcome: RunOutcome::Done,
                        },
                        ..
                    }
                ),
                None => false,
            }
        });
        if !done {
            self.done_exempt.remove(task);
            return;
        }
        let home = self.parts.store.home();
        let worktree = match board_done_check::find_worktree(home, task).await {
            Ok(worktree) => worktree,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::DaemonTaskFailed.as_str(),
                    task = %task,
                    operation = "round_limit",
                    error = %error_chain(&error),
                    "the worktree of the task cannot be read: its run is timed"
                );
                self.done_exempt.remove(task);
                return;
            }
        };
        // A task without a worktree has no result and no gate record: it is never exempt.
        if worktree.is_none() {
            self.done_exempt.remove(task);
            return;
        }
        match board_done_check::answer(home, task.as_str(), board_done_check::Caller::Other).await {
            Ok(Answer::Yes) => {
                // Only the first run after a DONE enters the set, and the decision that says why is written then.
                if self.done_exempt.insert(task.clone())
                    && let Some(round) = rounds.first()
                {
                    agent_runtime::history::log_decision(
                        "round_overdue",
                        &format!("task={task}, round={round}"),
                        "not timed: DONE with a passing gate at the tip",
                    );
                }
            }
            Ok(Answer::No(_)) => {
                self.done_exempt.remove(task);
            }
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::DaemonTaskFailed.as_str(),
                    task = %task,
                    operation = "round_limit",
                    error = %error_chain(&error),
                    "the done check of the task failed: its run is timed"
                );
                self.done_exempt.remove(task);
            }
        }
    }

    /// Whether the overdue task `task` of `role` gets one new session of its own instead of a hand-over: it is a member
    /// whose lead cannot use its work (a per-item team, or a lead whose sandbox is not off, since the lead cannot write
    /// the member's worktree then), and no `[replacement]` agent takes it over. A member whose lead is not sandboxed keeps
    /// the hand-over to its lead. Whether the member was already given its overdue session this round is not decided here:
    /// `hand_over_overdue` checks it, since a second overdue of the round is asked rather than given a new session.
    fn lead_cannot_use_work(&self, task: &TaskId, role: Role) -> Result<bool, OwnerError> {
        if role != Role::Member {
            return Ok(false);
        }
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        let per_item = found.team.publication() == PublicationMode::PerItem;
        // The sandbox that counts is the lead's: the member's own mode decides what the member may write, not what its lead
        // may write in the member's worktree.
        let lead_sandboxed = found.team.crew().coordinator().is_some_and(|lead| {
            self.parts.settings.config.sandbox_mode_of(&lead.agent().agent_name()) != SandboxMode::Off
        });
        Ok((per_item || lead_sandboxed) && self.lead_or_nobody(task, role)?)
    }

    /// Whether `task` already had its one new session for `round`: an overdue cut of it in `round` again is the second one.
    fn overdue_session_is_this_round(&self, task: &TaskId, round: &RoundId) -> Result<bool, OwnerError> {
        let found = self
            .parts
            .state
            .find_task(task)
            .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
        Ok(found.member.overdue_round() == Some(round))
    }

    /// Stops `task`, an overdue member whose one new session for `cut.round` already went overdue, and asks the human in its
    /// questions file whether it gets one more session or stays stopped. Nothing is handed over and the lead is owed nothing.
    async fn ask_second_overdue(
        &mut self,
        task: &TaskId,
        located: &Located,
        now: Timestamp,
        cut: OverdueCut,
        mut events: Vec<EventKind>,
    ) -> Result<(), OwnerError> {
        let (agent, number) = {
            let found = self
                .parts
                .state
                .find_task(task)
                .ok_or_else(|| OwnerError::LostTask { task: task.clone() })?;
            let number = next_number(found.member).ok_or_else(|| OwnerError::QuestionNumbers { task: task.clone() })?;
            (found.member.agent().name().to_owned(), number)
        };
        let (round, item, minutes, limit) = (
            cut.round.to_string(),
            cut.item.to_string(),
            cut.minutes.to_string(),
            cut.limit.to_string(),
        );
        let values = Variables::new()
            .with("round", &round)?
            .with("item", &item)?
            .with("minutes", &minutes)?
            .with("limit", &limit)?
            .with("agent", &agent)?;
        // The task is stopped before the question is written: a question that cannot be written must not leave the member
        // running with no run to end, so the stop is kept and the human is told of the missing file instead.
        self.move_idle(
            task,
            &located.team,
            TaskStatus::Stopped,
            agent_core::state::IdleCause::Stopped(StopCause::RoundOverdue),
            &mut events,
        )?;
        agent_runtime::history::log_decision(
            "round_overdue",
            &format!(
                "task={task}, round={}, item={}, minutes={}, limit={}",
                cut.round, cut.item, cut.minutes, cut.limit
            ),
            "asked",
        );
        let path = self.parts.store.home().questions_file(task, number);
        // The state keeps the number, so that the answer is read as the answer to this overdue question.
        if !self.parts.state.record_round_overdue_question(task, number)? {
            return Err(OwnerError::OverdueRoundUnrecorded { task: task.clone() });
        }
        let notice = match self
            .write_question_text(task, HarnessPrompt::NoticeRoundOverdue, &values, number, now)
            .await
        {
            Ok(()) => match self.ask(task, located, now, &mut events).await? {
                Asked::Recorded(notice) => notice,
                Asked::Unusable { notice, .. } => Some(notice),
            },
            Err(error) => {
                let reason = error_chain(&error);
                tracing::warn!(
                    event = LogEvent::QuestionsFileInvalid.as_str(),
                    task = %task,
                    path = %path.display(),
                    %reason,
                    "the question after a second round overdue cannot be written: the task stays stopped"
                );
                Some(Notice::QuestionsMissing { file: path, reason })
            }
        };
        self.commit(task, located, now, events, notice).await?;
        Ok(())
    }

    /// Begins the one new session of the overdue member `task` for `cut.round` on its own worktree: the same agent, queued,
    /// briefed that its round is overdue. Nothing is handed over and the lead is owed nothing.
    async fn begin_overdue_session(
        &mut self,
        task: &TaskId,
        located: &Located,
        now: Timestamp,
        cut: OverdueCut,
        mut events: Vec<EventKind>,
    ) -> Result<(), OwnerError> {
        // The session and its round are recorded together: a task with no run to begin a session after, or without renewals
        // to store the round with (it is stored on the member), would get a new session again at every overdue cut, so it is
        // refused rather than left as is.
        let begun = self
            .parts
            .state
            .begin_holder_session(task, Trouble::RoundOverdue, now)?;
        if !begun {
            return Err(OwnerError::OverdueRoundUnrecorded { task: task.clone() });
        }
        self.parts.state.record_overdue_cut(
            task,
            cut.round.clone(),
            RoundCut {
                minutes: cut.minutes,
                limit: u64::from(cut.limit),
            },
        )?;
        self.move_to(task, &located.team, TaskStatus::Queued, &mut events)?;
        agent_runtime::history::log_decision(
            "round_overdue",
            &format!(
                "task={task}, round={}, item={}, minutes={}, limit={}",
                cut.round, cut.item, cut.minutes, cut.limit
            ),
            "new_session",
        );
        self.commit(task, located, now, events, None).await?;
        Ok(())
    }

    /// Ends the run `cut` was made for. An overdue member that its lead cannot use and that had no overdue session this round
    /// begins its one new session of its own ([`Self::begin_overdue_session`]). An overdue member that its lead cannot use and
    /// that already had its overdue session this round is stopped and asked ([`Self::ask_second_overdue`]): nothing is handed
    /// over and the lead is owed nothing. Any other task is handed over under `[replacement]`, as a task whose runs went bad
    /// with [`Trouble::RoundOverdue`]: to another agent, which is briefed in a new session; to the lead, which is given the
    /// work; or to nobody, and the task fails with a notice to the human. The run
    /// ended as a stop, which no retry, turn count or rejection counts; the briefing of the agent or the lead that takes it
    /// over shows what it left.
    ///
    /// # Errors
    /// [`OwnerError`] when the run cannot be ended, the task handed over or moved, or the state saved.
    pub(super) async fn hand_over_overdue(
        &mut self,
        task: &TaskId,
        located: &Located,
        now: Timestamp,
        cut: OverdueCut,
        mut events: Vec<EventKind>,
    ) -> Result<(), OwnerError> {
        // The commits the cut round holds are kept before the take-over writes anything about the task.
        self.checkpoint_now(task, CheckpointCause::RoundOverdue).await;
        self.end_run(task, &located.team, now, RunEnd::Stopped, false, None, &mut events)?;
        if self.lead_cannot_use_work(task, located.role)? {
            if self.overdue_session_is_this_round(task, &cut.round)? {
                return self.ask_second_overdue(task, located, now, cut, events).await;
            }
            return self.begin_overdue_session(task, located, now, cut, events).await;
        }
        let takeover = self.take_over(task, located.role, Trouble::RoundOverdue)?;
        let (status, notice) = match takeover {
            Takeover::Agent => (TaskStatus::Queued, None),
            Takeover::Lead => (TaskStatus::Stopped, None),
            Takeover::Wait => (TaskStatus::Paused, None),
            Takeover::Nobody => (
                TaskStatus::Failed,
                Some(Notice::RunFailed {
                    reason: format!(
                        "round {} of item {} went on {} minutes without its pull request in review, over \
                         `[limits] round_minutes = {}`, and no agent of `[replacement]` can take the task over.",
                        cut.round, cut.item, cut.minutes, cut.limit
                    ),
                }),
            ),
        };
        if status == TaskStatus::Stopped {
            self.move_idle(
                task,
                &located.team,
                status,
                agent_core::state::IdleCause::Stopped(StopCause::RoundOverdue),
                &mut events,
            )?;
        } else {
            self.move_to(task, &located.team, status, &mut events)?;
        }
        self.commit(task, located, now, events, notice).await?;
        // The lead is told of the work that is its own now, and of a task that failed.
        if !matches!(takeover, Takeover::Agent | Takeover::Wait) {
            self.after_run(task, located, &RunEnd::Stopped, None)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
