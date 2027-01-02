//! Pure control-socket authorization; callers supply only currently live run credentials.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::config::Permission;
use crate::ids::{RunId, SupervisorName, TaskId};
use crate::protocol::{Client, Command, ControlToken, Request, RoomRequest};

#[cfg(test)]
mod tests;

/// Whether legacy human clients may omit the owner's credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenRequirement {
    /// Preserve tokenless CLI and dashboard requests.
    Optional,
    /// Require authentication for CLI and dashboard requests.
    Required,
}

/// Which socket a request arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listener {
    /// The owner's control socket, `agent.sock`.
    Control,
    /// The supervisors' socket, `supervisor.sock`.
    Supervisor,
}

/// A configured supervisor's credential held by the daemon for this lifetime.
///
/// The caller replaces these credentials at every start of the daemon.
#[derive(Debug, Clone, Copy)]
pub struct LiveSupervisor<'a> {
    /// The configured supervisor the credential belongs to.
    pub name: &'a SupervisorName,
    /// The in-memory credential issued to that supervisor at this start.
    pub token: &'a ControlToken,
}

/// A credential whose run is live in this daemon's current lifetime.
///
/// The caller removes ended runs and discards this collection on restart.
#[derive(Debug, Clone, Copy)]
pub struct LiveRun<'a> {
    /// The task whose gate the credential may request.
    pub task: &'a TaskId,
    /// The live run, used to identify a refused request without exposing its credential.
    pub run: &'a RunId,
    /// The in-memory credential issued to that run.
    pub token: &'a ControlToken,
}

/// The authority granted to one request.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Authority {
    /// The owner's credential authenticated a human client.
    Owner,
    /// A tokenless human client was accepted for compatibility.
    Legacy,
    /// A live run authenticated a request for its own gate.
    Run {
        /// The task whose gate is authorized.
        task: TaskId,
        /// The run whose credential authenticated the request.
        run: RunId,
    },
    /// A configured supervisor authenticated a request on its socket.
    Supervisor {
        /// The configured supervisor whose credential authenticated the request.
        name: SupervisorName,
    },
}

/// Who made a decision recorded in the state or the history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DecidedBy {
    /// The human, from the command line or the dashboard.
    Human,
    /// A configured supervisor.
    Supervisor {
        /// The supervisor's name.
        name: SupervisorName,
    },
    /// A live run, on behalf of its own task.
    Run {
        /// The task whose run made the decision.
        task: TaskId,
    },
}

impl fmt::Display for DecidedBy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Human => f.write_str("the human"),
            Self::Supervisor { name } => write!(f, "supervisor {name}"),
            Self::Run { task } => write!(f, "the run of task {task}"),
        }
    }
}

impl From<&Authority> for DecidedBy {
    fn from(authority: &Authority) -> Self {
        match authority {
            Authority::Owner | Authority::Legacy => Self::Human,
            Authority::Run { task, .. } => Self::Run { task: task.clone() },
            Authority::Supervisor { name } => Self::Supervisor { name: name.clone() },
        }
    }
}

/// Why a request must be refused before dispatch.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Refusal {
    /// The request lacks a credential that grants the claimed authority.
    #[error(
        "this request carries no valid owner's token: run the command as the owner, outside an agent's run (AGENTS_HOME/control.token)"
    )]
    InvalidOwnerToken,
    /// A live credential attempted anything other than that run's own gate.
    #[error("a run may ask the daemon only for the gate of its own task ({task})")]
    RunOnlyOwnGate {
        /// The credential's actual task, rather than a client-supplied claim.
        task: TaskId,
        /// The credential's actual live run, for refusal logging.
        run: RunId,
    },
    /// A request on the supervisor socket did not carry a configured supervisor's credential.
    #[error(
        "this request carries no valid supervisor's token: supervisor.sock accepts only a configured supervisor's token"
    )]
    NotASupervisor,
    /// A supervisor's credential tried to use the owner's control socket.
    #[error("a supervisor's token is accepted only on supervisor.sock, not on the owner's control socket")]
    SupervisorTokenOnControl {
        /// The supervisor whose credential was presented.
        name: SupervisorName,
    },
    /// A supervisor asked the daemon for a decision that only the human may make, such as the answer to a security
    /// question. The request changes nothing.
    #[error("{reason}: only the human may decide it")]
    HumanOnly {
        /// The decision that is refused, in words for the reply: the question and its task.
        reason: String,
    },
    /// A supervisor asked for a command that its permissions do not grant, or for a gate, which no supervisor may ask for.
    #[error("this supervisor may not send `{command}`{}", permission_clause(.permission.as_ref()))]
    NotPermitted {
        /// The command's name as the protocol writes it.
        command: &'static str,
        /// The permission that grants the command, or `None` when no supervisor may send it.
        permission: Option<Permission>,
    },
}

