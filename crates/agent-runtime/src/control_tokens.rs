//! Private owner credentials and live-run credentials prepared for daemon activation.

use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use agent_core::protocol::ControlToken;

mod lock;
mod runs;
mod scrub;
mod stored;
mod supervisors;
pub use lock::{RunTokenLock, acquire_run_token_lock};
pub use runs::{RunCredential, RunLease, RunTokens, RuntimeSecrets};
pub use scrub::{ScrubError, scrub_file};
pub(crate) use stored::scrub_files;
pub use stored::{
    RUN_TOKENS_DIR, RecoveredRunToken, RunTokenRecovery, StoredRunToken, recover_run_tokens, remove_run_token,
    run_token_dir, stored_run_tokens, write_run_token,
};
pub use supervisors::{SUPERVISOR_TOKEN_FILE, SUPERVISORS_DIR, write_supervisor_tokens};

/// Owner credentials may be read and written only by their owner.
const OWNER_MODE: u32 = 0o600;

/// Why a credential could not be generated or its owner file maintained.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TokenError {
    /// A run cannot own two simultaneous credential leases.
    #[error("control credential already live for run {run}")]
    AlreadyLive {
        /// Run whose existing authority must be retained.
        run: agent_core::ids::RunId,
    },
    /// The operating system could not supply random bytes.
    #[error("cannot generate control credential")]
    Generate {
        /// Entropy source failure.
        source: io::Error,
    },
    /// Creating or atomically replacing the owner credential failed.
    #[error("cannot write owner credential {path:?}")]
    Write {
        /// Owner credential destination.
        path: PathBuf,
        /// Filesystem failure.
        source: io::Error,
    },
    /// Removing the owner credential failed.
    #[error("cannot remove owner credential {path:?}")]
    Remove {
        /// Owner credential destination.
        path: PathBuf,
        /// Filesystem failure.
        source: io::Error,
    },
    /// Listing the directory of the run tokens failed.
    #[error("cannot list run tokens in {path:?}")]
    List {
        /// Directory that was being listed.
        path: PathBuf,
        /// Filesystem failure.
        source: io::Error,
    },
    /// The lock that keeps run tokens apart from the debug collection cannot be opened or taken.
    #[error("cannot lock the run tokens at {path:?}")]
    Lock {
        /// Lock file that was being opened or locked.
        path: PathBuf,
        /// Filesystem failure.
        source: io::Error,
    },
    /// Reading a run token file failed.
    #[error("cannot read run token {path:?}")]
    Read {
        /// Token file that was being read.
        path: PathBuf,
        /// Filesystem failure.
        source: io::Error,
    },
    /// Creating or replacing a supervisor's token directory or file failed.
    #[error("cannot write supervisor credential {path:?}")]
    SupervisorWrite {
        /// Supervisor credential directory or file that was being written.
        path: PathBuf,
        /// Filesystem failure.
        source: io::Error,
    },
    /// Removing a stale supervisor's token directory failed.
    #[error("cannot remove supervisor credential {path:?}")]
    SupervisorRemove {
        /// Stale supervisor directory that was being removed.
        path: PathBuf,
        /// Filesystem failure.
        source: io::Error,
    },
    /// Listing the directory of the supervisor tokens failed.
    #[error("cannot list supervisor credentials in {path:?}")]
    SupervisorList {
        /// Directory that was being listed.
        path: PathBuf,
        /// Filesystem failure.
        source: io::Error,
    },
}

/// A system-backed credential factory, injected by the binary into runtime effects.
pub type TokenFactory = fn() -> Result<ControlToken, TokenError>;

/// Atomically replaces `home/control.token` with a private credential.
///
/// Call on a blocking thread; the daemon owns the home lock before calling this.
/// # Errors
/// Returns [`TokenError::Write`] when writing, syncing or renaming fails.
pub fn write_owner(home: &Path, token: &ControlToken) -> Result<(), TokenError> {
    let path = home.join("control.token");
    let write = || -> io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(home)?;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(OWNER_MODE))?;
        file.write_all(token.expose().as_bytes())?;
        file.flush()?;
        file.as_file().sync_all()?;
        file.persist(&path).map_err(|failed| failed.error)?;
        std::fs::File::open(home)?.sync_all()
    };
    write().map_err(|source| TokenError::Write { path, source })
}

/// Removes the owner's file on clean shutdown; an already absent file is harmless.
///
/// Call on a blocking thread after socket service has ended.
/// # Errors
/// Returns [`TokenError::Remove`] on a filesystem error other than a missing file.
pub fn remove_owner(home: &Path) -> Result<(), TokenError> {
    let path = home.join("control.token");
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(TokenError::Remove { path, source }),
    }
}
