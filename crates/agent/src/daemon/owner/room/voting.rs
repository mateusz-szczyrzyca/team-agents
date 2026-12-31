//! Authenticated votes are saved before decisions execute; hidden votes never leave the owner.
use super::actions::{BoundedCount, MAX_PROPOSAL_BYTES, RETAINED_BUDGET_BYTES};
use super::{Client, Failure, FailureKind, Owner, OwnerError, Reply, RoomAuthor, Timestamp, refused};
use agent_core::decide::control::{Authority, supervisor_may};
use agent_core::protocol::{Command, ProposalView};
use agent_core::state::{Proposal, ProposalId, RoomText, Vote};

/// Human votes are terminal decisions; older proposal records without one remain open.
fn resolved(proposal: &Proposal) -> bool {
    proposal
        .votes
        .iter()
        .any(|vote| matches!(vote.by, RoomAuthor::Human { .. }))
}

/// Largest unredacted byte length of one resolution room entry, leaving headroom below the 16 KiB room text limit.
const MAX_RESOLUTION_ENTRY_BYTES: usize = 16 * 1024 - 384;

/// Formats one vote as its author, side and debug-quoted reason so quotes and separators stay unambiguous.
fn vote_line(vote: &Vote) -> String {
    let side = if vote.yes { "yes" } else { "no" };
    format!("{} {side} {:?}", String::from(vote.by.clone()), vote.reason.as_str())
}

/// Splits resolution text into room-sized pieces on character boundaries without losing any character.
fn room_chunks(text: &str) -> Result<Vec<RoomText>, agent_core::state::InvalidRoomText> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut bytes = 0usize;
    for character in text.chars() {
        let size = character.len_utf8();
        if bytes.saturating_add(size) > MAX_RESOLUTION_ENTRY_BYTES && !current.is_empty() {
            chunks.push(RoomText::try_from(std::mem::take(&mut current))?);
            bytes = 0;
        }
        current.push(character);
        bytes = bytes.saturating_add(size);
    }
    if !current.is_empty() {
        chunks.push(RoomText::try_from(current)?);
    }
    Ok(chunks)
}

/// A recorded vote either completes here or hands one approved request back to normal dispatch.
pub(in crate::daemon::owner) enum Voted {
    /// A supervisor vote or human rejection has no command to execute.
    Recorded,
    /// Execute under the original proposer's authority after rechecking permissions and targets.
    Execute(Box<Command>, Authority),
}

/// What a request becomes after the proposal commands: a reply to deliver, or a request to dispatch.
#[derive(Debug)]
pub(in crate::daemon::owner) enum Routed {
    /// The request is finished and its reply is ready.
    Answered(Result<Reply, Failure>),
    /// Dispatch this request under this authority; the proposer's authority for an approved proposal.
    Dispatch(Box<Command>, Authority),
}

impl Owner {
    /// Resolves identity from credentials, never from request payloads.
    fn voting_author(&self, client: &Client, authority: &Authority) -> Result<RoomAuthor, Failure> {
        match authority {
            Authority::Owner => Ok(RoomAuthor::Human {
                login: match client {
                    Client::Dashboard { login } => Some(login.clone()),
                    Client::Cli | Client::Run { .. } => None,
                },
            }),
            Authority::Supervisor { name } if self.parts.settings.config.supervisors().contains_key(name) => {
                Ok(RoomAuthor::Supervisor(name.clone()))
            }
            // `Authority` is `#[non_exhaustive]` in agent-core, so a wildcard is the only form rustc accepts here;
            // every other authority, including a supervisor that is no longer configured, is refused.
            _ => Err(refused("voting requires the owner or a configured supervisor")),
        }
    }

    /// Filters the complete serialized record, including reasons, before replying.
    pub(in crate::daemon::owner) fn proposals_reply(
        &self,
        client: &Client,
        authority: &Authority,
    ) -> Result<Reply, Failure> {
        let author = self.voting_author(client, authority)?;
        let proposals = self
            .parts
            .state
            .proposals()
            .iter()
            .map(|saved| {
                let resolved = resolved(saved);
                let missing = self
                    .parts
                    .settings
                    .config
                    .supervisors()
                    .keys()
                    .filter(|name| {
                        !saved
                            .votes
                            .iter()
                            .any(|vote| vote.by == RoomAuthor::Supervisor((*name).clone()))
                    })
                    .count();
                let mut proposal = saved.clone();
                if !resolved && matches!(author, RoomAuthor::Supervisor(_)) {
                    proposal.votes.retain(|vote| vote.by == author);
                }
                ProposalView {
                    proposal,
                    missing,
                    resolved,
                }
            })
            .collect();
        Ok(Reply::Proposals { proposals })
    }

