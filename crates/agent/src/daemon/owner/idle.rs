//! Automatic idle removal uses the same safeguards as the human command.
use super::removal::Measurement;
use super::{IDLE_REMOVALS_PER_SCAN, IDLE_SCAN_SECONDS, Owner, OwnerError};
use agent_core::decide::idle::{Decision, Hold, decide};
use agent_core::decide::wait::Obligation;
use agent_core::ids::TeamId;
use agent_core::prompt::{HarnessPrompt, Variables};
use agent_core::protocol::{Client, Failure, RemoveRequest};
use agent_core::state::{IdleCause, IdleWatch, RoundLife, RunState, StopCause, Team, Timestamp};
use agent_core::status::TaskStatus;
use std::collections::BTreeMap;
mod activity;
mod journal;
use journal::Outcome;

impl Owner {
    /// Observes activity and attempts removal of teams beyond their idle limit.
    pub(super) async fn check_idle_teams(&mut self) -> Result<(), OwnerError> {
        let now = Timestamp::now(&self.parts.clock)?;
        let started_at = Timestamp::from_utc(self.started_at)?;
        self.idle_attempts.retain(|id, _| self.parts.state.team(id).is_some());
        let teams: Vec<_> = self.parts.state.teams().iter().map(|team| team.id().clone()).collect();
        // Observe every team first: the observations of a scan do not depend on which removals the cap allows.
        let mut due: Vec<(Timestamp, TeamId)> = Vec::new();
        // A scan that observes any team with idle removal enabled saves once after the loop. Earlier scans saved
        // after each team, so the state file was rewritten every scan; a home with idle removal off never saved.
        let mut save_after_scan = false;
        for id in teams {
            let Some(team) = self.parts.state.team(&id) else {
                continue;
            };
            let limit = self
                .parts
                .settings
                .config_for(team.repo())
                .limits()
                .idle_team_minutes
                .as_duration();
            if limit.is_zero() {
                continue;
            }
            save_after_scan = true;
            let observation = self.observe_idle(team, now).await;
            let (watch, hold) = match observation {
                Ok((Some(watch), hold)) => (watch, hold),
                // A held team has nothing to record yet; a held team is never removed.
                Ok((None, _)) => continue,
                Err(failure) => {
                    if team.idle_watch().is_none() {
                        let watch = IdleWatch::observe(None, recorded_activity(team), now, BTreeMap::new());
                        if let Some(mut team) = self.parts.state.team_mut(&id) {
                            team.record_idle_watch(watch);
                        }
                    }
                    self.idle_refusal(&id, failure).await?;
                    continue;
                }
            };
            let idle_since = watch.last_activity.max(started_at);
            let decision = decide(now, idle_since, limit, hold);
            if let Some(mut team) = self.parts.state.team_mut(&id) {
                team.record_idle_watch(watch);
            }
            if decision == Decision::Remove {
                due.push((idle_since, id));
            }
        }
        // One save for the whole scan: the watches are in memory, and a failed save still fails the scan.
        if save_after_scan {
            self.save().await?;
        }
        // Untried teams go first, idlest first; refusals must not consume the cap before every team is reached.
        // Retry the least recently attempted teams first, including persisted refusals after a restart.
        due.sort_by_key(|(idle_since, id)| {
            let last_attempt = self.idle_attempts.get(id).copied();
            let refused = self
                .parts
                .state
                .team(id)
                .and_then(Team::idle_watch)
                .is_some_and(|watch| watch.refusal.is_some());
            (last_attempt.is_some() || refused, last_attempt, *idle_since)
        });
        let mut attempted = 0usize;
        for (idle_since, id) in due {
            if attempted >= IDLE_REMOVALS_PER_SCAN {
                break;
            }
            let Some(team) = self.parts.state.team(&id) else {
                continue;
            };
            let limit = self
                .parts
                .settings
                .config_for(team.repo())
                .limits()
                .idle_team_minutes
                .as_duration();
            if self
                .idle_attempts
                .get(&id)
                .is_some_and(|last| (now.as_utc() - last.as_utc()).whole_seconds() < IDLE_SCAN_SECONDS)
            {
                continue;
            }
            let reason = format!("idle since {idle_since} (limit {} seconds)", limit.as_secs());
            // Persisted refusal deduplicates notices; each retry still needs its own history acknowledgement.
            self.idle_attempts.insert(id.clone(), now);
            // A refused removal costs as much as a successful one, so both count against the cap.
            attempted += 1;
            if let Err(failure) = self.journal_idle(&id, Outcome::Attempt, &reason).await {
                self.idle_refusal(&id, failure).await?;
                continue;
            }
            let request = RemoveRequest {
                team: id.clone(),
                force: false,
            };
            if let Err(failure) = self.remove_idle(request, &reason).await? {
                self.idle_refusal(&id, failure).await?;
            }
        }
        Ok(())
    }

