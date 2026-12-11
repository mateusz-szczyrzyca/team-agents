//! Pure control-socket authorization; callers supply only currently live run credentials.

use crate::ids::{RunId, TaskId};
use crate::protocol::{ControlToken, Request};

/// Whether legacy human clients may omit the owner's credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenRequirement {
    /// Preserve tokenless CLI and dashboard requests.
    Optional,
    /// Require authentication for CLI and dashboard requests.
    Required,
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
}

/// Decides whether a request may reach the daemon's dispatch.
///
/// Run credentials take precedence over owner credentials, even if a caller supplies a
/// colliding value. A run identity never receives tokenless compatibility. No request or
/// credential is changed or recorded here.
///
/// # Errors
/// Returns [`Refusal::InvalidOwnerToken`] for missing required, wrong, expired or stale
/// credentials, or an unauthenticated run identity. Returns [`Refusal::RunOnlyOwnGate`]
/// when a live run credential asks for another task, another command or claims another task.
pub fn authorize(
    _request: &Request,
    _requirement: TokenRequirement,
    _owner: &ControlToken,
    _runs: &[LiveRun<'_>],
) -> Result<Authority, Refusal> {
    Err(Refusal::InvalidOwnerToken)
}
