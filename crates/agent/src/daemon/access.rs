//! Who may ask the daemon for what: the check that comes before the dispatch of every request.
//!
//! The decision is [`agent_core::decide::control::authorize`]; this module supplies it the owner's token, the
//! configured supervisors' tokens, the requirement of the configuration and the credentials of the runs that are live
//! now, and logs each refusal.

use std::collections::BTreeMap;

use agent_core::config::Permission;
use agent_core::decide::control::{
    Authority, Listener, LiveRun, LiveSupervisor, Refusal, TokenRequirement, authorize, permit_supervisor,
};
use agent_core::ids::SupervisorName;
use agent_core::log::LogEvent;
use agent_core::protocol::{Client, ControlToken, Failure, FailureKind, Request};
use agent_runtime::control_tokens::{RunCredential, RunTokens};

/// The control gate of the daemon: it is made once at start and shared by every connection.
pub(super) struct AccessGate {
    /// The owner's token, the one written to `control.token` at this start.
    owner: ControlToken,
    /// Whether a request of the command line or the dashboard must carry the owner's token.
    requirement: TokenRequirement,
    /// The credentials of the runs; a run's credential is valid while its run is live in this daemon.
    runs: RunTokens,
    /// The configured supervisors' credentials, one for each supervisor of this start.
    supervisors: BTreeMap<SupervisorName, SupervisorAccess>,
}

/// A configured supervisor's credential for this start, with the permissions its configuration grants.
#[derive(Clone)]
pub(super) struct SupervisorAccess {
    /// The credential issued to the supervisor at this start.
    pub(super) token: ControlToken,
    /// The commands the supervisor may send, from `[supervisors.NAME] permissions`; empty is read only.
    pub(super) permissions: Vec<Permission>,
}

impl AccessGate {
    /// Makes the gate from the owner's token, the configured requirement, the registry of the runs and the
    /// supervisors' tokens.
    pub(super) fn new(
        owner: ControlToken,
        requirement: TokenRequirement,
        runs: RunTokens,
        supervisors: BTreeMap<SupervisorName, SupervisorAccess>,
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
            .map(|(name, access)| LiveSupervisor {
                name,
                token: &access.token,
            })
            .collect();
        let authorized = authorize(request, listener, self.requirement, &self.owner, &live, &supervisors);
        // Keep the name the credential proved before the permission check turns the authority into a refusal, so a
        // refused request is still attributed to its supervisor in the history.
        let carried_name = match &authorized {
            Ok(Authority::Supervisor { name }) => Some(name.clone()),
            Ok(_) | Err(_) => None,
        };
        let decision = authorized.and_then(|authority| self.permit(authority, request));
        if let Err(refusal) = &decision {
            log_refusal(listener, request, refusal);
        }
        if listener == Listener::Supervisor {
            // Every request on the supervisors' socket is audited, refused ones too: the human reads it with
            // `agent log`, and the credential itself is never written.
            log_supervisor_request(request, &decision, carried_name.as_ref());
        }
        decision
    }

    /// Applies the supervisor's permissions to an authority that `authorize` granted; other authorities pass unchanged.
    fn permit(&self, authority: Authority, request: &Request) -> Result<Authority, Refusal> {
        let Authority::Supervisor { name } = &authority else {
            return Ok(authority);
        };
        // `authorize` grants a supervisor only for a name of this gate's registry; a name missing from it is refused,
        // not given a default, so no lookup can silently change the permissions.
        let Some(access) = self.supervisors.get(name) else {
            return Err(Refusal::NotASupervisor);
        };
        permit_supervisor(authority, request, &access.permissions)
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
            request.command.name()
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
    let command = request.command.name();
    match refusal {
        Refusal::NotASupervisor => tracing::warn!(
            event = LogEvent::RequestRefused.as_str(),
            listener = listener_name(listener),
            %command,
            reason = %refusal,
            "a request on the supervisor socket did not carry a configured supervisor's token"
        ),
        Refusal::NotPermitted { .. } => tracing::warn!(
            event = LogEvent::RequestRefused.as_str(),
            listener = listener_name(listener),
            %command,
            reason = %refusal,
            "a supervisor asked for a command that its permissions do not grant"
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

/// Records one request on the supervisors' socket in the daemon's log: `served` when the access gate granted
/// authority, or the kind of its refusal. `carried_name` is the configured supervisor whose token the request
/// carried, also when the permissions refused it.
fn log_supervisor_request(
    request: &Request,
    decision: &Result<Authority, Refusal>,
    carried_name: Option<&SupervisorName>,
) {
    let outcome = match decision {
        Ok(_) => "served",
        Err(Refusal::NotASupervisor) => "refused_without_a_token",
        Err(Refusal::NotPermitted { .. }) => "refused_permission",
        Err(_) => "refused",
    };
    let command = request.command.name();
    if let Some(name) = carried_name {
        tracing::info!(
            event = LogEvent::SupervisorRequested.as_str(),
            %command,
            outcome = outcome,
            %name,
            "a supervisor's request reached the daemon"
        );
    } else {
        tracing::info!(
            event = LogEvent::SupervisorRequested.as_str(),
            %command,
            outcome = outcome,
            "a supervisor's request reached the daemon"
        );
    }
}

/// The name of a listener for the log.
const fn listener_name(listener: Listener) -> &'static str {
    match listener {
        Listener::Control => "control",
        Listener::Supervisor => "supervisor",
    }
}
