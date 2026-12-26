//! `agent unhold`: the human lifts the hold a provider put on an agent, or on every agent of an account, once the cause
//! is fixed — a raised spending limit, a paid invoice. The reset the provider named may be days away, and nothing else
//! lifts the hold before it (#1203).

use agent_core::config::AccountName;
use agent_core::ids::{AgentName, TeamId};
use agent_core::log::LogEvent;
use agent_core::protocol::{Failure, FailureKind, Reply, UnholdRequest};
use agent_core::state::Timestamp;
use agent_core::status::TaskStatus;

use super::Owner;

impl Owner {
    /// Forgets the provider refusal of the agent named in `request`, or of every agent and investigator of the account
    /// named, ends that account's pause, and wakes the tasks the hold kept paused. Refused with `not_found` for a name
    /// that is neither an agent, an investigator nor an account of the configuration.
    ///
    /// # Errors
    /// [`super::OwnerError`] when the clock cannot be read or the state cannot be saved.
    pub(super) async fn unhold_request(
        &mut self,
        request: UnholdRequest,
    ) -> Result<Result<Reply, Failure>, super::OwnerError> {
        let Some((names, account)) = self.unhold_names(&request.name) else {
            return Ok(Err(Failure {
                kind: FailureKind::NotFound,
                message: format!(
                    "{} is neither an agent, an investigator nor an account of the configuration",
                    request.name
                ),
            }));
        };
        let now = Timestamp::now(&self.parts.clock)?;
        let agents: Vec<AgentName> = names
            .into_iter()
            .filter(|agent| self.parts.state.refused_at(agent, now))
            .collect();
        for agent in &agents {
            self.parts.state.record_refused_until(agent.clone(), None);
        }
        let paused = account.filter(|account| {
            self.parts
                .state
                .account_pause(account)
                .is_some_and(|pause| now < pause.until)
        });
        let account_pause_ended = paused.is_some();
        if let Some(account) = paused {
            self.resume_account(&account);
            // The tasks that pause held wake now: the pause is no longer recorded.
            self.wake_held_tasks(now);
        }
        let teams = self.wake_tasks_of(&agents, now);
        tracing::info!(
            event = LogEvent::ControlUsed.as_str(),
            action = "unhold",
            name = %request.name,
            agents = ?agents,
            account_pause_ended,
            "the human lifted a provider hold"
        );
        self.save().await?;
        for team in &teams {
            self.look_at(team);
        }
        Ok(Ok(Reply::Unheld {
            agents,
            account_pause_ended,
        }))
    }

    /// The agents and investigators `name` stands for, in name order, with the account when it names one: itself for an
    /// agent or investigator, every one of the account for an account. `None` for a name the configuration does not have.
    fn unhold_names(&self, name: &AgentName) -> Option<(Vec<AgentName>, Option<AccountName>)> {
        let config = &self.parts.settings.config;
        let investigator = config
            .investigators()
            .keys()
            .any(|known| known.as_str() == name.as_str());
        if config.agent(name).is_some() || investigator {
            return Some((vec![name.clone()], None));
        }
        let account: AccountName = name.as_str().parse().ok()?;
        if !config.accounts().contains_key(&account) {
            return None;
        }
        let mut names: Vec<AgentName> = config
            .agents()
            .keys()
            .cloned()
            .chain(config.investigators().keys().map(AgentName::from))
            .filter(|agent| config.account_of(agent) == Some(&account))
            .collect();
        names.sort();
        Some((names, Some(account)))
    }

    /// Wakes now the paused tasks of `agents`, which waited for the return their provider named, and returns their
    /// teams.
    fn wake_tasks_of(&mut self, agents: &[AgentName], now: Timestamp) -> Vec<TeamId> {
        let mut woken = Vec::new();
        for team in self.parts.state.teams() {
            for (_, member) in team.crew().roster() {
                if member.status() == TaskStatus::Paused && agents.contains(&member.agent().agent_name()) {
                    woken.push((team.id().clone(), member.task().clone()));
                }
            }
        }
        let mut teams = Vec::new();
        for (team, task) in woken {
            if self.wakes.get(&task).is_some_and(|at| *at > now) {
                self.wakes.insert(task, now);
            }
            if !teams.contains(&team) {
                teams.push(team);
            }
        }
        teams
    }
}
