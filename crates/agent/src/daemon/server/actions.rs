//! Trusted attribution and final outcome summaries for supervisor socket changes.
use super::{AccessGate, Authority, Command, Failure, Listener, Message, Request, gone, mpsc, oneshot, refused};
use agent_core::ids::SupervisorName;
use agent_core::protocol::{FailureKind, Target};

/// An authorized request either dispatches now or waits as a stored proposal.
pub(super) enum Authorized {
    /// A request that may execute immediately.
    Dispatch(Authority, Option<Action>),
    /// A change retained for agreement instead of execution.
    Proposed(agent_core::state::ProposalId),
}

/// Only authenticated changing requests have a room action.
pub(super) struct Action {
    /// The name proven by the socket credential before checking permissions.
    supervisor: SupervisorName,
    /// The stable protocol command spelling.
    command: &'static str,
    /// Only operation identifiers, never the answer, notification or command body.
    target: String,
}

impl Action {
    /// Selects the exact changing-command set independently of its permissions.
    pub(super) fn new(command: &Command, supervisor: Option<SupervisorName>) -> Option<Self> {
        let supervisor = supervisor?;
        let target = match command {
            Command::Status(_)
            | Command::Show(_)
            | Command::Subscribe(_)
            | Command::History(_)
            | Command::RestartCheck
            | Command::Room(_) => return None,
            Command::Run(request) => request.repo.to_string(),
            Command::Answer(request) => format!("{} questions-{}", request.task, request.number),
            Command::Stop(request)
            | Command::Pause(request)
            | Command::Unpause(request)
            | Command::Resume(request)
            | Command::Renew(request) => target_name(&request.target),
            Command::Say(request) => target_name(&request.target),
            Command::Remove(request) => request.team.to_string(),
            Command::Swap(request) => format!("{} agent {}", request.task, request.agent),
            Command::Add(request) => format!("{} agent {}", request.round, request.agent),
            Command::Accept(request) => request.team.to_string(),
            Command::Notify(_) => "human".to_owned(),
            Command::Gate(request) => request.task.to_string(),
            Command::WorkerRequests(request) => request.task.to_string(),
            Command::ResourceRun(request) => format!("{} resource {}", request.task, request.name),
            Command::Unhold(request) => request.name.to_string(),
        };
        Some(Self {
            supervisor,
            command: command.name(),
            target,
        })
    }

    /// Formats the final result without copying request payloads or credentials.
    fn text(self, failure: Option<&Failure>) -> String {
        let Self {
            supervisor,
            command,
            target,
        } = self;
        match failure {
            Some(failure) => {
                let kind = match failure.kind {
                    FailureKind::Invalid => "invalid",
                    FailureKind::NotFound => "not_found",
                    FailureKind::Conflict => "conflict",
                    FailureKind::Refused => "refused",
                    FailureKind::Internal => "internal",
                };
                format!(
                    "supervisor:{supervisor} {command} {target}: {kind}: {}",
                    failure.message
                )
            }
            None => format!("supervisor:{supervisor} {command} {target}: accepted"),
        }
    }
}

/// Waits for acknowledged retention before the connection may send its response.
pub(super) async fn record(
    inbox: &mpsc::Sender<Message>,
    action: Option<Action>,
    failure: Option<&Failure>,
) -> Result<(), Failure> {
    let Some(action) = action else {
        return Ok(());
    };
    let (reply, answer) = oneshot::channel();
    inbox
        .send(Message::RecordAction {
            text: action.text(failure),
            reply,
        })
        .await
        .map_err(|_closed| gone())?;
    answer.await.map_err(|_dropped| gone())?.map(|_applied| ())
}

/// Waits for action retention while preserving the command's actual outcome on a late audit failure.
///
/// # Errors
/// Returns only the command's original failure. Audit failures are logged separately because a change may
/// already have taken effect and must not be reported as refused.
pub(super) async fn finish<T>(
    inbox: &mpsc::Sender<Message>,
    action: Option<Action>,
    result: Result<T, Failure>,
) -> Result<T, Failure> {
    if let Err(failure) = record(inbox, action, result.as_ref().err()).await {
        tracing::warn!(
            event = agent_core::log::LogEvent::HistoryRecordIncomplete.as_str(),
            reason = %failure.message,
            "could not retain supervisor socket action; command result preserved"
        );
    }
    result
}

/// Checks known identity collisions before an authorized change is dispatched.
async fn preflight(
    inbox: &mpsc::Sender<Message>,
    action: Option<&Action>,
    command: &Command,
) -> Result<Option<agent_core::state::ProposalId>, Failure> {
    let Some(action) = action else {
        return Ok(None);
    };
    let (reply, answer) = oneshot::channel();
    inbox
        .send(Message::CheckAction {
            by: action.supervisor.clone(),
            command: command.clone(),
            reply,
        })
        .await
        .map_err(|_closed| gone())?;
    answer.await.map_err(|_dropped| gone())?
}

/// Keeps task, team and round identifiers readable without serializing request bodies.
fn target_name(target: &Target) -> String {
    match target {
        Target::Task(id) => id.to_string(),
        Target::Team(id) => id.to_string(),
        Target::Round(id) => id.to_string(),
    }
}

/// Records permission refusals with the name authenticated before checking permissions.
pub(super) async fn authorize(
    access: &AccessGate,
    listener: Listener,
    request: &Request,
    inbox: &mpsc::Sender<Message>,
) -> Result<Authorized, Failure> {
    let (decision, supervisor) = if listener == Listener::Supervisor {
        access.check_attributed(listener, request)
    } else {
        (access.check(listener, request), None)
    };
    let action = Action::new(&request.command, supervisor);
    match decision {
        // A supervisor's call to the human must not wait for the other supervisors' agreement.
        Ok(authority) if matches!(request.command, Command::Notify(_)) => Ok(Authorized::Dispatch(authority, action)),
        Ok(authority) => match preflight(inbox, action.as_ref(), &request.command).await? {
            Some(id) => Ok(Authorized::Proposed(id)),
            None => Ok(Authorized::Dispatch(authority, action)),
        },
        Err(refusal) => {
            let failure = refused(request, &refusal);
            finish(inbox, action, Err(failure)).await
        }
    }
}

#[cfg(test)]
mod tests;
