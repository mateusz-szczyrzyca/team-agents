//! Project the owner's queued work and the durable round state into an idle wait reason.

use agent_core::decide::wait::{Activity, Obligation, Waiting, round_wait};
use agent_core::ids::{AgentName, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::prompt::{AutopilotPrompt, Variables};
use agent_core::state::{
    ItemPhase, ItemProgress, Member, MergeMode, OpinionStage, PrNumber, Round, RoundLife, Team, Timestamp,
};
use agent_core::status::TaskStatus;
use agent_runtime::agentbus::Outgoing;
use agent_runtime::github::{GitHubError, Outlook};
use agent_runtime::process::error_chain;

use super::super::{Owner, OwnerError};
use super::publish::{GATE_SEND_BACKS, OwnGate};
use super::{Announcement, AutopilotNotice, PublishError};
use crate::daemon::team::member_task_branch;

mod github;
mod provider;
mod resume;
#[cfg(test)]
mod tests;
mod unpause;

pub(in crate::daemon::owner) use self::github::{Failure, Step, Wait, WaitingStep, Waits, outlook_of};
#[cfg(test)]
#[path = "waiting/tests/github.rs"]
mod github_tests;
#[cfg(test)]
#[path = "waiting/tests/unpause.rs"]
mod unpause_tests;

/// Time between recovery wakes and before the final human notice.
const NOTHING_WAKE_AGAIN: std::time::Duration = std::time::Duration::from_secs(600);
/// Maximum recovery wakes in one uninterrupted unowned episode.
const NOTHING_WAKES: u8 = 3;

/// One uninterrupted episode in which a round has no scheduling obligation.
#[derive(Debug, Clone, Copy)]
pub(super) struct NothingWait {
    /// When the missing obligation was first observed.
    since: Timestamp,
    /// Recovery already attempted in this episode.
    progress: NothingProgress,
}

/// The next recovery action is determined by the last successful wake.
#[derive(Debug, Clone, Copy)]
enum NothingProgress {
    /// No recovery chat has been sent yet.
    Pending,
    /// At least one recovery chat was delivered.
    Woken {
        /// When the last chat was delivered.
        last: Timestamp,
        /// Chats delivered in this episode, bounded by `NOTHING_WAKES`.
        count: u8,
    },
    /// Recovery is exhausted and the human has been told.
    Told,
}

impl NothingWait {
    /// Whether this episode is due for another wake or its final human notice. `first` is the wait before the first
    /// wake, from `[watchdog] nothing_wake_minutes`; the later waits are fixed. A clock that went back is not due.
    fn due(self, now: Timestamp, first: std::time::Duration) -> bool {
        let (since, wait) = match self.progress {
            NothingProgress::Pending => (self.since, first),
            NothingProgress::Woken { last, .. } => (last, NOTHING_WAKE_AGAIN),
            NothingProgress::Told => return false,
        };
        std::time::Duration::try_from(now.as_utc() - since.as_utc()).is_ok_and(|elapsed| elapsed >= wait)
    }
}

impl Owner {
    /// Records that `step` of `team` failed with `error` and waits: the round loses nothing, the daemon goes on with
    /// its other rounds, and the step is tried again after its pause -- at once, for a refusal, on `agent resume`.
    ///
    /// The pause counts from now, after the failed call: the quick retries inside the call do not shorten it. One
    /// warning is logged when the step starts to wait and none per try; a refusal that will not pass is told to the
    /// human once while it waits.
    ///
    /// # Errors
    /// [`OwnerError::Clock`] when the clock gives a time that cannot be recorded or the pause would pass the last year
    /// a time records.
    pub(super) fn github_step_failed(
        &mut self,
        step: &Step,
        team: &TeamId,
        which: WaitingStep,
        pr: Option<PrNumber>,
        error: &PublishError,
    ) -> Result<(), OwnerError> {
        // A call the stop ended failed for nothing: the step is tried again after the next start, as every step is.
        if matches!(error, PublishError::GitHub(GitHubError::Stopped { .. })) {
            return Ok(());
        }
        let now = Timestamp::now(&self.parts.clock)?;
        let outlook = outlook_of(error);
        let zone = self.parts.zone;
        let (failure, wait) =
            self.watch
                .github_waits
                .failed(step, team, which, pr, error_chain(error), outlook, now)?;
        let starts = matches!(failure, Failure::First | Failure::Starts);
        if starts {
            tracing::warn!(
                event = LogEvent::GithubStepWaiting.as_str(),
                team = %team,
                operation = %which,
                pr = pr.map_or_else(String::new, |number| number.to_string()),
                outlook = match outlook {
                    Outlook::MayPass => "may_pass",
                    Outlook::WillNotPass => "will_not_pass",
                },
                next_try = wait.next_at.map_or_else(String::new, |at| at.to_string()),
                detail = %wait.line(zone),
                error = %error_chain(error),
                "a step of the round failed and waits for GitHub: {}",
                wait.line(zone)
            );
        }
        if outlook == Outlook::WillNotPass && starts {
            self.tell_refused(step, team, which, &wait, now)?;
        }
        Ok(())
    }

    /// Forgets the steps that wait for GitHub or git in a round that closed, or of a team that is closed or gone: nothing
    /// tries them again, and the owner's memory holds the waits of open rounds and teams only.
    pub(in crate::daemon::owner) fn drop_closed_waits(&mut self) {
        let state = &self.parts.state;
        let closed = &self.closed;
        self.watch
            .requests
            .retain_quiet_teams(|team| state.team(team).is_some() && !closed.contains(team));
        self.watch.nothing.retain(|round, _| {
            state
                .find_round(round)
                .is_some_and(|(team, found)| *found.life() == RoundLife::Open && !closed.contains(team.id()))
        });
        self.watch.github_waits.keep(|place| match place {
            Step::Round { round } => state
                .find_round(round)
                .is_some_and(|(_, found)| *found.life() == agent_core::state::RoundLife::Open),
            Step::Team { team } => state.team(team).is_some() && !closed.contains(team),
        });
    }

    /// Where a step for `items` of `team` waits: their round, or the team's rounds as a whole for items whose round
    /// the state cannot name.
    pub(super) fn place_of(&self, team: &TeamId, items: &[agent_core::ids::ItemId]) -> Step {
        self.rounds_of_items(team, items)
            .into_iter()
            .next()
            .map_or_else(|| Step::Team { team: team.clone() }, |round| Step::Round { round })
    }

    /// The commit of the worktree `git` opens, read as the step `which` of `place` of `team`: `None` while the step
    /// waits, or when git cannot open the worktree or read its commit, which makes the step wait. The caller leaves
    /// what depends on the commit for a later look.
    ///
    /// # Errors
    /// [`OwnerError::Clock`] when the time of a failure cannot be recorded.
    pub(super) async fn head_of(
        &mut self,
        place: &Step,
        team: &TeamId,
        which: WaitingStep,
        pr: Option<PrNumber>,
        git: Result<agent_runtime::git::Git, PublishError>,
    ) -> Result<Option<agent_core::state::CommitId>, OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        if !self.watch.github_waits.due(place, which, now) {
            return Ok(None);
        }
        let read = match git {
            Ok(git) => git
                .rev_parse(&agent_runtime::git::Revision::Head)
                .await
                .map_err(PublishError::from),
            Err(error) => Err(error),
        };
        match read {
            Ok(head) => {
                self.github_step_done(place, team, which);
                Ok(Some(head))
            }
            Err(error) => {
                self.github_step_failed(place, team, which, pr, &error)?;
                Ok(None)
            }
        }
    }

    /// Takes again the verdicts of the verifiers of `team` that were held because git could not read the commit they
    /// verified; one that still cannot be read is held again.
    ///
    /// # Errors
    /// [`OwnerError`] when a verdict cannot be recorded.
    pub(super) async fn take_held_verdicts(&mut self, team: &TeamId) -> Result<(), OwnerError> {
        let tasks: Vec<agent_core::ids::TaskId> = self
            .watch
            .held_verdicts
            .keys()
            .filter(|task| {
                self.parts
                    .state
                    .find_task(task)
                    .is_some_and(|found| found.team.id() == team)
            })
            .cloned()
            .collect();
        for task in tasks {
            let Some(message) = self.watch.held_verdicts.remove(&task) else {
                continue;
            };
            let located = self.locate(&task)?;
            self.review_ended(&task, &located, Some(&message)).await?;
        }
        Ok(())
    }

    /// The human's `agent resume` of `target`: every step of its team that waits for GitHub or git is tried at the
    /// next look, a refusal too. Returns how many steps waited: when some did, the resume is for them, and the tasks
    /// of the team are not started again. A target the state does not have resumes nothing here; the control says so.
    pub(in crate::daemon::owner) fn resume_waits(&mut self, target: &agent_core::protocol::Target) -> usize {
        use agent_core::protocol::Target;
        let team = match target {
            Target::Team(team) => Some(team.clone()),
            Target::Task(task) => self.parts.state.find_task(task).map(|found| found.team.id().clone()),
            Target::Round(round) => self.parts.state.find_round(round).map(|(team, _)| team.id().clone()),
        };
        let Some(team) = team else {
            return 0;
        };
        let waited = self.watch.github_waits.forget_team(&team);
        self.look_at(&team);
        waited
    }

    /// Records that `step` of `team` went through: a step that waited is done, logged once, and a refusal of it later
    /// is told to the human again.
    pub(super) fn github_step_done(&mut self, step: &Step, team: &TeamId, which: WaitingStep) {
        if self.watch.github_waits.done(step, which) {
            self.watch.announced.remove(&Announcement::GithubRefused {
                team: team.clone(),
                place: step.clone(),
                operation: which,
            });
            tracing::info!(
                event = LogEvent::GithubStepResumed.as_str(),
                team = %team,
                operation = %which,
                "the step of the round that waited for GitHub went through"
            );
        }
    }

    /// Tells the lead of `team` that GitHub refuses `step` of its round, once while the step waits, and how to try again.
    fn tell_refused(
        &mut self,
        step: &Step,
        team: &TeamId,
        which: WaitingStep,
        wait: &Wait,
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        let Some(pulls) = self.pulls.clone() else {
            return Ok(());
        };
        let announcement = Announcement::GithubRefused {
            team: team.clone(),
            place: step.clone(),
            operation: which,
        };
        if !self.watch.announced.insert(announcement) {
            return Ok(());
        }
        let lead = self.lead_of(team)?;
        let values = Variables::new()
            .with("team", team.as_str())
            .and_then(|values| values.with("operation", which.operation()))
            .and_then(|values| values.with("answer", wait.answer.as_str()));
        self.tell_human(&pulls, AutopilotNotice::GithubRefused, values, &lead, now);
        Ok(())
    }

    /// Records an unowned idle round once, after all scheduling in a look has finished.
    pub(in crate::daemon::owner) fn observe_wait(
        &mut self,
        round: &agent_core::ids::RoundId,
        waiting: Option<Waiting>,
    ) {
        if waiting == Some(Waiting::Defect) && self.watch.unowned.insert(round.clone()) {
            tracing::error!(
                event = agent_core::log::LogEvent::DaemonTaskFailed.as_str(),
                rounds = %round,
                operation = "round_wait",
                error = Waiting::Defect.text(),
            );
        }
    }

    /// The wait of every round of `team`, read once per look: the observer and the wake both use this list.
    pub(in crate::daemon::owner) fn round_waits(
        &self,
        team: &TeamId,
    ) -> Vec<(agent_core::ids::RoundId, Option<Waiting>)> {
        self.parts
            .state
            .team(team)
            .into_iter()
            .flat_map(|team| {
                team.rounds()
                    .iter()
                    .map(|round| (round.id().clone(), self.waiting_for(team, round)))
            })
            .collect()
    }

    /// Checks for a lost scheduling obligation after the owner has assigned all work, and returns the waits it read:
    /// the wake of [`Self::wake_nothing_rounds`] reads the same list, so each look reads the rounds once.
    pub(in crate::daemon::owner) fn observe_round_waits(
        &mut self,
        team: &TeamId,
    ) -> Vec<(agent_core::ids::RoundId, Option<Waiting>)> {
        let waits = self.round_waits(team);
        for (round, waiting) in &waits {
            self.observe_wait(round, *waiting);
        }
        waits
    }

    /// Wakes unowned rounds after `[watchdog] nothing_wake_minutes`, then every ten minutes, with one final notice after three wakes.
    ///
    /// `waits` is the list of [`Self::round_waits`] for this look.
    ///
    /// # Errors
    /// [`OwnerError`] only if the clock or the team's state cannot be read. A refused chat or an unknown recipient is
    /// logged and not returned: the episode stays due, so the next look retries it without spending a wake, and a
    /// bus refusal never stops the daemon.
    pub(in crate::daemon::owner) async fn wake_nothing_rounds(
        &mut self,
        team: &TeamId,
        waits: &[(agent_core::ids::RoundId, Option<Waiting>)],
    ) -> Result<(), OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        let first = self.parts.settings.config.watchdog().nothing_wake_minutes.as_duration();
        for (round, waiting) in waits {
            if *waiting != Some(Waiting::Defect) || self.closed.contains(team) {
                self.watch.nothing.remove(round);
                continue;
            }
            let episode = *self.watch.nothing.entry(round.clone()).or_insert(NothingWait {
                since: now,
                progress: NothingProgress::Pending,
            });
            if episode.due(now, first) {
                self.wake_nothing_round(team, round, episode, now).await?;
            }
        }
        Ok(())
    }

    /// Delivers one due recovery action, recording it only after the chat reaches the bus.
    async fn wake_nothing_round(
        &mut self,
        team: &TeamId,
        round: &agent_core::ids::RoundId,
        episode: NothingWait,
        now: Timestamp,
    ) -> Result<(), OwnerError> {
        // Without autopilot every idle round has a human obligation, so no recovery episode can be due.
        let Some(pulls) = self.pulls.clone() else {
            return Ok(());
        };
        let lead = self.lead_of(team)?;
        let found = self
            .parts
            .state
            .team(team)
            .ok_or_else(|| OwnerError::LostTeam { team: team.clone() })?;
        let open = found.round(round).ok_or_else(|| OwnerError::MissingWakeRound {
            team: team.clone(),
            round: round.clone(),
        })?;
        // The round's item reads as a phrase: a round without an item says so, and does not show the team ID as one.
        let item = open
            .item()
            .map_or_else(|| "no item".to_owned(), |item| format!("item {item}"));
        let count = match episode.progress {
            NothingProgress::Pending => 0,
            NothingProgress::Woken { count, .. } => count,
            NothingProgress::Told => return Ok(()),
        };
        let progress = if count >= NOTHING_WAKES {
            let values = Variables::new()
                .with("team", team.as_str())
                .and_then(|values| values.with("round", round.as_str()))
                .and_then(|values| values.with("item", &item));
            self.tell_human(&pulls, AutopilotNotice::WaitNothing, values, &lead, now);
            NothingProgress::Told
        } else {
            // A sleeping member of the round owes the work; the lead is woken only when no such member sleeps.
            let task = round_tasks(found, open)
                .into_iter()
                .find(|member| *member.task() != lead.task && member.status() == TaskStatus::Waiting)
                .map_or_else(|| lead.task.clone(), |member| member.task().clone());
            let values = Variables::new().with("round", round.as_str())?.with("item", &item)?;
            let delivered: Result<(), OwnerError> = async {
                let text = pulls.texts().render(AutopilotPrompt::WaitNothingWake, &values)?;
                let recipient = self.recipient_of(&task)?;
                self.send_from_harness(&recipient, &Outgoing::Chat { text }).await
            }
            .await;
            if let Err(error) = delivered {
                // The episode stays due, so the next look retries the wake without spending one. The daemon must not
                // stop for a refused chat: the bus refuses it when the team is closed or lost.
                tracing::warn!(
                    event = LogEvent::NotificationFailed.as_str(),
                    team = %team,
                    round = %round,
                    task = %task,
                    error = %error_chain(&error),
                    "cannot wake a round that waits for nothing; the next look retries it"
                );
                return Ok(());
            }
            let count = count.saturating_add(1);
            tracing::warn!(event = LogEvent::RoundNothingWoken.as_str(), team = %team, round = %round, task = %task, count);
            NothingProgress::Woken { last: now, count }
        };
        self.watch
            .nothing
            .insert(round.clone(), NothingWait { progress, ..episode });
        Ok(())
    }

    /// What `agent status` says `round` waits for: the wait and who owes it, since when.
    pub(in crate::daemon::owner) fn wait_line(&self, team: &Team, round: &Round) -> Option<String> {
        let (activity, pause) = self.activity_and_pause(team, round);
        let waiting = self.waiting_from(team, round, activity, pause.is_some())?;
        // The pause that decided the wait names it: a second look at the clock could find the refusal over.
        if let (Waiting::Provider, Some((pause, now))) = (waiting, &pause) {
            return Some(self.provider_line(pause, *now));
        }
        if let (Waiting::Resume, Some(stopped)) = (waiting, Self::stopped_task(team, round)) {
            return Some(self.resume_line(&stopped, self.now_for_line(round)));
        }
        if let (Waiting::Unpause, Some(paused)) = (waiting, self.paused_task(team, round)) {
            return Some(self.unpause_line(&paused, self.now_for_line(round)));
        }
        // A queued run whose agent runs another task at its limit goes after that run: the line names it.
        let holder = (waiting == Waiting::For(Obligation::QueuedRun))
            .then(|| {
                round_tasks(team, round)
                    .into_iter()
                    .filter(|member| member.status() == TaskStatus::Queued)
                    .find_map(|member| self.run_holding(member.agent()))
            })
            .flatten();
        Some(match holder {
            Some(run) => waiting.line_with_holder(
                Self::wait_since(team, round, waiting).as_deref(),
                Some((&run.agent, &run.team)),
            ),
            None => Self::wait_text(team, round, waiting),
        })
    }

    /// `waiting` as a line that names who owes it and since when.
    ///
    /// The wait starts when the question was put, for the human's, and otherwise when the round last went idle: the end of
    /// the latest run that worked for it. A round whose tasks have not run, or whose run goes on, has no start to name.
    pub(in crate::daemon::owner) fn wait_text(team: &Team, round: &Round, waiting: Waiting) -> String {
        waiting.line_with_holder(Self::wait_since(team, round, waiting).as_deref(), None)
    }

    /// The UTC timestamp string from which `round` has owed `waiting`, or `None` when the round has not run yet.
    fn wait_since(team: &Team, round: &Round, waiting: Waiting) -> Option<String> {
        let tasks = round_tasks(team, round);
        // The human's wait began when the question was put; any other when the round last went idle: the end of the latest
        // run that worked for this round, not one of the same task for another.
        let asked = match waiting {
            Waiting::For(Obligation::Human) => tasks
                .iter()
                .filter_map(|member| member.open_question().map(agent_core::state::Question::asked_at))
                .min(),
            Waiting::For(_) | Waiting::Provider | Waiting::Resume | Waiting::Unpause | Waiting::Defect => None,
        };
        let idle = tasks
            .iter()
            .flat_map(|member| member.runs())
            .filter(|run| run.rounds().contains(round.id()))
            .filter_map(|run| match run.state() {
                agent_core::state::RunState::Ended { at, .. } => Some(*at),
                agent_core::state::RunState::Running => None,
            })
            .max();
        asked.or(idle).map(|at| agent_core::local_time::Zone::Utc.stamp(at))
    }

    /// The action that owns the next step of an idle round.
    pub(in crate::daemon::owner) fn waiting_for(&self, team: &Team, round: &Round) -> Option<Waiting> {
        let (activity, pause) = self.activity_and_pause(team, round);
        self.waiting_from(team, round, activity, pause.is_some())
    }

    /// How busy `round` is and, for an idle one, the pause of the provider it waits at, read with one look at the clock.
    fn activity_and_pause(
        &self,
        team: &Team,
        round: &Round,
    ) -> (Activity, Option<(provider::ProviderPause, Timestamp)>) {
        let activity = if *round.life() != RoundLife::Open {
            Activity::Closed
        } else if round_tasks(team, round)
            .iter()
            .any(|member| member.status() == TaskStatus::Running)
        {
            Activity::Active
        } else {
            Activity::Idle
        };
        let pause = (activity == Activity::Idle)
            .then(|| self.provider_pause_of(team, round))
            .flatten();
        (activity, pause)
    }

    /// What `round` waits for given its `activity` and whether a provider's pause holds it.
    fn waiting_from(&self, team: &Team, round: &Round, activity: Activity, provider_pause: bool) -> Option<Waiting> {
        if provider_pause {
            return Some(Waiting::Provider);
        }
        if activity == Activity::Idle && Self::stopped_task(team, round).is_some() {
            return Some(Waiting::Resume);
        }
        if activity == Activity::Idle && self.paused_task(team, round).is_some() {
            return Some(Waiting::Unpause);
        }
        let obligation = if self.pulls.is_none() {
            self.stuck_obligation(team, round)
                .or_else(|| Self::queued_run_obligation(team, round))
                .or(Some(Obligation::Human))
        } else {
            self.stuck_obligation(team, round)
                .or_else(|| self.round_obligation(team, round))
                .or_else(|| Self::queued_run_obligation(team, round))
                // A step that waits for GitHub or git owns the round: its next try, or the human's resume of a
                // refusal. The status says which before anything else.
                .or_else(|| {
                    self.watch
                        .github_waits
                        .line_of(team.id(), round.id(), self.parts.zone)
                        .map(|_| Obligation::Human)
                })
        };
        round_wait(activity, obligation)
    }

    /// The pause of a provider that `round` waits for, with the time it was looked at: `None` when it waits for anybody
    /// else, and also when the clock cannot be read, which leaves the wait to the human as it was before.
    fn provider_pause_of(&self, team: &Team, round: &Round) -> Option<(provider::ProviderPause, Timestamp)> {
        let now = self.now_for_line(round)?;
        self.provider_pause(team, round, now).map(|pause| (pause, now))
    }

    /// The time at which a wait line is written, or `None` when the clock cannot be read: that is logged, and the line goes
    /// without what depends on the time.
    fn now_for_line(&self, round: &Round) -> Option<Timestamp> {
        match Timestamp::now(&self.parts.clock) {
            Ok(now) => Some(now),
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::DaemonTaskFailed.as_str(),
                    rounds = %round.id(),
                    operation = "provider_pause",
                    error = %error,
                );
                None
            }
        }
    }

    /// What a round with a member that cannot work waits for, or `None` when no member is stuck: the human, or, for a
    /// reviewer whose review another free investigator takes, a free investigator once the owner found none.
    ///
    /// A reviewer whose review is no longer asked — one that failed and was replaced — holds nothing of the round:
    /// only its open question waits for the human.
    pub(in crate::daemon::owner) fn stuck_obligation(&self, team: &Team, round: &Round) -> Option<Obligation> {
        let stuck = |status| {
            matches!(
                status,
                TaskStatus::Questions | TaskStatus::Paused | TaskStatus::Stopped | TaskStatus::Failed
            )
        };
        let members = team.members_in(round.id());
        if members.iter().any(|(role, member)| {
            member.open_question().is_some() || (stuck(member.status()) && *role != Role::Reviewer)
        }) {
            return Some(Obligation::Human);
        }
        let replaceable = members.iter().any(|(role, member)| {
            *role == Role::Reviewer && stuck(member.status()) && crate::daemon::merge::review_asked(team, member.task())
        });
        replaceable.then(|| {
            if self.watch.waits.get(round.id()) == Some(&Obligation::FreeInvestigator) {
                Obligation::FreeInvestigator
            } else {
                Obligation::Human
            }
        })
    }

    /// What an idle round waits for when a task of it is queued: the run that the daemon starts next is the one that
    /// goes on with the round, so the round is not unowned.
    ///
    /// Only a `Queued` task has a run to come. A task that waits for a message, an assignment or a merge has none, and a
    /// round whose tasks all wait is the defect. A task that ended, asked the human or was stopped is looked at by
    /// [`Owner::stuck_obligation`] and [`Owner::round_obligation`] first.
    pub(in crate::daemon::owner) fn queued_run_obligation(team: &Team, round: &Round) -> Option<Obligation> {
        round_tasks(team, round)
            .iter()
            .any(|member| member.status() == TaskStatus::Queued)
            .then_some(Obligation::QueuedRun)
    }

    /// Whether the lead `task` was sent back as often as it is and now waits for the human; the count survives a restart
    /// of the daemon.
    pub(in crate::daemon::owner) fn sent_back_to_its_limit(&self, task: &TaskId) -> bool {
        self.parts.state.escalations().sent_back(task) >= GATE_SEND_BACKS
    }

    /// Whether the lead `task` ended again after its last correction, so that the human was told it waits for them; a
    /// restart of the daemon preserves the hold. Unlike [`Owner::sent_back_to_its_limit`] it is false while the last
    /// correction is still to be run.
    pub(in crate::daemon::owner) fn held_for_the_human(&self, task: &TaskId) -> bool {
        self.parts.state.escalations().is_held(task)
    }

    /// The pending operation, including gates which do not run a model task.
    pub(in crate::daemon::owner) fn round_obligation(&self, team: &Team, round: &Round) -> Option<Obligation> {
        if round.delivered_by().is_some() {
            return Some(Obligation::Merge);
        }
        let lead = team.crew().roster().into_iter().next().map(|(_, member)| member)?;
        // Harness-owned gates are tracked in `watch.own_gates` until they finish; gates asked for by a task are tracked
        // through open spans in `shift_tracking.gate_spans` (checked below for the item's holder so an idle after-run
        // gate reports `Obligation::Gate` while it runs and wakes the task when answered).
        if matches!(self.watch.own_gates.get(lead.task()), Some(OwnGate::Running { .. })) {
            return Some(Obligation::Gate);
        }
        let item = round.item().and_then(|id| team.item(id));
        // In a per-item team the harness runs the merge gate for the item's holder, not for the lead. Its running gate is
        // an obligation of the round as much as the lead's gate is.
        if team.publication() == agent_core::config::PublicationMode::PerItem
            && let Some(round_item_id) = round.item()
            && let Some(holder_task) = Self::holder_task_of_item(team, round_item_id)
            && matches!(self.watch.own_gates.get(&holder_task), Some(OwnGate::Running { .. }))
        {
            return Some(Obligation::Gate);
        }
        if let Some(ledger) = item.and_then(agent_core::state::ItemProgress::findings) {
            // An opinion that is still unassigned after the scheduling of a look has no free independent investigator.
            if ledger
                .opinions()
                .values()
                .any(|opinion| matches!(opinion.stage, OpinionStage::Waiting))
            {
                return Some(Obligation::FreeInvestigator);
            }
            if ledger
                .opinions()
                .values()
                .any(|opinion| matches!(opinion.stage, OpinionStage::Assigned { .. }))
            {
                return Some(Obligation::SecondOpinion);
            }
            if let Some(disputes) = ledger.disputes()
                && disputes.correction.is_some()
            {
                return Some(if disputes.bounces > super::verdicts::MAX_VERDICT_BOUNCES {
                    Obligation::Human
                } else {
                    Obligation::LeadCorrection
                });
            }
        }
        if self.sent_back_to_its_limit(lead.task()) {
            return Some(Obligation::Human);
        }
        if let Some(obligation) = self.watch.waits.get(round.id()) {
            return Some(*obligation);
        }
        let holder = Self::round_holder(team, round, lead);
        match item.map(agent_core::state::ItemProgress::phase) {
            Some(ItemPhase::InReview { .. }) => Some(Obligation::Review),
            // The security check runs, or waits for the human: the round waits with it, and so does the merge.
            Some(ItemPhase::Approved { .. }) if item.and_then(Self::security_check_obligation).is_some() => {
                item.and_then(Self::security_check_obligation)
            }
            Some(ItemPhase::Approved { .. }) => match item.and_then(agent_core::state::ItemProgress::merge_conflict) {
                Some(agent_core::state::MergeConflict::MergingBase { .. }) => Some(Obligation::LeadCorrection),
                Some(agent_core::state::MergeConflict::AskingHuman { .. }) => Some(Obligation::Human),
                None => match team.merge() {
                    MergeMode::Autopilot => Some(Obligation::Merge),
                    MergeMode::NoMerge => Some(Obligation::Human),
                },
            },
            Some(ItemPhase::InProgress { assignee, .. })
                if assignee.as_str() != lead.agent().name()
                    && item.is_some_and(|progress| finished_member(team, assignee, progress).is_some())
                    && let Some(pr) = lead_branch_pr(team, lead) =>
            {
                // The member finished while a pull request of the lead's branch was open: the round waits for that
                // pull request to merge, and its merge sends the member's DONE again, waking the lead for the item.
                Some(Obligation::LeadPullRequest { pr: pr.get().get() })
            }
            Some(ItemPhase::InProgress { .. } | ItemPhase::Fixing { .. })
                if round
                    .item()
                    .and_then(|id| Self::holder_task_of_item(team, id))
                    .is_some_and(|holder| self.has_open_gate_span(&holder)) =>
            {
                // The item's holder asked for a gate that has not been answered yet: the round waits for that gate.
                Some(Obligation::Gate)
            }
            Some(ItemPhase::InProgress { .. } | ItemPhase::Fixing { .. })
                if round
                    .item()
                    .and_then(|id| Self::holder_task_of_item(team, id))
                    .is_some_and(|holder| self.watch.requests.delegates(&holder)) =>
            {
                Some(Obligation::Worker)
            }
            Some(ItemPhase::InProgress { .. } | ItemPhase::Fixing { .. }) | None
                if !super::completion::reported_done(team, round, holder.runs()) =>
            {
                // The sleeping-team watchdog owns the wake or its bounded human escalation.
                Some(Obligation::LeadCorrection)
            }
            Some(
                ItemPhase::Pending | ItemPhase::Done { .. } | ItemPhase::InProgress { .. } | ItemPhase::Fixing { .. },
            )
            | None => None,
        }
    }

    /// The per-item publisher, or the integration lead for rounds without a separate holder.
    fn round_holder<'a>(team: &'a Team, round: &Round, lead: &'a Member) -> &'a Member {
        if team.publication() == agent_core::config::PublicationMode::PerItem {
            round
                .item()
                .and_then(|id| Self::holder_task_of_item(team, id))
                .and_then(|task| team.find(&task))
                .map_or(lead, |(_, member)| member)
        } else {
            lead
        }
    }

    /// Whether `task` has an open gate span (a gate asked for and not yet answered).
    pub(super) fn has_open_gate_span(&self, task: &TaskId) -> bool {
        self.shift_tracking
            .gate_spans
            .get(task)
            .is_some_and(|spans| spans.iter().any(|span| span.answered_at.is_none()))
    }

    /// The task that holds `item_id` in a per-item team, whichever phase the item is in.
    fn holder_task_of_item(team: &Team, item_id: agent_core::ids::ItemId) -> Option<TaskId> {
        let item = team.item(item_id)?;
        let roster = team.crew().roster();
        match item.phase() {
            ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. } => roster
                .into_iter()
                .find(|(_, member)| member.agent().name() == assignee.as_str())
                .map(|(_, member)| member.task().clone()),
            ItemPhase::InReview { pr, .. } | ItemPhase::Approved { pr, .. } => roster
                .into_iter()
                .filter(|(_, member)| agent_core::decide::assign::dispatch::names_task(&pr.branch, member.task()))
                .max_by_key(|(_, member)| member.task().as_str().len())
                .map(|(_, member)| member.task().clone()),
            ItemPhase::Pending | ItemPhase::Done { .. } => None,
        }
    }
}