/// How a request on the supervisors' socket ended, as the daemon's audit history records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisorRequestOutcome {
    /// The request passed authorization and permissions and reached the dispatch.
    Served,
    /// The request did not carry a configured supervisor's token.
    RefusedWithoutAToken,
    /// The supervisor may not send the command: its permission is missing, or no supervisor may send it.
    RefusedPermission,
    /// The command asks for a decision only the human may make.
    RefusedHumanOnly,
    /// The control authorization refused the request for another reason.
    Refused,
}

impl SupervisorRequestOutcome {
    /// The stable `outcome` field of the `supervisor_requested` audit line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Served => "served",
            Self::RefusedWithoutAToken => "refused_without_a_token",
            Self::RefusedPermission => "refused_permission",
            Self::RefusedHumanOnly => "refused_human_only",
            Self::Refused => "refused",
        }
    }
}

impl Refusal {
    /// The audit outcome of this refusal on the supervisors' socket.
    #[must_use]
    pub const fn supervisor_request_outcome(&self) -> SupervisorRequestOutcome {
        match self {
            Self::InvalidOwnerToken | Self::RunOnlyOwnGate { .. } | Self::SupervisorTokenOnControl { .. } => {
                SupervisorRequestOutcome::Refused
            }
            Self::NotASupervisor => SupervisorRequestOutcome::RefusedWithoutAToken,
            Self::HumanOnly { .. } => SupervisorRequestOutcome::RefusedHumanOnly,
            Self::NotPermitted { .. } => SupervisorRequestOutcome::RefusedPermission,
        }
    }
}

/// The end of the [`Refusal::NotPermitted`] message: the permission the command needs, or that no supervisor may send it.
fn permission_clause(permission: Option<&Permission>) -> String {
    match permission {
        Some(permission) => format!(": it needs the `{}` permission", permission.as_str()),
        None => ": no supervisor may send it, whatever its permissions".to_owned(),
    }
}

/// What a supervisor needs to send one command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SupervisorRule {
    /// Every supervisor may send the command: reads that change nothing.
    Always,
    /// No supervisor may send the command, whatever its permissions.
    Never,
    /// A supervisor may send the command only when its permissions name this permission.
    Needs(Permission),
}

