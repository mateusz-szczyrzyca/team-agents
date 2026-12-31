//! Authenticated votes are saved before decisions execute; hidden votes never leave the owner.
use super::actions::{BoundedCount, MAX_PROPOSAL_BYTES, RETAINED_BUDGET_BYTES};
use super::{Client, Failure, FailureKind, Owner, OwnerError, Reply, RoomAuthor, Timestamp, refused};
use agent_core::config::{Agreement as ConfiguredAgreement, SupervisorName};
use agent_core::decide::agreement::{self, Ballot, Voter};
use agent_core::decide::control::{Authority, supervisor_may};
use agent_core::protocol::{Command, ProposalView};
use agent_core::state::{Proposal, ProposalId, RoomText, Vote};

/// A recorded vote either completes here or hands one approved request back to normal dispatch.
pub(in crate::daemon::owner) enum Voted {
    /// A supervisor vote or human rejection has no command to execute.
    Recorded,
    /// Execute under the original proposer's authority after rechecking permissions and targets.
    Execute(Box<Command>, Authority),
}

/// The rule of the configured agreement, in the terms of the pure rules of `decide::agreement`.
fn rule_of(configured: ConfiguredAgreement) -> agreement::Agreement {
    match configured {
        ConfiguredAgreement::Lead => agreement::Agreement::Lead,
        ConfiguredAgreement::ConsensusOrHuman => agreement::Agreement::ConsensusOrHuman,
        ConfiguredAgreement::Majority => agreement::Agreement::Majority,
    }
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
    /// Whether the votes already agree on `proposal` under the configured rule, so that it runs now.
    ///
    /// `extra` is a vote being cast and not saved yet. The rule is judged at the opening of the proposal, so only the
    /// votes count here: a proposal still waiting for its objection time is not agreed yet.
    fn agreed(&self, proposal: &Proposal, extra: Option<&Vote>) -> bool {
        let settings = self.parts.settings.config.supervision();
        let supervisors: Vec<SupervisorName> = self.parts.settings.config.supervisors().keys().cloned().collect();
        let Some(lead) = supervisors.first() else {
            return false;
        };
        let mut ballots = Vec::new();
        for vote in proposal.votes.iter().chain(extra) {
            let voter = match &vote.by {
                RoomAuthor::Human { .. } => Voter::Human,
                RoomAuthor::Supervisor(name) => Voter::Supervisor(name.clone()),
                // The daemon never votes: its entries count for nothing.
                RoomAuthor::Daemon => continue,
            };
            let vote = if vote.yes {
                agreement::Vote::Yes
            } else {
                agreement::Vote::No
            };
            ballots.push(Ballot { voter, vote });
        }
        let input = agreement::Input {
            supervisors: &supervisors,
            proposer: &proposal.by,
            lead,
            votes: &ballots,
            opened_at: proposal.at,
            objection_minutes: settings.objection_minutes(),
            now: proposal.at,
        };
        agreement::decide(rule_of(settings.agreement()), &input) == agreement::Outcome::Run
    }

    /// A human's decision or an agreement settles a proposal: no further vote is taken on it.
    ///
    /// Older proposal records without a human decision or an agreement remain open.
    fn settled(&self, proposal: &Proposal) -> bool {
        proposal
            .votes
            .iter()
            .any(|vote| matches!(vote.by, RoomAuthor::Human { .. }))
            || self.agreed(proposal, None)
    }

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
                let resolved = self.settled(saved);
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
        if self.settled(saved) {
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
        // A human's yes runs the proposal; so does a supervisor's vote that completes the agreement.
        let agreed = !human && self.agreed(saved, Some(&vote));
        let runs = (human && yes) || agreed;
        // A run records its outcome in the room; a room that cannot take it refuses before the vote resolves.
        if runs && let Err(failure) = self.check_room_action() {
            return Ok(Err(failure));
        }
        let previous = self.parts.state.proposals().to_vec();
        let mut proposals = previous.clone();
        let Some(proposal) = proposals.iter_mut().find(|p| p.id == id) else {
            return Ok(Err(refused("unknown proposal")));
        };
        proposal.votes.push(vote);
        let how = if human {
            "approved by the human"
        } else {
            "agreed by the supervisors"
        };
        let approved = if runs {
            Some((proposal.command.clone(), proposal.by.clone(), how))
        } else {
            None
        };
        self.parts.state.set_proposals(proposals);
        if let Err(error) = self.save().await {
            self.parts.state.set_proposals(previous);
            return Err(error);
        }
        let Some((command, name, how)) = approved else {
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
            if let Err(failure) = self
                .record_room_action(&format!(
                    "proposal {id} dropped: permission or target is no longer available"
                ))
                .await?
            {
                return Ok(Err(failure));
            }
            return Ok(Err(refused(
                "proposal dropped: permission or target is no longer available",
            )));
        }
        if let Err(failure) = self
            .record_room_action(&format!("proposal {id} {how}; executing {} as {name}", command.name()))
            .await?
        {
            return Ok(Err(failure));
        }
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
