//! Action retention shares the room's redactor and persistence without advancing a turn.
use super::{Failure, Owner, OwnerError, Reply, RoomAuthor, RoomEntry, RoomId, RoomKind, Timestamp, refused};

use agent_core::state::{Proposal, RoomText};

/// Maximum retained proposal count, bounding repeated request work.
const MAX_RETAINED_PROPOSALS: usize = 128;
/// Encoded budget of the retained proposals, leaving headroom below the state's 64 MiB limit.
pub(super) const MAX_PROPOSAL_BYTES: usize = 1024 * 1024;
/// Bytes kept free of proposals and supervisor votes for human decisions. All human decisions share it: once earlier
/// decisions have used it, a later decision fits only while the whole budget has room, and is refused otherwise
/// (the proposal then stays open).
pub(super) const TERMINAL_VOTE_RESERVE: usize = 64 * 1024;
/// Encoded bytes that filed proposals and supervisor votes may occupy together.
pub(super) const RETAINED_BUDGET_BYTES: usize = MAX_PROPOSAL_BYTES - TERMINAL_VOTE_RESERVE;

/// A new proposal would exceed the retained backlog's resource budget.
#[derive(Debug, thiserror::Error)]
enum ProposalCapacityError {
    /// No more proposals fit in the retained count budget.
    #[error("retained proposal count limit reached")]
    Count,
    /// Task-list serialization clones its input, so bound it before encoding.
    #[error("proposal task list exceeds one mebibyte")]
    TaskList,
    /// Streaming encoding failed, including exhaustion of the fixed byte budget.
    #[error("cannot encode retained proposals within one mebibyte")]
    Encoding(#[source] serde_json::Error),
}

/// Writes nothing, and fails once more than `limit` bytes are encoded: a size check that needs no output buffer.
#[derive(Debug)]
pub(super) struct BoundedCount {
    /// Bytes encoded so far.
    written: usize,
    /// Largest number of bytes the encoding may take.
    limit: usize,
}

impl BoundedCount {
    /// A counter that accepts at most `limit` bytes.
    pub(super) fn new(limit: usize) -> Self {
        Self { written: 0, limit }
    }
}

impl std::io::Write for BoundedCount {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let next = self.written.saturating_add(buf.len());
        if next > self.limit {
            return Err(std::io::Error::other("retained proposal byte limit reached"));
        }
        self.written = next;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Checks encoded capacity without cloning the retained vector or growing an output buffer.
fn check_proposal_capacity(retained: &[Proposal], next: &Proposal) -> Result<(), ProposalCapacityError> {
    if retained.iter().chain(std::iter::once(next)).any(|proposal| {
        matches!(&proposal.command, agent_core::protocol::Command::Run(request)
            if request.task_list.text().len() >= MAX_PROPOSAL_BYTES)
    }) {
        return Err(ProposalCapacityError::TaskList);
    }
    // The pretty encoding of the pair is what the state file nests one level deeper; the reserve covers that difference.
    let mut counter = BoundedCount::new(RETAINED_BUDGET_BYTES);
    serde_json::to_writer_pretty(&mut counter, &(retained, next)).map_err(ProposalCapacityError::Encoding)
}

impl Owner {
    /// Rejects known identity collisions before a supervisor command can change anything.
    pub(in crate::daemon) fn check_room_action(&self) -> Result<Option<RoomId>, Failure> {
        if self.parts.settings.config.supervisors().is_empty() {
            return Ok(None);
        }
        let id = RoomId::next(self.parts.state.room().iter().map(|entry| &entry.id).max())
            .map_err(|_exhausted| refused("room identifiers are exhausted"))?;
        self.history
            .check_room_identities(&[&id.to_string(), "daemon"])
            .map_err(|error| refused(format!("cannot record room action: {error}")))?;
        Ok(Some(id))
    }

