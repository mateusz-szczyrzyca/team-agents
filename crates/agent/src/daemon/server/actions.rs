//! Trusted attribution and final outcome summaries for supervisor socket changes.
use super::{AccessGate, Authority, Command, Failure, Listener, Message, Request, gone, mpsc, oneshot, refused};
use agent_core::ids::SupervisorName;
use agent_core::protocol::Target;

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
            Some(failure) => format!(
                "supervisor:{supervisor} {command} {target}: {:?}: {}",
                failure.kind, failure.message
            ),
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

/// Answers a command with its own outcome once the room acknowledged the action recorded for it.
///
/// # Errors
/// The failure the owner reports for the retention, also when the audit reached no owner at all: the outcome of
/// the command is then lost instead of being what the supervisor reads.
pub(super) async fn finish<T>(
    inbox: &mpsc::Sender<Message>,
    action: Option<Action>,
    result: Result<T, Failure>,
) -> Result<T, Failure> {
    record(inbox, action, result.as_ref().err()).await?;
    result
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
) -> Result<(Authority, Option<Action>), Failure> {
    let (decision, supervisor) = if listener == Listener::Supervisor {
        access.check_attributed(listener, request)
    } else {
        (access.check(listener, request), None)
    };
    let action = Action::new(&request.command, supervisor);
    match decision {
        Ok(authority) => Ok((authority, action)),
        Err(refusal) => {
            let failure = refused(request, &refusal);
            record(inbox, action, Some(&failure)).await?;
            Err(failure)
        }
    }
}

#[cfg(test)]
mod tests;
