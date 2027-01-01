//! Authenticated votes are saved before decisions execute; hidden votes never leave the owner.
use super::actions::{BoundedCount, MAX_PROPOSAL_BYTES, RETAINED_BUDGET_BYTES};
use super::{Client, Failure, FailureKind, Owner, OwnerError, Reply, RoomAuthor, Timestamp, refused};
use crate::daemon::owner::Message;
use agent_core::config::{Agreement as ConfiguredAgreement, SupervisorName};
use agent_core::decide::agreement::{self, Ballot, Voter};
use agent_core::decide::control::{Authority, supervisor_may};
use agent_core::log::LogEvent;
use agent_core::protocol::{Command, ProposalView};
use agent_core::state::{Proposal, ProposalId, ProposalSettlement, RoomText, Settlement, Vote};
use tokio::sync::oneshot;

/// Largest unredacted byte length of one resolution room entry, leaving headroom below the 16 KiB room text limit.
const MAX_RESOLUTION_ENTRY_BYTES: usize = 16 * 1024 - 384;

/// The name a vote is logged under: the supervisor's name, or `human` for the human's vote.
fn voter_label(author: &RoomAuthor) -> String {
    match author {
        RoomAuthor::Supervisor(name) => name.to_string(),
        RoomAuthor::Human { .. } => "human".to_owned(),
        RoomAuthor::Daemon => "daemon".to_owned(),
    }
}

/// Logs a saved vote on an open proposal without its voter and side: every supervisor reads the history, so they
/// stay hidden until the proposal is resolved.
fn log_open_vote(id: &ProposalId) {
    tracing::info!(
        event = LogEvent::ProposalVoted.as_str(),
        proposal = %id,
        "a vote on an open proposal was recorded; its voter and side stay hidden until it is resolved"
    );
}

/// Logs a vote with its voter and side: the human's vote, or a vote that resolves the proposal.
///
/// The history cannot retract a row, so this is called only once the vote is kept: a resolving vote whose room entry
/// fails is undone, and its voter and side must never reach the history.
fn log_revealed_vote(id: &ProposalId, vote: &Vote) {
    tracing::info!(
        event = LogEvent::ProposalVoted.as_str(),
        proposal = %id,
        by = %voter_label(&vote.by),
        yes = vote.yes,
        "a vote on a proposal was recorded"
    );
}

/// How a proposal was settled; the `outcome` field of `proposal_resolved` is its [`ResolvedOutcome::as_str`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResolvedOutcome {
    /// The proposal's command ran, as the proposer's request.
    Run,
    /// The human rejected the proposal.
    Rejected,
    /// The proposal did not run: its target, its proposer's permission, or its proposer or lead as a configured
    /// supervisor was gone when it was to run.
    Dropped,
}

impl ResolvedOutcome {
    /// The value of the `outcome` field in the log and the history (`run`, `rejected` or `dropped`).
    fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Rejected => "rejected",
            Self::Dropped => "dropped",
        }
    }
}

/// Logs the settlement of `id` as `proposal_resolved`. Called only after the outcome is recorded, so the event never
/// names a run or a drop that was undone.
fn log_resolved(id: &ProposalId, outcome: ResolvedOutcome) {
    tracing::info!(
        event = LogEvent::ProposalResolved.as_str(),
        proposal = %id,
        outcome = outcome.as_str(),
        "a proposal was resolved"
    );
}

/// Formats one vote as its author, side and debug-quoted reason so quotes and separators stay unambiguous.
pub(super) fn vote_line(vote: &Vote) -> String {
    format!("{} {:?}", vote_prefix(vote), vote.reason.as_str())
}

