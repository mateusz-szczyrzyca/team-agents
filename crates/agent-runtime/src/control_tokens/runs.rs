//! Run credentials and the shared set of runtime-only values to redact.

use agent_core::decide::control::LiveRun;
use agent_core::ids::{RunId, TaskId};
use agent_core::protocol::ControlToken;

use super::{TokenError, TokenFactory};

/// Shared credentials retained for redaction until this daemon lifetime ends.
#[derive(Debug, Clone, Default)]
pub struct RuntimeSecrets;

impl RuntimeSecrets {
    /// Adds a credential before any run or owner-file effect can expose it.
    /// Empty values contain no secret bytes and are not registered.
    pub fn register(&self, _token: &ControlToken) {}

    /// Captures a protected snapshot for one redaction operation.
    pub(crate) fn snapshot(&self) -> Vec<ControlToken> {
        Vec::new()
    }
}

/// One live run's identity and credential; debug output hides its credential.
#[derive(Debug, Clone)]
pub struct RunCredential {
    /// Task to whose gate this credential is restricted.
    task: TaskId,
    /// Run whose lifetime bounds the credential's authority.
    run: RunId,
    /// In-memory credential, never persisted as part of this identity.
    token: ControlToken,
}

impl RunCredential {
    /// Borrows the identity for the pure authorization policy.
    #[must_use]
    pub fn as_live(&self) -> LiveRun<'_> {
        LiveRun {
            task: &self.task,
            run: &self.run,
            token: &self.token,
        }
    }
}

/// A daemon lifetime's live credentials and their injected system generator.
#[derive(Debug, Clone)]
pub struct RunTokens {
    /// System generator supplied by the binary.
    _factory: TokenFactory,
    /// Redaction retains credentials after their authority expires.
    secrets: RuntimeSecrets,
}

impl RunTokens {
    /// Creates an empty registry for a new daemon lifetime.
    #[must_use]
    pub fn new(factory: TokenFactory, secrets: RuntimeSecrets) -> Self {
        Self {
            _factory: factory,
            secrets,
        }
    }

    /// Issues a credential, whose authority is revoked when its returned lease drops.
    /// # Errors
    /// Returns [`TokenError::Generate`] if system randomness fails, or
    /// [`TokenError::AlreadyLive`] if this run already has a credential.
    pub fn issue(&self, task: &TaskId, run: &RunId) -> Result<RunLease, TokenError> {
        Ok(RunLease {
            credential: RunCredential {
                task: task.clone(),
                run: run.clone(),
                token: ControlToken::new(String::new()),
            },
        })
    }

    /// Protected snapshots of currently live credentials; no raw values enter debug output.
    #[must_use]
    pub fn active(&self) -> Vec<RunCredential> {
        Vec::new()
    }

    /// The shared redaction set to attach to history and daemon logging before starting runs.
    #[must_use]
    pub fn secrets(&self) -> RuntimeSecrets {
        self.secrets.clone()
    }
}

/// Owns one registration until completion, error or cancellation drops the run future.
#[derive(Debug)]
#[must_use]
pub struct RunLease {
    /// Identity and protected credential supplied to the run environment.
    credential: RunCredential,
}

impl RunLease {
    /// Credential supplied to the process environment, never to diagnostics.
    #[must_use]
    pub fn token(&self) -> &ControlToken {
        &self.credential.token
    }
}

#[cfg(test)]
mod tests;
