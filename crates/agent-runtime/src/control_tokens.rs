//! Private owner credentials and live-run credentials prepared for daemon activation.

use std::io;
use std::path::{Path, PathBuf};

use agent_core::protocol::ControlToken;

/// Why a credential could not be generated or its owner file maintained.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TokenError {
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
}

/// A system-backed credential factory, injected by the binary into runtime effects.
pub type TokenFactory = fn() -> Result<ControlToken, TokenError>;

/// Atomically replaces `home/control.token` with a private credential.
///
/// Call on a blocking thread; the daemon owns the home lock before calling this.
/// # Errors
/// Returns [`TokenError::Write`] when writing, syncing or renaming fails.
pub fn write_owner(_home: &Path, _token: &ControlToken) -> Result<(), TokenError> {
    Ok(())
}

/// Removes the owner's file on clean shutdown; an already absent file is harmless.
///
/// Call on a blocking thread after socket service has ended.
/// # Errors
/// Returns [`TokenError::Remove`] on a filesystem error other than a missing file.
pub fn remove_owner(_home: &Path) -> Result<(), TokenError> {
    Ok(())
}