/// The author and the side of one vote: the start of its line, before the quoted reason.
pub(super) fn vote_prefix(vote: &Vote) -> String {
    let side = if vote.yes { "yes" } else { "no" };
    format!("{} {side}", String::from(vote.by.clone()))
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

/// The rule of the configured agreement, in the terms of the pure rules of `decide::agreement`.
fn rule_of(configured: ConfiguredAgreement) -> agreement::Agreement {
    match configured {
        ConfiguredAgreement::Lead => agreement::Agreement::Lead,
        ConfiguredAgreement::ConsensusOrHuman => agreement::Agreement::ConsensusOrHuman,
        ConfiguredAgreement::Majority => agreement::Agreement::Majority,
    }
}

/// What a saved vote leads to: nothing more, a run as the proposer asked, or a drop with the reason for the room.
enum Next {
    /// The vote is only recorded.
    Record,
    /// The proposal runs as its proposer asked; `how` says who approved it, for the room.
    Run {
        /// The command the proposal offers.
        command: Box<Command>,
        /// The proposer, whose authority the command runs under.
        proposer: SupervisorName,
        /// Who approved the run, in words for the room.
        how: &'static str,
    },
    /// The proposal is dropped; `reason` is what the room and the refusal say.
    Drop {
        /// Why the proposal cannot run, in words for the room.
        reason: &'static str,
    },
}

/// The proposals and settlements as they were before a vote was saved: restored when the vote's room entry is not written.
#[derive(Debug)]
struct Previous {
    /// The proposal the vote was cast on; named in the room entry that records the undo.
    id: ProposalId,
    /// The proposals before the vote, with their votes.
    proposals: Vec<Proposal>,
    /// The settlements before the vote; a run or drop that is not recorded must not stay settled.
    settlements: Vec<ProposalSettlement>,
}

impl Previous {
    /// Keeps the proposals and settlements of a state as they were before a vote on `id` was saved.
    fn new(id: ProposalId, proposals: Vec<Proposal>, settlements: Vec<ProposalSettlement>) -> Self {
        Self {
            id,
            proposals,
            settlements,
        }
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
    /// The verdict of the configured rule on `proposal` as its votes stand at `now`; `extra` is a vote being cast and
    /// not saved yet. A vote is judged at the opening of the proposal, where the deadline is still open, so only the
    /// votes count there; the owner's deadline judges at the current time, when the objection time may have passed.
    /// `lead_at` is the time the lead is read at: the time of the vote, or the opening of the proposal at its deadline,
    /// so the lead that rotates with `lead_hours` is the one who was in charge when the proposal was made.
    ///
    /// # Errors
    /// [`OwnerError::Clock`] when the daemon's start is outside the range of a timestamp.
    pub(super) fn verdict(
        &self,
        proposal: &Proposal,
        extra: Option<&Vote>,
        now: Timestamp,
        lead_at: Timestamp,
    ) -> Result<agreement::Outcome, OwnerError> {
        let settings = self.parts.settings.config.supervision();
        let supervisors = self.parts.settings.config.supervisor_order();
        // The lead rotates from the daemon's start, as the turn order does. With no supervisor configured the proposer
        // stands in as lead: it is not configured either, so `decide` drops the proposal.
        let since = Timestamp::from_utc(self.started_at)?;
        let lead = if supervisors.is_empty() {
            &proposal.by
        } else {
            match agreement::current_lead(supervisors, settings.lead_hours(), since, lead_at) {
                Some(lead) => lead,
                // The rotation count does not fit a usize: no lead can be named, so the proposal is left to the human.
                None => return Ok(agreement::Outcome::Unresolved),
            }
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
            supervisors,
            proposer: &proposal.by,
            lead,
            votes: &ballots,
            opened_at: proposal.at,
            objection_minutes: settings.objection_minutes(),
            now,
        };
        Ok(agreement::decide(rule_of(settings.agreement()), &input))
    }

    /// Whether `proposal` may run now: its proposer still holds the permission and its target still exists.
    fn proposal_may_run(&self, proposal: &Proposal) -> bool {
        let allowed = self
            .parts
            .settings
            .config
            .supervisors()
            .get(&proposal.by)
            .is_some_and(|config| supervisor_may(&proposal.command, &config.permissions));
        allowed && self.proposal_target_exists(&proposal.command)
    }

    /// A human's decision or a recorded settlement ends a proposal: no further vote is taken on it.
    ///
    /// The settlement is the one saved when the proposal ran or was dropped, so a later change of the configuration
    /// neither reopens it nor settles it again. Proposals saved before settlements stay open until a decision.
    pub(super) fn settled(&self, proposal: &Proposal) -> bool {
        self.parts.state.proposal_settlement(&proposal.id).is_some()
            || proposal
                .votes
                .iter()
                .any(|vote| matches!(vote.by, RoomAuthor::Human { .. }))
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
        self.record_lines(id, &lines).await;
    }

    /// Records each line in the room, cut into the chunks the room accepts. A line that cannot be written is logged and
    /// the rest are still recorded: the decision they describe is already saved, so nothing here is returned.
    async fn record_lines(&mut self, id: &ProposalId, lines: &[String]) {
        for line in lines {
            let chunks = match room_chunks(line) {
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

    /// Judges a saved vote: the settlement it causes and what the request does next.
    ///
    /// A human's decision is not judged by the rule, and a run is refused when the proposer's permission or the target
    /// is gone: the proposal is then dropped, not left open.
    ///
    /// # Errors
    /// [`OwnerError::Clock`] when the rule cannot read the lead of the daemon's start.
    fn outcome_of_vote(
        &self,
        saved: &Proposal,
        vote: &Vote,
        handed_off: bool,
    ) -> Result<(Option<Settlement>, Next), OwnerError> {
        let human = matches!(vote.by, RoomAuthor::Human { .. });
        // A proposal handed to the human is decided by the human alone: a supervisor's vote is recorded and runs nothing.
        if handed_off && !human {
            return Ok((None, Next::Record));
        }
        // A supervisor's vote is judged by the rule at once, with the lead of the time it was cast; a human's vote is not
        // judged by it.
        let verdict = if human {
            None
        } else {
            Some(self.verdict(saved, Some(vote), saved.at, vote.at)?)
        };
        let rule_drops = verdict == Some(agreement::Outcome::Drop);
        let runs = (human && vote.yes) || verdict == Some(agreement::Outcome::Run);
        let may_run = runs && self.proposal_may_run(saved);
        let settlement = if human {
            None
        } else if may_run {
            Some(Settlement::Agreed)
        } else if runs || rule_drops {
            Some(Settlement::Dropped)
        } else {
            None
        };
        let next = if may_run {
            Next::Run {
                command: Box::new(saved.command.clone()),
                proposer: saved.by.clone(),
                how: if human {
                    "approved by the human"
                } else {
                    "agreed by the supervisors"
                },
            }
        } else if rule_drops {
            Next::Drop {
                reason: "its proposer or the lead is no longer a configured supervisor",
            }
        } else if runs {
            Next::Drop {
                reason: "permission or target is no longer available",
            }
        } else {
            Next::Record
        };
        Ok((settlement, next))
    }

    /// Saves one bounded vote atomically, with the settlement it causes, before a command runs or is dropped.
    ///
    /// A human's yes runs the proposal, and a supervisor's vote runs it when the rule agrees. A run is checked against
    /// the proposer's permission and the target before the vote is saved: when either is gone the proposal is dropped.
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
        let handed_off = self.parts.state.proposal_escalations().contains(&id);
        let (settlement, next) = self.outcome_of_vote(saved, &vote, handed_off)?;
        // A human's decision, a run or a drop records its outcome in the room; a room that cannot take it refuses before the vote resolves.
        if (human || !matches!(next, Next::Record))
            && let Err(failure) = self.check_room_action()
        {
            return Ok(Err(failure));
        }
        let previous = self.parts.state.proposals().to_vec();
        let previous_settlements = self.parts.state.proposal_settlements().to_vec();
        let mut proposals = previous.clone();
        let Some(proposal) = proposals.iter_mut().find(|p| p.id == id) else {
            return Ok(Err(refused("unknown proposal")));
        };
        let saved = vote.clone();
        proposal.votes.push(vote);
        let votes = proposal.votes.clone();
        self.parts.state.set_proposals(proposals);
        if let Some(settlement) = settlement {
            let mut settlements = previous_settlements.clone();
            settlements.push(ProposalSettlement {
                id: id.clone(),
                settlement,
            });
            self.parts.state.set_proposal_settlements(settlements);
        }
        if let Err(error) = self.save().await {
            self.parts.state.set_proposals(previous);
            self.parts.state.set_proposal_settlements(previous_settlements);
            return Err(error);
        }
        // A supervisor's vote on an open proposal is blind, so the history keeps its voter and side only for the human's
        // decision and for a vote that resolves the proposal: see `finish_vote`, which logs those after their room entry.
        if human {
            log_revealed_vote(&id, &saved);
            return Ok(self.finish_human_vote(&id, next, &votes).await);
        }
        self.finish_vote(
            &id,
            next,
            Previous::new(id.clone(), previous, previous_settlements),
            &saved,
        )
        .await
    }

    /// Records a human's decision in the room, best effort, and returns what the request answers or runs.
    ///
    /// The human's vote is already saved: a room entry that cannot be written is logged and the decision still
    /// completes, so nothing is rolled back here.
    async fn finish_human_vote(&mut self, id: &ProposalId, next: Next, votes: &[Vote]) -> Result<Voted, Failure> {
        match next {
            Next::Record => {
                self.record_proposal_resolution(id, &format!("proposal {id} rejected by the human"), votes)
                    .await;
                log_resolved(id, ResolvedOutcome::Rejected);
                Ok(Voted::Recorded)
            }
            Next::Run { command, proposer, how } => {
                let outcome = format!("proposal {id} {how}; executing {} as {proposer}", command.name());
                self.record_proposal_resolution(id, &outcome, votes).await;
                log_resolved(id, ResolvedOutcome::Run);
                Ok(Voted::Execute(command, Authority::Supervisor { name: proposer }))
            }
            Next::Drop { reason } => {
                let outcome = format!("proposal {id} dropped: {reason}");
                self.record_proposal_resolution(id, &outcome, votes).await;
                log_resolved(id, ResolvedOutcome::Dropped);
                Err(refused(format!("proposal dropped: {reason}")))
            }
        }
    }

    /// Records the room entry of a saved vote's outcome and returns what the request answers or runs.
    ///
    /// A run or a drop whose room entry is not written is undone before the failure is answered: nothing ran, so the
    /// proposal must stay open for a later vote or the human's decision. The vote is logged with its voter and side
    /// only once its room entry is written, before the outcome is logged.
    async fn finish_vote(
        &mut self,
        id: &ProposalId,
        next: Next,
        previous: Previous,
        saved: &Vote,
    ) -> Result<Result<Voted, Failure>, OwnerError> {
        match next {
            Next::Record => {
                log_open_vote(id);
                Ok(Ok(Voted::Recorded))
            }
            Next::Run { command, proposer, how } => {
                let recorded = self
                    .record_room_action(&format!(
                        "proposal {id} {how}; executing {} as {proposer}",
                        command.name()
                    ))
                    .await;
                match self.undone_unless_recorded(previous, recorded).await? {
                    Ok(_) => {
                        log_revealed_vote(id, saved);
                        log_resolved(id, ResolvedOutcome::Run);
                        Ok(Ok(Voted::Execute(command, Authority::Supervisor { name: proposer })))
                    }
                    Err(failure) => Ok(Err(failure)),
                }
            }
            Next::Drop { reason } => {
                let recorded = self
                    .record_room_action(&format!("proposal {id} dropped: {reason}"))
                    .await;
                match self.undone_unless_recorded(previous, recorded).await? {
                    Ok(_) => {
                        log_revealed_vote(id, saved);
                        log_resolved(id, ResolvedOutcome::Dropped);
                        Ok(Err(refused(format!("proposal dropped: {reason}"))))
                    }
                    Err(failure) => Ok(Err(failure)),
                }
            }
        }
    }

    /// Runs an agreed proposal at its deadline, as its proposer's request, or drops it when its permission or target is
    /// gone. Called by the owner's deadline judgement when the rule agrees with no vote against it.
    ///
    /// The settlement is saved and recorded in the room before the command is dispatched, so a restart does not run the
    /// proposal again. A room entry that cannot be written undoes the settlement; the next judgement tries again.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved or the dispatched request fails inside the owner.
    pub(super) async fn run_at_deadline(&mut self, proposal: &Proposal) -> Result<(), OwnerError> {
        if !self.proposal_may_run(proposal) {
            return self
                .settle_at_deadline(
                    proposal,
                    Settlement::Dropped,
                    &format!(
                        "proposal {} dropped: permission or target is no longer available",
                        proposal.id
                    ),
                    ResolvedOutcome::Dropped,
                )
                .await
                .map(|_settled| ());
        }
        let text = format!(
            "proposal {} agreed at its deadline; executing {} as {}",
            proposal.id,
            proposal.command.name(),
            proposal.by
        );
        if !self
            .settle_at_deadline(proposal, Settlement::Agreed, &text, ResolvedOutcome::Run)
            .await?
        {
            return Ok(());
        }
        // The request's answer has no client to reach: a refusal is logged by `deliver_answer`, as for any request.
        let (reply, _answer) = oneshot::channel();
        let message = Message::Request {
            client: Client::Cli,
            command: proposal.command.clone(),
            authority: Authority::Supervisor {
                name: proposal.by.clone(),
            },
            reply,
        };
        Box::pin(self.handle(message)).await
    }

    /// Drops a proposal whose rule verdict is a drop at its deadline: its proposer or the lead is no longer configured.
    pub(super) async fn drop_at_deadline(&mut self, proposal: &Proposal) -> Result<(), OwnerError> {
        self.settle_at_deadline(
            proposal,
            Settlement::Dropped,
            &format!(
                "proposal {} dropped: its proposer or the lead is no longer a configured supervisor",
                proposal.id
            ),
            ResolvedOutcome::Dropped,
        )
        .await
        .map(|_settled| ())
    }

    /// Saves the settlement of `proposal`, records `text` in the room and logs `outcome`.
    ///
    /// Returns whether the settlement stands. A room entry that cannot be written undoes the settlement and returns
    /// `false`, so that the next judgement tries again; the failure is logged, not returned.
    ///
    /// # Errors
    /// [`OwnerError`] when the state cannot be saved.
    async fn settle_at_deadline(
        &mut self,
        proposal: &Proposal,
        settlement: Settlement,
        text: &str,
        outcome: ResolvedOutcome,
    ) -> Result<bool, OwnerError> {
        let id = proposal.id.clone();
        let previous = Previous::new(
            id.clone(),
            self.parts.state.proposals().to_vec(),
            self.parts.state.proposal_settlements().to_vec(),
        );
        let mut settlements = self.parts.state.proposal_settlements().to_vec();
        settlements.push(ProposalSettlement {
            id: id.clone(),
            settlement,
        });
        self.parts.state.set_proposal_settlements(settlements);
        if let Err(error) = self.save().await {
            self.parts.state.set_proposal_settlements(previous.settlements.clone());
            return Err(error);
        }
        let recorded = self.record_room_action(text).await;
        match self.undone_unless_recorded(previous, recorded).await? {
            Ok(_) => {
                let lines: Vec<String> = proposal
                    .votes
                    .iter()
                    .map(|vote| format!("proposal {id} vote {}", vote_line(vote)))
                    .collect();
                self.record_lines(&id, &lines).await;
                log_resolved(&id, outcome);
                Ok(true)
            }
            Err(failure) => {
                tracing::warn!(
                    proposal = %id,
                    message = %failure.message,
                    "the deadline settlement of a proposal cannot be written to the room; it is tried again"
                );
                Ok(false)
            }
        }
    }

    /// Passes the outcome of a room entry through, and restores `previous` when the entry was not written.
    ///
    /// A failure of the restoring save is returned in place of the entry's failure: the state on disk is then unknown,
    /// and the daemon logs that error.
    async fn undone_unless_recorded<T>(
        &mut self,
        previous: Previous,
        recorded: Result<Result<T, Failure>, OwnerError>,
    ) -> Result<Result<T, Failure>, OwnerError> {
        match recorded {
            Ok(Ok(value)) => Ok(Ok(value)),
            Ok(Err(failure)) => {
                self.undo_vote(previous).await?;
                Ok(Err(failure))
            }
            Err(error) => {
                self.undo_vote(previous).await?;
                Err(error)
            }
        }
    }

    /// Puts back the proposals and settlements saved before a vote, saves them, and records that the outcome was undone.
    ///
    /// The outcome's room entry may already be in the history, and the history cannot retract it, so a later entry
    /// says the proposal was not executed. That entry is best effort: the state is already restored, so a failure to
    /// write it is logged and does not replace the failure of the vote.
    async fn undo_vote(&mut self, previous: Previous) -> Result<(), OwnerError> {
        let Previous {
            id,
            proposals,
            settlements,
        } = previous;
        self.parts.state.set_proposals(proposals);
        self.parts.state.set_proposal_settlements(settlements);
        self.save().await?;
        match self
            .record_room_action(&format!("proposal {id} not executed: its vote was not saved"))
            .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(failure)) => {
                tracing::warn!(message = %failure.message, "cannot record that a proposal's outcome was undone");
            }
            Err(error) => {
                tracing::warn!(%error, "cannot record that a proposal's outcome was undone");
            }
        }
        Ok(())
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
                    Ok(Voted::Recorded) => Routed::Answered(Ok(Reply::Applied {
                        tasks: Vec::new(),
                        entry: None,
                    })),
                    Err(failure) => Routed::Answered(Err(failure)),
                }
            }
            command => Routed::Dispatch(Box::new(command), authority),
        }
    }
}