/// The member `assignee` of `team` with its role when it finished `progress`, the item it holds, and waits for the lead:
/// its DONE since the item was last sent back, see `crate::daemon::pr::holder_reported_done`. `None` for another member,
/// or one that did not finish.
pub(super) fn finished_member<'team>(
    team: &'team Team,
    assignee: &AgentName,
    progress: &ItemProgress,
) -> Option<(agent_core::kinds::Role, &'team Member)> {
    team.crew()
        .roster()
        .into_iter()
        .find(|(_, member)| member.agent().agent_name().as_str() == assignee.as_str())
        .filter(|(_, member)| crate::daemon::pr::holder_reported_done(team, progress, member))
}

/// The pull request of an item of the lead's branch that is in review or approved: the branch its head is on. `None`
/// when no item of the lead's branch is in review or approved, or when the lead's branch has no valid name.
fn lead_branch_pr(team: &Team, lead: &Member) -> Option<PrNumber> {
    let branch = match member_task_branch(lead) {
        Ok(branch) => branch,
        Err(error) => {
            tracing::error!(
                event = LogEvent::DaemonTaskFailed.as_str(),
                task = %lead.task(),
                error = %error_chain(&error),
                "the lead's branch has no valid name: a finished round cannot be told to wait for the pull request of the lead's branch"
            );
            return None;
        }
    };
    team.items().iter().find_map(|item| match item.phase() {
        ItemPhase::InReview { pr, .. } | ItemPhase::Approved { pr, .. } => (pr.branch == branch).then_some(pr.number),
        ItemPhase::Pending | ItemPhase::InProgress { .. } | ItemPhase::Fixing { .. } | ItemPhase::Done { .. } => None,
    })
}