/// The rule of each command for a supervisor; one arm per variant, so a new command needs a decision here.
const fn supervisor_rule(command: &Command) -> SupervisorRule {
    match command {
        Command::Status(_)
        | Command::Show(_)
        | Command::Subscribe(_)
        | Command::History(_)
        | Command::HistoryView(_)
        | Command::Vote { .. }
        | Command::Proposals => SupervisorRule::Always,
        // Lifting a provider hold spends the account again: only the human decides that the provider accepts it.
        Command::Gate(_)
        | Command::ResourceRun(_)
        | Command::WorkerRequests(_)
        | Command::RestartCheck
        | Command::DrainForRestart { .. }
        | Command::Unhold(_) => SupervisorRule::Never,
        Command::Room(request) => match request {
            RoomRequest::Say { .. } | RoomRequest::HostAction { .. } => SupervisorRule::Never,
            RoomRequest::Read { .. }
            | RoomRequest::Post { .. }
            | RoomRequest::Pass { .. }
            | RoomRequest::CarriedPost { .. }
            | RoomRequest::CarriedPass { .. }
            | RoomRequest::PollTurn { .. }
            | RoomRequest::StartTurn { .. } => SupervisorRule::Always,
        },
        Command::Run(_) => SupervisorRule::Needs(Permission::Run),
        Command::Answer(_) => SupervisorRule::Needs(Permission::Answer),
        Command::Stop(_) => SupervisorRule::Needs(Permission::Stop),
        Command::Pause(_) => SupervisorRule::Needs(Permission::Pause),
        Command::Unpause(_) => SupervisorRule::Needs(Permission::Unpause),
        Command::Resume(_) => SupervisorRule::Needs(Permission::Resume),
        Command::Renew(_) => SupervisorRule::Needs(Permission::Renew),
        Command::Say(_) => SupervisorRule::Needs(Permission::Say),
        Command::Remove(_) => SupervisorRule::Needs(Permission::Remove),
        Command::Swap(_) => SupervisorRule::Needs(Permission::Swap),
        Command::Add(_) => SupervisorRule::Needs(Permission::Add),
        Command::Accept(_) => SupervisorRule::Needs(Permission::Accept),
        Command::Notify(_) => SupervisorRule::Needs(Permission::Notify),
    }
}

/// Whether a supervisor holding `permissions` may send `command`.
#[must_use]
pub fn supervisor_may(command: &Command, permissions: &[Permission]) -> bool {
    match supervisor_rule(command) {
        SupervisorRule::Always => true,
        SupervisorRule::Never => false,
        SupervisorRule::Needs(permission) => permissions.contains(&permission),
    }
}

/// Applies a supervisor's permissions to an authority that `authorize` already granted; the authority of every
/// other listener and credential (owner, legacy client, run) passes unchanged.
///
/// # Errors
/// Returns [`Refusal::NotPermitted`] when the supervisor may not send the request's command; its `permission` names
/// the permission the command needs, and is `None` for a command no supervisor may send.
pub fn permit_supervisor(
    authority: Authority,
    request: &Request,
    permissions: &[Permission],
) -> Result<Authority, Refusal> {
    if !matches!(authority, Authority::Supervisor { .. }) || supervisor_may(&request.command, permissions) {
        return Ok(authority);
    }
    let permission = match supervisor_rule(&request.command) {
        SupervisorRule::Needs(permission) => Some(permission),
        SupervisorRule::Always | SupervisorRule::Never => None,
    };
    Err(Refusal::NotPermitted {
        command: request.command.name(),
        permission,
    })
}