    /// Removes an idle team without holding the owner on its files: the safeguards, the plan without the directory
    /// sizes, the bundle, the state and the bus are done inline, and the sizes and the deletion are handed to a
    /// background job. A refusal is returned here exactly as a human request would return it.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    async fn remove_idle(&mut self, request: RemoveRequest, reason: &str) -> Result<Result<(), Failure>, OwnerError> {
        let state = match self
            .removal_inline(
                &Client::Cli,
                &request,
                Measurement::AtDeletion,
                agent_core::decide::control::DecidedBy::Human,
            )
            .await?
        {
            Ok(state) => state,
            Err(failure) => return Ok(Err(failure)),
        };
        self.start_removal_job(state, reason.to_owned());
        Ok(Ok(()))
    }

    /// Activity and intentional holds prevent an automatic removal attempt.
    fn idle_hold(&self, team: &Team, now: Timestamp) -> Result<Hold, Failure> {
        use agent_core::state::Acceptance;
        match (crate::daemon::team::is_finished(team), team.acceptance()) {
            (true, Some(Acceptance::Pending | Acceptance::Checking { .. })) => return Ok(Hold::Running),
            (_, Some(Acceptance::Failed { .. })) => return Ok(Hold::Human),
            _ => {}
        }
        // An agent stage check is out with the pool after the merge, when every round is closed: the team is kept
        // until the check records its verdict, exactly as a `before_task_closes` check keeps the acceptance running.
        if self.stage_agents.has_pending(team.id(), None) {
            return Ok(Hold::Running);
        }
        if team.delivery_waits().next().is_some() {
            return Ok(Hold::ExternalMerge);
        }
        if team.rounds().iter().any(|round| {
            *round.life() == RoundLife::Open
                && matches!(
                    self.round_obligation(team, round),
                    Some(Obligation::FreeInvestigator | Obligation::FreeSecurityChecker)
                )
        }) {
            return Ok(Hold::Queued);
        }
        for member in team
            .crew()
            .roster()
            .into_iter()
            .map(|(_, member)| member)
            .chain(team.reviewers())
        {
            let task = member.task();
            if self.in_flight.contains(task)
                || self.parked.contains_key(task)
                || self.request_checking.values().any(|checking| checking.task() == task)
                || self
                    .shift_tracking
                    .gate_answer_tasks
                    .values()
                    .any(|owner| owner == task)
            {
                return Ok(Hold::Running);
            }
            match member.status() {
                TaskStatus::Running => return Ok(Hold::Running),
                TaskStatus::Paused => return Ok(Hold::Human),
                TaskStatus::Stopped => {
                    let stopped_by_human = matches!(member.idle(), None | Some(IdleCause::Stopped(StopCause::Human)));
                    let round_open = team.rounds().iter().any(|round| *round.life() == RoundLife::Open);
                    if stopped_by_human || round_open {
                        return Ok(Hold::Human);
                    }
                }
                TaskStatus::Queued => return Ok(Hold::Queued),
                TaskStatus::Waiting | TaskStatus::Questions | TaskStatus::Failed | TaskStatus::Done => {}
            }
            if let Some(run) = member.runs().last()
                && let RunState::Ended { at, end } = run.state()
                && super::super::settle::wake_time(end, *at, self.parts.settings.config.limits())
                    .map_err(|error| super::removal::internal("cannot reconstruct provider wait", &error))?
                    .is_some_and(|wake| wake > now || member.status() == TaskStatus::Queued)
            {
                // A due provider retry stays protected until the scheduler begins its next run.
                return Ok(Hold::Provider);
            }
            if self.wakes.get(task).is_some_and(|wake| *wake > now) {
                return Ok(Hold::Provider);
            }
        }
        Ok(Hold::None)
    }

    /// Persist the first refusal before notifying, so a restart cannot repeat it.
    async fn idle_refusal(&mut self, id: &TeamId, failure: Failure) -> Result<(), OwnerError> {
        let Some(team) = self.parts.state.team(id) else {
            return Ok(());
        };
        let Some(watch) = team.idle_watch() else {
            return Ok(());
        };
        if watch.refusal.is_some() {
            return Ok(());
        }
        let mut watch = watch.clone();
        let branches = super::removal::branches_of(team);
        let message = match branches {
            Ok(branches) => format!(
                "{}; branches: {}",
                failure.message,
                branches.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
            ),
            Err(error) => format!("{}; cannot list branches: {}", failure.message, error.message),
        };
        if let Err(error) = self.journal_idle(id, Outcome::Refused, &message).await {
            // The team remains intact; report journal failure while retaining the refusal in state.
            tracing::warn!(team = %id, error = %error.message, "cannot persist idle refusal history");
        }
        watch.refusal = Some(message.clone());
        if let Some(mut team) = self.parts.state.team_mut(id) {
            team.record_idle_watch(watch);
        }
        self.save().await?;
        let rendered = Variables::new()
            .with("team", id.to_string())
            .and_then(|v| v.with("reason", &message))
            .map_err(|error| super::removal::internal("cannot build idle refusal notice", &error))
            .and_then(|values| {
                self.parts
                    .texts
                    .render(HarnessPrompt::NoticeIdleRefused, &values)
                    .map_err(|error| super::removal::internal("cannot render idle refusal notice", &error))
            });
        match rendered {
            Ok(text) => {
                let (title, body) = text.split_once('\n').unwrap_or((text.as_str(), ""));
                self.deliver(title, body, "idle removal refusal").await;
            }
            Err(error) => {
                tracing::warn!(event = agent_core::log::LogEvent::NotificationFailed.as_str(), team = %id, error = %error.message, "cannot render idle refusal");
            }
        }
        Ok(())
    }
}

/// Existing states reconstruct activity from recorded runs, never daemon startup.
fn recorded_activity(team: &Team) -> Timestamp {
    team.crew()
        .roster()
        .into_iter()
        .map(|(_, member)| member)
        .chain(team.reviewers())
        .flat_map(agent_core::state::Member::runs)
        .fold(team.created_at(), |last, run| {
            last.max(run.started_at()).max(match run.state() {
                RunState::Running => run.started_at(),
                RunState::Ended { at, .. } => *at,
            })
        })
}
#[cfg(test)]
mod tests;