    /// Records the outcome and every vote with its reason, putting the outcome and the human's vote first.
    ///
    /// The human's vote is already saved when this runs: a failed room entry is a logged side effect so the
    /// committed decision still completes.
    async fn record_proposal_resolution(&mut self, id: &ProposalId, outcome: &str, votes: &[Vote]) {
        let human = votes.iter().find(|vote| matches!(vote.by, RoomAuthor::Human { .. }));
        let mut lines = Vec::with_capacity(votes.len().saturating_add(1));
        match human {
            Some(vote) => lines.push(format!("{outcome}; {}", vote_line(vote))),
            None => lines.push(outcome.to_owned()),
        }
        for vote in votes.iter().filter(|vote| !matches!(vote.by, RoomAuthor::Human { .. })) {
            lines.push(format!("proposal {id} vote {}", vote_line(vote)));
        }
        for line in lines {
            let chunks = match room_chunks(&line) {
                Ok(chunks) => chunks,
                Err(error) => {
                    tracing::warn!(
                        proposal = %id,
                        error = %error,
                        "the proposal resolution cannot be written to the room; the decision still completes"
                    );
                    continue;
                }
            };
            for chunk in chunks {
                match self.record_room_action_text(chunk).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(failure)) => tracing::warn!(
                        proposal = %id,
                        message = %failure.message,
                        "the proposal resolution cannot be written to the room; the decision still completes"
                    ),
                    Err(error) => tracing::warn!(
                        proposal = %id,
                        error = %agent_runtime::process::error_chain(&error),
                        "the proposal resolution cannot be written to the room; the decision still completes"
                    ),
                }
            }
        }
    }

    /// Saves one bounded vote atomically before a human-approved command can run.
    pub(in crate::daemon::owner) async fn vote_request(
        &mut self,
        client: &Client,
        authority: &Authority,
        id: ProposalId,
        yes: bool,
        reason: RoomText,
    ) -> Result<Result<Voted, Failure>, OwnerError> {
        let author = match self.voting_author(client, authority) {
            Ok(author) => author,
            Err(failure) => return Ok(Err(failure)),
        };
        let Some(saved) = self.parts.state.proposals().iter().find(|p| p.id == id) else {
            return Ok(Err(refused("unknown proposal")));
        };
        if resolved(saved) {
            return Ok(Err(refused("proposal is already resolved")));
        }
        if author == RoomAuthor::Supervisor(saved.by.clone()) {
            return Ok(Err(refused("the proposer cannot vote on its own proposal")));
        }
        if saved.votes.iter().any(|vote| vote.by == author) {
            return Ok(Err(refused("this supervisor already voted")));
        }
        let vote = Vote {
            by: author,
            yes,
            reason: self
                .history
                .bounded_room_text(reason.as_str())
                .map_err(agent_runtime::history::RoomAppendError::from)?,
            at: Timestamp::now(&self.parts.clock)?,
        };
        let human = matches!(vote.by, RoomAuthor::Human { .. });
        // A human's decision may use the reserve kept from proposals and supervisor votes; those stay inside the
        // retained budget. The reserve is shared by all human decisions, so a decision is refused once the budget is full.
        let limit = if human {
            MAX_PROPOSAL_BYTES
        } else {
            RETAINED_BUDGET_BYTES
        };
        let mut counter = BoundedCount::new(limit);
        if let Err(error) = serde_json::to_writer_pretty(&mut counter, &(self.parts.state.proposals(), &vote)) {
            return Ok(Err(refused(format!("retained proposal byte limit reached: {error}"))));
        }
        let approving = human && yes;
        // A human decision's room entry is preflighted before the vote resolves; a later write failure is a side effect.
        if human && let Err(failure) = self.check_room_action() {
            return Ok(Err(failure));
        }
        let previous = self.parts.state.proposals().to_vec();
        let mut proposals = previous.clone();
        let Some(proposal) = proposals.iter_mut().find(|p| p.id == id) else {
            return Ok(Err(refused("unknown proposal")));
        };
        proposal.votes.push(vote);
        let votes = proposal.votes.clone();
        let approved = if approving {
            Some((proposal.command.clone(), proposal.by.clone()))
        } else {
            None
        };
        self.parts.state.set_proposals(proposals);
        if let Err(error) = self.save().await {
            self.parts.state.set_proposals(previous);
            return Err(error);
        }
        let Some((command, name)) = approved else {
            if human {
                let outcome = format!("proposal {id} rejected by the human");
                self.record_proposal_resolution(&id, &outcome, &votes).await;
            }
            return Ok(Ok(Voted::Recorded));
        };
        let allowed = self
            .parts
            .settings
            .config
            .supervisors()
            .get(&name)
            .is_some_and(|config| supervisor_may(&command, &config.permissions));
        if !allowed || !self.proposal_target_exists(&command) {
            let outcome = format!("proposal {id} dropped: permission or target is no longer available");
            self.record_proposal_resolution(&id, &outcome, &votes).await;
            return Ok(Err(refused(
                "proposal dropped: permission or target is no longer available",
            )));
        }
        let outcome = format!(
            "proposal {id} approved by the human; executing {} as {name}",
            command.name()
        );
        self.record_proposal_resolution(&id, &outcome, &votes).await;
        Ok(Ok(Voted::Execute(Box::new(command), Authority::Supervisor { name })))
    }

    /// Answers the proposal commands; every other request is handed back for dispatch unchanged.
    ///
    /// A vote that cannot be saved is answered as an internal failure, so routing itself never fails.
    pub(in crate::daemon::owner) async fn route_proposal(
        &mut self,
        client: &Client,
        command: Command,
        authority: Authority,
    ) -> Routed {
        match command {
            Command::Proposals => Routed::Answered(self.proposals_reply(client, &authority)),
            Command::Vote { proposal, yes, reason } => {
                let voted = self.vote_request(client, &authority, proposal, yes, reason).await;
                let voted = voted
                    .map_err(|error| Failure {
                        kind: FailureKind::Internal,
                        message: agent_runtime::process::error_chain(&error),
                    })
                    .and_then(|result| result);
                match voted {
                    Ok(Voted::Execute(command, authority)) => Routed::Dispatch(command, authority),
                    Ok(Voted::Recorded) => Routed::Answered(Ok(Reply::Applied { tasks: Vec::new() })),
                    Err(failure) => Routed::Answered(Err(failure)),
                }
            }
            command => Routed::Dispatch(Box::new(command), authority),
        }
    }
}
