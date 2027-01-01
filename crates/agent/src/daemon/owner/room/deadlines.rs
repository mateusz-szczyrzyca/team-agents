//! The owner's judgement of open supervisor proposals at their deadlines: an unresolved one is told to the human once.
use agent_core::decide::agreement;
use agent_core::log::LogEvent;
use agent_core::prompt::{HarnessPrompt, Variables, VariablesError};
use agent_core::state::{Proposal, ProposalId, Timestamp};
use agent_runtime::harness_prompts::RenderTextError;
use agent_runtime::process::error_chain;

use super::voting::vote_line;
use super::{Owner, OwnerError};
use crate::daemon::owner::disk::NotDelivered;

/// Why the human's notice of an unresolved proposal cannot be written.
#[derive(Debug, thiserror::Error)]
enum NoticeError {
    /// The values of the notice's template are not valid.
    #[error("cannot build the variables of the proposal notice")]
    Variables(#[source] VariablesError),
    /// The notice's template cannot be rendered with its values.
    #[error("cannot render the proposal notice")]
    Render(#[source] RenderTextError),
}

impl Owner {
    /// Judges every open proposal at `now` and tells the human about the unresolved ones, once each.
    ///
    /// A proposal is open until a human's decision or a recorded settlement ends it. Only an unresolved outcome is
    /// acted on here: a run or a drop at the deadline is left to the request dispatch of the owner.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved; the proposal is then judged again at the next tick.
    pub(in crate::daemon::owner) async fn expire_proposals(&mut self, now: Timestamp) -> Result<(), OwnerError> {
        let announced = self.parts.state.proposal_escalations().to_vec();
        let unresolved: Vec<Proposal> = self
            .parts
            .state
            .proposals()
            .iter()
            .filter(|proposal| !self.settled(proposal) && !announced.contains(&proposal.id))
            .filter(|proposal| self.verdict(proposal, None, now) == agreement::Outcome::Unresolved)
            .cloned()
            .collect();
        for proposal in &unresolved {
            self.announce_unresolved(proposal).await?;
        }
        Ok(())
    }

    /// Sends the human the notice of `proposal`, then records that it was announced.
    ///
    /// The notice goes first: a notice that cannot be written is not announced, so the next judgement sends it. The
    /// announcement is saved right after, so a restart does not send it again. When that save fails the announcement
    /// stays in memory, and the next save of the state writes it: this process does not send the notice twice.
    async fn announce_unresolved(&mut self, proposal: &Proposal) -> Result<(), OwnerError> {
        let (title, body) = match self.unresolved_notice(proposal) {
            Ok(notice) => notice,
            Err(error) => {
                tracing::warn!(
                    event = LogEvent::NotificationFailed.as_str(),
                    proposal = %proposal.id,
                    error = %error_chain(&error),
                    "the notice of an unresolved proposal cannot be written"
                );
                return Ok(());
            }
        };
        match self.try_deliver(&title, &body, "proposal notice").await {
            Ok(()) => {}
            // The cause was logged where it happened: the proposal stays open and is judged again at the next tick.
            Err(NotDelivered) => return Ok(()),
        }
        let mut announced = self.parts.state.proposal_escalations().to_vec();
        announced.push(proposal.id.clone());
        self.parts.state.set_proposal_escalations(announced);
        self.save().await?;
        self.record_handoff(&proposal.id).await;
        Ok(())
    }

    /// Records in the room that `id` waits for the human. The entry names no vote: the votes of an open proposal are
    /// blind to the supervisors, who read the room. A room entry that cannot be written is logged: the notice was sent.
    async fn record_handoff(&mut self, id: &ProposalId) {
        let text = format!("proposal {id} waits for the human: the supervisors did not agree by its deadline");
        match self.record_room_action(&text).await {
            Ok(Ok(_)) => {}
            Ok(Err(failure)) => tracing::warn!(
                proposal = %id,
                message = %failure.message,
                "the handoff cannot be written to the room; the human was notified"
            ),
            Err(error) => tracing::warn!(
                proposal = %id,
                error = %error_chain(&error),
                "the handoff cannot be written to the room; the human was notified"
            ),
        }
    }

    /// The title and the body of the human's notice of an unresolved `proposal`: the first line of the rendered text is
    /// its title, and the body names every vote with its reason and the command to decide.
    fn unresolved_notice(&self, proposal: &Proposal) -> Result<(String, String), NoticeError> {
        let votes = if proposal.votes.is_empty() {
            "none".to_owned()
        } else {
            proposal
                .votes
                .iter()
                .map(|vote| format!("- {}", vote_line(vote)))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let values = [
            ("proposal", proposal.id.to_string()),
            ("by", proposal.by.to_string()),
            ("command", proposal.command.name().to_owned()),
            ("reason", proposal.reason.as_str().to_owned()),
            ("votes", votes),
        ]
        .into_iter()
        .try_fold(Variables::new(), |values, (name, value)| values.with(name, value))
        .map_err(NoticeError::Variables)?;
        let rendered = self
            .parts
            .texts
            .render(HarnessPrompt::NoticeProposalUnresolved, &values)
            .map_err(NoticeError::Render)?;
        let (title, body) = rendered.split_once('\n').unwrap_or((rendered.as_str(), ""));
        Ok((title.trim().to_owned(), body.trim().to_owned()))
    }
}
