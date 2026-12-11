//! Run credentials and the shared set of runtime-only values to redact.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use agent_core::decide::control::LiveRun;
use agent_core::ids::{RunId, TaskId};
use agent_core::protocol::ControlToken;

use super::{TokenError, TokenFactory};

/// How many expired credentials stay in the redaction set. Expired credentials cannot authorize anything,
/// so the oldest one is dropped first; live credentials are never dropped by this bound.
pub(crate) const EXPIRED_TOKEN_LIMIT: usize = 64;

/// Credentials held for redaction: the live ones and a bounded number of expired ones.
#[derive(Debug, Default)]
struct Retained {
    /// Credentials whose authority is still held by a live lease.
    live: Vec<ControlToken>,
    /// Credentials whose lease ended, oldest first, at most [`EXPIRED_TOKEN_LIMIT`].
    expired: VecDeque<ControlToken>,
}

/// Shared credentials retained for redaction until this daemon lifetime ends, bounded for expired ones.
#[derive(Debug, Clone, Default)]
pub struct RuntimeSecrets {
    /// Protected values shared by every writer and fallback sink.
    values: Arc<Mutex<Retained>>,
}

impl RuntimeSecrets {
    /// Adds a credential before any run or owner-file effect can expose it.
    /// Empty values contain no secret bytes and are not registered.
    pub fn register(&self, token: &ControlToken) {
        if token.expose().is_empty() {
            return;
        }
        let mut values = locked(&self.values);
        if !values.live.contains(token) && !values.expired.contains(token) {
            values.live.push(token.clone());
        }
    }

    /// Moves a credential whose authority ended into the bounded set of expired credentials.
    /// A credential that is not live is left as it is.
    pub(crate) fn retire(&self, token: &ControlToken) {
        let mut values = locked(&self.values);
        let Some(at) = values.live.iter().position(|live| live == token) else {
            return;
        };
        let retired = values.live.remove(at);
        values.expired.push_back(retired);
        while values.expired.len() > EXPIRED_TOKEN_LIMIT {
            drop(values.expired.pop_front());
        }
    }

    /// Captures a protected snapshot for one redaction operation: live credentials first, then expired ones.
    pub(crate) fn snapshot(&self) -> Vec<ControlToken> {
        let values = locked(&self.values);
        values.live.iter().chain(values.expired.iter()).cloned().collect()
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
    factory: TokenFactory,
    /// Registrations exist only while their leases are held.
    live: Arc<Mutex<BTreeMap<RunId, RunCredential>>>,
    /// Redaction retains credentials after their authority expires.
    secrets: RuntimeSecrets,
}

impl RunTokens {
    /// Creates an empty registry for a new daemon lifetime.
    #[must_use]
    pub fn new(factory: TokenFactory, secrets: RuntimeSecrets) -> Self {
        Self {
            factory,
            live: Arc::new(Mutex::new(BTreeMap::new())),
            secrets,
        }
    }

    /// Issues a credential, whose authority is revoked when its returned lease drops.
    /// # Errors
    /// Returns [`TokenError::Generate`] if system randomness fails, or
    /// [`TokenError::AlreadyLive`] if this run already has a credential.
    pub fn issue(&self, task: &TaskId, run: &RunId) -> Result<RunLease, TokenError> {
        let token = (self.factory)()?;
        let mut live = locked(&self.live);
        if live.contains_key(run) {
            return Err(TokenError::AlreadyLive { run: run.clone() });
        }
        self.secrets.register(&token);
        let credential = RunCredential {
            task: task.clone(),
            run: run.clone(),
            token,
        };
        drop(live.insert(run.clone(), credential.clone()));
        Ok(RunLease {
            credential,
            live: Arc::clone(&self.live),
            secrets: self.secrets.clone(),
        })
    }

    /// Protected snapshots of currently live credentials; no raw values enter debug output.
    #[must_use]
    pub fn active(&self) -> Vec<RunCredential> {
        locked(&self.live).values().cloned().collect()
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
    /// The registry to revoke when this lease drops.
    live: Arc<Mutex<BTreeMap<RunId, RunCredential>>>,
    /// Identity and protected credential supplied to the run environment.
    credential: RunCredential,
    /// The redaction set that keeps this credential, moved to its expired part when the lease drops.
    secrets: RuntimeSecrets,
}

impl RunLease {
    /// Credential supplied to the process environment, never to diagnostics.
    #[must_use]
    pub fn token(&self) -> &ControlToken {
        &self.credential.token
    }
}

impl Drop for RunLease {
    fn drop(&mut self) {
        locked(&self.live).retain(|run, _| run != &self.credential.run);
        self.secrets.retire(&self.credential.token);
    }
}

/// These collections change only through complete insertions or removals. Recovery after
/// poisoning retains all entries, so redaction never silently loses a registered secret.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[cfg(test)]
mod tests;
