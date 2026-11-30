//! Durable delivery of investigation answers and failure notices.

use super::{LogEvent, Outgoing, Owner, OwnerError, Recipient, TeamPrompt, Variables};
use agent_core::state::{DeliveryNotice, PendingInvestigationDelivery};
use agent_runtime::agentbus::{AgentBusError, FailureClass, Investigation};

/// Whether the bus rejected a message on domain grounds.
pub(super) fn is_refusal(error: &AgentBusError) -> bool {
    match error {
        AgentBusError::Failed { class, .. } => match class {
            FailureClass::InvalidArgument
            | FailureClass::NotFound
            | FailureClass::NotInTeam
            | FailureClass::Permission
            | FailureClass::Conflict
            | FailureClass::InvalidState => true,
            FailureClass::Storage | FailureClass::UnknownTool | FailureClass::Process | FailureClass::Unclassified => {
                false
            }
        },
        AgentBusError::Run { .. }
        | AgentBusError::Killed { .. }
        | AgentBusError::OutputTooLong { .. }
        | AgentBusError::NotUtf8 { .. }
        | AgentBusError::Decode { .. }
        | AgentBusError::FindingTime { .. }
        | AgentBusError::Unexpected { .. } => false,
    }
}

impl Owner {
    /// Saves a refused notice before allowing investigation settlement to finish.
    ///
    /// # Errors
    /// Returns [`OwnerError`] if the sender is invalid or the pending entry cannot be saved.
    pub(super) async fn defer_investigation_delivery(
        &mut self,
        req: &Investigation,
        located: &super::Located,
        notice: DeliveryNotice,
        error: &AgentBusError,
    ) -> Result<(), OwnerError> {
        let pending = PendingInvestigationDelivery {
            team: located.team.clone(),
            id: req.id,
            from_task: req.from_task.clone(),
            from_agent: req.from_agent.clone(),
            investigator: located.agent.parse()?,
            notice,
        };
        self.parts.state.record_pending_investigation_delivery(pending.clone());
        self.save().await?;
        self.warn_investigation_delivery(&pending, error);
        Ok(())
    }

    /// Warns once per entry per daemon lifetime, including across different retry errors.
    fn warn_investigation_delivery(&mut self, pending: &PendingInvestigationDelivery, error: &impl std::fmt::Debug) {
        if self
            .warned_investigation_deliveries
            .insert((pending.team.clone(), pending.id))
        {
            tracing::warn!(event = LogEvent::InvestigationUndelivered.as_str(),
                team = %pending.team, id = %pending.id, to_task = %pending.from_task, error = ?error);
        }
    }

    /// Retries durable investigation notices without propagating bus failures.
    ///
    /// # Errors
    /// Returns [`OwnerError`] if removing a completed delivery cannot be saved.
    pub(super) async fn try_pending_investigation_deliveries(&mut self) -> Result<(), OwnerError> {
        let pending: Vec<_> = self
            .parts
            .state
            .pending_investigation_deliveries()
            .iter()
            .cloned()
            .collect();
        for delivery in pending {
            if self.is_investigation_requester_live(&delivery.from_task) {
                let answer = match &delivery.notice {
                    DeliveryNotice::Answer { file } => match tokio::fs::read_to_string(file).await {
                        Ok(answer) => answer,
                        Err(error) => {
                            self.warn_investigation_delivery(&delivery, &error);
                            continue;
                        }
                    },
                    DeliveryNotice::Failed { .. } => String::new(),
                };
                if let Err(error) = self.send_pending_investigation_delivery(&delivery, &answer).await {
                    self.warn_investigation_delivery(&delivery, &error);
                    continue;
                }
                match &delivery.notice {
                    DeliveryNotice::Answer { .. } => tracing::info!(
                        event = LogEvent::InvestigationAnswered.as_str(), team = %delivery.team,
                        id = %delivery.id, investigator = %delivery.investigator, chars = answer.chars().count()),
                    DeliveryNotice::Failed { reason } => tracing::info!(
                        event = LogEvent::InvestigationFailed.as_str(), team = %delivery.team,
                        id = %delivery.id, reason = %reason),
                }
            } else {
                tracing::warn!(event = LogEvent::InvestigationUndelivered.as_str(),
                    team = %delivery.team, id = %delivery.id, to_task = %delivery.from_task, dropped = true);
            }
            self.parts.state.remove_pending_investigation_delivery(&delivery);
            self.save().await?;
            self.warned_investigation_deliveries
                .remove(&(delivery.team, delivery.id));
        }
        Ok(())
    }

    /// Renders the persisted notice and sends it to the requester's current holder.
    ///
    /// # Errors
    /// Returns [`OwnerError::Variable`] for invalid prompt variables,
    /// [`OwnerError::TeamText`] if rendering fails, [`OwnerError::Name`] if the
    /// current recipient's agent name is invalid, or [`OwnerError::Bus`] if sending fails.
    async fn send_pending_investigation_delivery(
        &mut self,
        pending: &PendingInvestigationDelivery,
        answer: &str,
    ) -> Result<(), OwnerError> {
        let values = Variables::new().with("investigation_id", pending.id.to_string())?;
        let (prompt, values) = match &pending.notice {
            DeliveryNotice::Answer { file } => (
                TeamPrompt::InvestigationAnswer,
                values
                    .with("investigator", pending.investigator.as_str())?
                    .with("file", file.display().to_string())?
                    .with("answer", answer)?,
            ),
            DeliveryNotice::Failed { reason } => {
                (TeamPrompt::InvestigationFailed, values.with("reason", reason.as_str())?)
            }
        };
        let text = self.parts.team_texts.render(prompt, &values)?;
        let to = Recipient::Task {
            agent: self.holder_or(&pending.from_task, &pending.from_agent)?,
            task: pending.from_task.clone(),
        };
        self.parts
            .bus
            .send(&pending.investigator, &to, &Outgoing::Chat { text })
            .await
            .map_err(|source| OwnerError::Bus { source })?;
        self.note_message_to(&pending.from_task);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