/// Decides whether a request may reach the daemon's dispatch.
///
/// The supervisor socket accepts only a configured supervisor's credential, whatever
/// [`TokenRequirement`] says; a missing, owner or run credential is [`Refusal::NotASupervisor`]
/// there. On the control socket run credentials take precedence over supervisor and owner
/// credentials, even if a caller supplies a colliding value; a supervisor's credential is
/// refused there, and a run identity never receives tokenless compatibility. No request or
/// credential is changed or recorded here.
///
/// A supervisor's permissions are not checked here: `authorize` grants the supervisor its
/// authority, and the caller then applies [`permit_supervisor`] to that authority before dispatch.
/// The access gate of the daemon does both, so a command the permissions do not grant is refused
/// before any dispatch.
///
/// # Errors
/// Returns [`Refusal::NotASupervisor`] for a request on the supervisor socket without a
/// configured supervisor's credential. Returns [`Refusal::SupervisorTokenOnControl`] when a
/// supervisor's credential is presented on the control socket. Returns
/// [`Refusal::InvalidOwnerToken`] for missing required, wrong, expired or stale credentials, or
/// an unauthenticated run identity. Returns [`Refusal::RunOnlyOwnGate`] when a live run
/// credential asks for another task, another command or claims another task.
pub fn authorize(
    request: &Request,
    listener: Listener,
    requirement: TokenRequirement,
    owner: &ControlToken,
    runs: &[LiveRun<'_>],
    supervisors: &[LiveSupervisor<'_>],
) -> Result<Authority, Refusal> {
    // Audit authorship requires positive owner proof even when ordinary control reads are optional.
    if matches!(request.command, Command::Room(RoomRequest::HostAction { .. })) {
        return if listener == Listener::Control
            && matches!(request.client, Client::Cli)
            && request.token.as_ref().is_some_and(|token| owner.authenticates(token))
        {
            Ok(Authority::Owner)
        } else {
            Err(Refusal::InvalidOwnerToken)
        };
    }
    match listener {
        Listener::Supervisor => {
            let Some(token) = &request.token else {
                return Err(Refusal::NotASupervisor);
            };
            supervisors
                .iter()
                .find(|supervisor| supervisor.token.authenticates(token))
                .map(|supervisor| Authority::Supervisor {
                    name: supervisor.name.clone(),
                })
                .ok_or(Refusal::NotASupervisor)
        }
        Listener::Control => authorize_control(request, requirement, owner, runs, supervisors),
    }
}

/// Decides one request on the owner's control socket.
fn authorize_control(
    request: &Request,
    requirement: TokenRequirement,
    owner: &ControlToken,
    runs: &[LiveRun<'_>],
    supervisors: &[LiveSupervisor<'_>],
) -> Result<Authority, Refusal> {
    let Some(token) = &request.token else {
        return match (&request.client, requirement) {
            (Client::Cli | Client::Dashboard { .. }, TokenRequirement::Optional) => Ok(Authority::Legacy),
            (Client::Cli | Client::Dashboard { .. }, TokenRequirement::Required)
            | (Client::Run { .. }, TokenRequirement::Optional | TokenRequirement::Required) => {
                Err(Refusal::InvalidOwnerToken)
            }
        };
    };
    if let Some(live) = runs.iter().find(|live| live.token.authenticates(token)) {
        let matches_identity = match &request.client {
            Client::Cli | Client::Dashboard { .. } => true,
            Client::Run { task } => task == live.task,
        };
        if matches_identity && asks_own_task_command(&request.command, live.task) {
            return Ok(Authority::Run {
                task: live.task.clone(),
                run: live.run.clone(),
            });
        }
        return Err(Refusal::RunOnlyOwnGate {
            task: live.task.clone(),
            run: live.run.clone(),
        });
    }
    if let Some(supervisor) = supervisors
        .iter()
        .find(|supervisor| supervisor.token.authenticates(token))
    {
        return Err(Refusal::SupervisorTokenOnControl {
            name: supervisor.name.clone(),
        });
    }
    match &request.client {
        Client::Cli | Client::Dashboard { .. } if owner.authenticates(token) => Ok(Authority::Owner),
        Client::Cli | Client::Dashboard { .. } | Client::Run { .. } => Err(Refusal::InvalidOwnerToken),
    }
}

/// Keeps newly added commands subject to an explicit authorization decision.
fn asks_own_task_command(command: &Command, task: &TaskId) -> bool {
    match command {
        Command::Gate(gate) => &gate.task == task,
        Command::WorkerRequests(request) => &request.task == task,
        Command::ResourceRun(request) => &request.task == task,
        Command::Run(_)
        | Command::Status(_)
        | Command::Show(_)
        | Command::Answer(_)
        | Command::Stop(_)
        | Command::Pause(_)
        | Command::Unpause(_)
        | Command::Resume(_)
        | Command::Renew(_)
        | Command::Say(_)
        | Command::Subscribe(_)
        | Command::Remove(_)
        | Command::Swap(_)
        | Command::Add(_)
        | Command::Accept(_)
        | Command::RestartCheck
        | Command::DrainForRestart { .. }
        | Command::Unhold(_)
        | Command::Notify(_)
        | Command::History(_)
        | Command::HistoryView(_)
        | Command::Room(_)
        | Command::Vote { .. }
        | Command::Proposals => false,
    }
}