    /// Persists an allowed proposal before acknowledging the socket preflight.
    pub(in crate::daemon) async fn check_action_request(
        &mut self,
        by: agent_core::ids::SupervisorName,
        command: agent_core::protocol::Command,
        reply: tokio::sync::oneshot::Sender<Result<Option<agent_core::state::ProposalId>, Failure>>,
    ) {
        let result = match self.propose(by, command).await {
            Ok(result) => result,
            Err(error) => Err(Failure {
                kind: agent_core::protocol::FailureKind::Internal,
                message: agent_runtime::process::error_chain(&error),
            }),
        };
        if reply.send(result).is_err() {
            tracing::debug!(
                event = agent_core::log::LogEvent::PeerGone.as_str(),
                "the action preflight connection closed"
            );
        }
    }

    /// Leaves stale requests on the normal refusal path, preserving their audit and error kind.
    async fn propose(
        &mut self,
        by: agent_core::ids::SupervisorName,
        command: agent_core::protocol::Command,
    ) -> Result<Result<Option<agent_core::state::ProposalId>, Failure>, OwnerError> {
        use agent_core::state::{ProposalId, Vote};
        if let Err(failure) = self.check_room_action() {
            return Ok(Err(failure));
        }
        if self.parts.settings.config.supervisors().len() < 2 || !self.proposal_target_exists(&command) {
            return Ok(Ok(None));
        }
        if self.parts.state.proposals().len() >= MAX_RETAINED_PROPOSALS {
            return Ok(Err(refused(ProposalCapacityError::Count.to_string())));
        }
        let id = match ProposalId::next(self.parts.state.proposals().iter().map(|p| &p.id).max()) {
            Ok(id) => id,
            Err(error) => return Ok(Err(refused(format!("cannot allocate proposal: {error}")))),
        };
        let at = Timestamp::now(&self.parts.clock)?;
        // Changing socket requests carry no reason field; the bounded empty reason records that absence.
        let reason = self
            .history
            .bounded_room_text("")
            .map_err(agent_runtime::history::RoomAppendError::from)?;
        let command_name = command.name();
        let proposal = Proposal {
            id: id.clone(),
            by: by.clone(),
            command,
            reason: reason.clone(),
            at,
            votes: vec![Vote {
                by: RoomAuthor::Supervisor(by.clone()),
                yes: true,
                reason,
                at,
            }],
        };
        if let Err(error) = check_proposal_capacity(self.parts.state.proposals(), &proposal) {
            return Ok(Err(refused(agent_runtime::process::error_chain(&error))));
        }
        let previous = self.parts.state.proposals().to_vec();
        let mut proposals = previous.clone();
        proposals.push(proposal);
        self.parts.state.set_proposals(proposals);
        if let Err(error) = self.save().await {
            self.parts.state.set_proposals(previous);
            return Err(error);
        }
        tracing::info!(
            event = agent_core::log::LogEvent::ProposalOpened.as_str(),
            proposal = %id,
            by = %by,
            command = command_name,
            "a proposal was opened"
        );
        let open_text = format!("proposal {id} opened by {by}: {command_name}");
        // The proposal is already saved and acknowledged; a failed room audit is a side effect and its wake still
        // goes out, so a retry does not create a second proposal.
        match self.record_room_action(&open_text).await {
            Ok(Ok(_)) => {}
            Ok(Err(failure)) => tracing::warn!(
                proposal = %id,
                message = %failure.message,
                "the opened proposal cannot be written to the room; the proposal stays saved and wakes the others"
            ),
            Err(error) => tracing::warn!(
                proposal = %id,
                error = %agent_runtime::process::error_chain(&error),
                "the opened proposal cannot be written to the room; the proposal stays saved and wakes the others"
            ),
        }
        self.publish(
            at,
            agent_core::protocol::EventKind::Proposal {
                id: id.clone(),
                by,
                command: command_name.into(),
            },
        );
        Ok(Ok(Some(id)))
    }

