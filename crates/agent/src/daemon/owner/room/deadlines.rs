//! The owner's judgement of open supervisor proposals at their deadlines: an unresolved one is told to the human once.
use agent_core::decide::agreement;
use agent_core::log::LogEvent;
use agent_core::prompt::{HarnessPrompt, Variables, VariablesError};
use agent_core::state::{Proposal, Timestamp};
use agent_runtime::harness_prompts::RenderTextError;
use agent_runtime::process::error_chain;

use super::voting::vote_line;
use super::{Owner, OwnerError};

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

    /// Saves that `proposal` was announced, then sends the human its notice.
    ///
    /// The announcement is saved before the notice is sent, so a restart does not send it again; a notice that cannot be
    /// written leaves the proposal open, and it is judged again at the next tick.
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
        let previous = self.parts.state.proposal_escalations().to_vec();
        let mut announced = previous.clone();
        announced.push(proposal.id.clone());
        self.parts.state.set_proposal_escalations(announced);
        if let Err(error) = self.save().await {
            self.parts.state.set_proposal_escalations(previous);
            return Err(error);
        }
        self.deliver(&title, &body, "proposal notice").await;
        Ok(())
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
