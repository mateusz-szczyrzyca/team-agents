//! Who may ask the daemon for what: the check that comes before the dispatch of every request.
//!
//! The decision is [`agent_core::decide::control::authorize`]; this module supplies it the owner's token, the
//! configured supervisors' tokens, the requirement of the configuration and the credentials of the runs that are live
//! now, and logs each refusal.

use std::collections::BTreeMap;

use agent_core::decide::control::{Authority, Listener, LiveRun, LiveSupervisor, Refusal, TokenRequirement, authorize};
use agent_core::ids::SupervisorName;
use agent_core::log::LogEvent;
use agent_core::protocol::{Client, Command, ControlToken, Failure, FailureKind, Request};
use agent_runtime::control_tokens::{RunCredential, RunTokens};

/// The control gate of the daemon: it is made once at start and shared by every connection.
pub(super) struct AccessGate {
    /// The owner's token, the one written to `control.token` at this start.
    owner: ControlToken,
    /// Whether a request of the command line or the dashboard must carry the owner's token.
    requirement: TokenRequirement,
    /// The credentials of the runs; a run's credential is valid while its run is live in this daemon.
    runs: RunTokens,
    /// The configured supervisors' tokens, one for each supervisor of this start.
    supervisors: BTreeMap<SupervisorName, ControlToken>,
}

impl AccessGate {
    /// Makes the gate from the owner's token, the configured requirement, the registry of the runs and the
    /// supervisors' tokens.
    pub(super) fn new(
        owner: ControlToken,
        requirement: TokenRequirement,
        runs: RunTokens,
        supervisors: BTreeMap<SupervisorName, ControlToken>,
    ) -> Self {
        Self {
            owner,
            requirement,
            runs,
            supervisors,
        }
    }

    /// Decides whether `request` arrived on `listener` and may reach the dispatch; a refusal is logged here, with the
    /// command and, for a run's credential, its task and run.
    ///
    /// # Errors
    /// The [`Refusal`] of the policy, when the request lacks a valid credential for that listener or a run asks for
    /// more than its own gate.
    pub(super) fn check(&self, listener: Listener, request: &Request) -> Result<Authority, Refusal> {
        let credentials: Vec<RunCredential> = self.runs.active();
        let live: Vec<LiveRun<'_>> = credentials.iter().map(RunCredential::as_live).collect();
        let supervisors: Vec<LiveSupervisor<'_>> = self
            .supervisors
            .iter()
            .map(|(name, token)| LiveSupervisor { name, token })
            .collect();
        let decision = authorize(request, listener, self.requirement, &self.owner, &live, &supervisors);
        if let Err(refusal) = &decision {
            log_refusal(listener, request, refusal);
        }
        decision
    }
}

impl AccessGate {
    /// A gate that serves every request without a token and knows no run or supervisor: only the tests of the
    /// connection use it.
    #[cfg(test)]
    pub(super) fn unguarded() -> Self {
        Self::new(
            ControlToken::new("unguarded-test-owner".to_owned()),
            TokenRequirement::Optional,
            RunTokens::new(
                crate::control_tokens::generate,
                agent_runtime::control_tokens::RuntimeSecrets::default(),
            ),
            BTreeMap::new(),
        )
    }
}

/// The failure a refused request is answered with: a refusal, with the reason in words the human can act on. A refused
/// request of a run names the run's task and the command it asked for, so the run's reply says what was refused.
pub(super) fn refused(request: &Request, refusal: &Refusal) -> Failure {
    let message = match &request.client {
        Client::Run { task } => format!(
            "{refusal}; the refused request was `{}` of the run of task {task}",
            command_name(&request.command)
        ),
        Client::Cli | Client::Dashboard { .. } => refusal.to_string(),
    };
    Failure {
        kind: FailureKind::Refused,
        message,
    }
}

/// Logs a refused request; the credential itself is never written. Refusals of the supervisor socket and of a
/// supervisor's token on the control socket are `request_refused` with the reason, beside the `request_refused` lines
/// of the socket layer; the other control refusals stay `control_refused`.
fn log_refusal(listener: Listener, request: &Request, refusal: &Refusal) {
    let command = command_name(&request.command);
    match refusal {
        Refusal::NotASupervisor => tracing::warn!(
            event = LogEvent::RequestRefused.as_str(),
            listener = listener_name(listener),
            %command,
            reason = %refusal,
            "a request on the supervisor socket did not carry a configured supervisor's token"
        ),
        Refusal::SupervisorTokenOnControl { name } => tracing::warn!(
            event = LogEvent::RequestRefused.as_str(),
            listener = listener_name(listener),
            %command,
            %name,
            reason = %refusal,
            "a supervisor's token was refused on the owner's control socket"
        ),
        Refusal::RunOnlyOwnGate { task, run } => tracing::warn!(
            event = LogEvent::ControlRefused.as_str(),
            %command,
            %task,
            %run,
            "a run asked for something other than the gate of its own task"
        ),
        // A run's claimed task is logged as the client's claim: it is not a credential, and no live run proves it.
        Refusal::InvalidOwnerToken => match &request.client {
            Client::Run { task } => tracing::warn!(
                event = LogEvent::ControlRefused.as_str(),
                %command,
                %task,
                "a run's request without its live token was refused"
            ),
            Client::Cli | Client::Dashboard { .. } => tracing::warn!(
                event = LogEvent::ControlRefused.as_str(),
                %command,
                "a request without a valid owner's token was refused"
            ),
        },
        _ => tracing::warn!(
            event = LogEvent::ControlRefused.as_str(),
            %command,
            "a request was refused by the control authorization"
        ),
    }
}

/// The name of a listener for the log.
const fn listener_name(listener: Listener) -> &'static str {
    match listener {
        Listener::Control => "control",
        Listener::Supervisor => "supervisor",
    }
}

/// The name of a command as the protocol writes it, for the log.
pub(in crate::daemon) const fn command_name(command: &Command) -> &'static str {
    match command {
        Command::Run(_) => "run",
        Command::Status(_) => "status",
        Command::Show(_) => "show",
        Command::Answer(_) => "answer",
        Command::Stop(_) => "stop",
        Command::Pause(_) => "pause",
        Command::Unpause(_) => "unpause",
        Command::Resume(_) => "resume",
        Command::Renew(_) => "renew",
        Command::Say(_) => "say",
        Command::Subscribe(_) => "subscribe",
        Command::Remove(_) => "remove",
        Command::Swap(_) => "swap",
        Command::Add(_) => "add",
        Command::Accept(_) => "accept",
        Command::RestartCheck => "restart_check",
        Command::Gate(_) => "gate",
    }
}