    /// Checks existence only; normal dispatch still owns operation-specific refusals.
    pub(super) fn proposal_target_exists(&self, command: &agent_core::protocol::Command) -> bool {
        use agent_core::protocol::{Command, Target};
        let state = &self.parts.state;
        let task_exists = |id: &agent_core::ids::TaskId| {
            state
                .find_task(id)
                .is_some_and(|task| task.member.status() != agent_core::status::TaskStatus::Done)
                || self.serving.contains_key(id)
        };
        let target_exists = |target: &Target| match target {
            Target::Task(id) => task_exists(id),
            Target::Team(id) => state.team(id).is_some(),
            Target::Round(_) => false,
        };
        match command {
            Command::Answer(request) => state.find_task(&request.task).is_some_and(|task| {
                task.member
                    .open_question()
                    .is_some_and(|q| q.number() == request.number)
            }),
            Command::Stop(request)
            | Command::Pause(request)
            | Command::Unpause(request)
            | Command::Resume(request)
            | Command::Renew(request) => target_exists(&request.target),
            Command::Say(request) => target_exists(&request.target),
            Command::Remove(request) => state.team(&request.team).is_some(),
            Command::Accept(request) => state.team(&request.team).is_some(),
            Command::Swap(request) => task_exists(&request.task),
            Command::Add(request) => state
                .find_round(&request.round)
                .is_some_and(|(_, round)| round.ended().is_none()),
            Command::Run(request) => self.parts.settings.config.repo(&request.repo).is_some(),
            // Calling the human stays immediate, after the room audit checks above.
            Command::Notify(_)
            | Command::Vote { .. }
            | Command::Proposals
            | Command::Status(_)
            | Command::Show(_)
            | Command::Subscribe(_)
            | Command::History(_)
            | Command::HistoryView(_)
            | Command::RestartCheck
            | Command::DrainForRestart { .. }
            | Command::Room(_)
            | Command::Gate(_)
            | Command::WorkerRequests(_)
            | Command::ResourceRun(_)
            | Command::Unhold(_) => false,
        }
    }

    /// Reports audit persistence failures to the connection without stopping the owner.
    pub(in crate::daemon) async fn record_action_request(
        &mut self,
        text: &str,
        reply: tokio::sync::oneshot::Sender<Result<Reply, Failure>>,
    ) {
        // The command may already have taken effect, so its audit error is a separate outcome.
        let result = match self.record_room_action(text).await {
            Ok(result) => result,
            Err(error) => Err(Failure {
                kind: agent_core::protocol::FailureKind::Internal,
                message: agent_runtime::process::error_chain(&error),
            }),
        };
        if reply.send(result).is_err() {
            tracing::debug!(
                event = agent_core::log::LogEvent::PeerGone.as_str(),
                "the action retention connection closed"
            );
        }
    }

    /// Retains a trusted final socket outcome before acknowledging it to the connection.
    pub(in crate::daemon) async fn record_room_action(
        &mut self,
        text: &str,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        let id = match self.check_room_action() {
            Ok(Some(id)) => id,
            Ok(None) => {
                return Ok(Ok(Reply::Applied {
                    tasks: vec![],
                    entry: None,
                }));
            }
            Err(failure) => return Ok(Err(failure)),
        };
        let text = self
            .history
            .bounded_room_text(text)
            .map_err(agent_runtime::history::RoomAppendError::from)?;
        self.post_room_action(id, text).await
    }

    /// Retains a trusted room action whose text already fits the room's 16 KiB limit.
    pub(in crate::daemon) async fn record_room_action_text(
        &mut self,
        text: RoomText,
    ) -> Result<Result<Reply, Failure>, OwnerError> {
        let id = match self.check_room_action() {
            Ok(Some(id)) => id,
            Ok(None) => {
                return Ok(Ok(Reply::Applied {
                    tasks: vec![],
                    entry: None,
                }));
            }
            Err(failure) => return Ok(Err(failure)),
        };
        self.post_room_action(id, text).await
    }

    /// Posts one daemon action entry without changing the turn.
    async fn post_room_action(&mut self, id: RoomId, text: RoomText) -> Result<Result<Reply, Failure>, OwnerError> {
        let entry = RoomEntry {
            id,
            at: Timestamp::now(&self.parts.clock)?,
            from: RoomAuthor::Daemon,
            kind: RoomKind::Action,
            text,
            to: None,
            reply_to: None,
        };
        self.post_room(entry, self.parts.state.room_turn().cloned(), None).await
    }
}