/// The tasks whose runs the work of `round` is waiting for or is done by, each once: the members that ran in it, the
/// member its item is given to, which has a run to come before it ever names the round, and the lead, who is given a
/// run of every item's round.
pub(super) fn round_tasks<'team>(team: &'team Team, round: &Round) -> Vec<&'team Member> {
    let assignee = round
        .item()
        .and_then(|item| team.item(item))
        .and_then(|progress| match progress.phase() {
            ItemPhase::InProgress { assignee, .. } | ItemPhase::Fixing { assignee, .. } => Some(assignee),
            ItemPhase::Pending | ItemPhase::InReview { .. } | ItemPhase::Approved { .. } | ItemPhase::Done { .. } => {
                None
            }
        });
    let roster = team.crew().roster();
    let lead = roster
        .first()
        .map(|(_, member)| *member)
        .filter(|_| round.item().is_some() || team.items().is_empty());
    let holders = roster
        .iter()
        .map(|(_, member)| *member)
        .filter(|member| assignee.is_some_and(|name| member.agent().agent_name() == *name));
    let mut tasks: Vec<&Member> = Vec::new();
    for member in team
        .members_in(round.id())
        .into_iter()
        .map(|(_, member)| member)
        .chain(holders)
        .chain(lead)
    {
        if !tasks.iter().any(|known| known.task() == member.task()) {
            tasks.push(member);
        }
    }
    tasks
}
