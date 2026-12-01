//! Reconcile exact task trades without treating them as member replacements.
use super::Owner;
use agent_core::ids::{AgentName, TeamId};
use agent_core::kinds::Role;
use agent_core::state::Team;

/// Both holders remain in the team's coordinator/member roster on distinct tasks.
pub(super) fn is_trade(team: &Team, from: &AgentName, to: &AgentName) -> bool {
    let roster = team.crew().roster();
    let holder = |name: &AgentName| {
        roster
            .iter()
            .find(|(role, member)| {
                matches!(role, Role::Coordinator | Role::Member) && member.agent().agent_name() == *name
            })
            .map(|(_, member)| member.task())
    };
    matches!((holder(from), holder(to)), (Some(a), Some(b)) if a != b)
}

impl Owner {
    /// Trades only exact crossed pairs, leaving all other bus differences alone. A solo team is never on the bus, so it
    /// has nothing to trade and the bus is not asked about it.
    ///
    /// # Errors
    /// Returns the bus error when reading a team or trading one of its pairs fails.
    pub(super) async fn trade_bus_records(
        &self,
        team_id: &TeamId,
    ) -> Result<(), agent_runtime::agentbus::AgentBusError> {
        let Some(team) = self.parts.state.team(team_id) else {
            return Ok(());
        };
        if team.crew().coordinator().is_none() {
            return Ok(());
        }
        let on_bus = self.parts.bus.team_get(team_id).await?;
        let daemon = team
            .crew()
            .roster()
            .into_iter()
            .map(|(_, member)| (member.agent().agent_name(), member.task().clone()))
            .collect();
        let bus = on_bus
            .members
            .into_iter()
            .map(|(name, member)| (name, member.task))
            .collect();
        for (a, b) in agent_core::decide::bus_records::trades(&daemon, &bus) {
            self.parts.bus.team_trade(team_id, &a, &b).await?;
            tracing::info!(event = agent_core::log::LogEvent::MembersTraded.as_str(), team = %team_id, a = %a, b = %b,
                "reconciled crossed bus task bindings");
        }
        Ok(())
    }
}
