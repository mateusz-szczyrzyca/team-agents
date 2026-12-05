//! Setting aside stray questions files before the harness writes its own question at the same number.

use std::io;
use std::num::NonZeroU32;
use std::path::PathBuf;

use agent_core::ids::TaskId;
use agent_runtime::store::Home;

/// What [`set_aside_stray`] did with any file already at the target questions path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SetAside {
    /// No file existed at the questions path.
    Empty,
    /// The existing file already held the exact text about to be written.
    Same,
    /// A different existing file was renamed to this set-aside path.
    Moved(PathBuf),
}

/// Why a stray questions file could not be inspected or moved aside.
#[derive(Debug, thiserror::Error)]
#[cfg_attr(not(test), expect(dead_code, reason = "wired in the GREEN commit of item 2.1"))]
pub(super) enum SetAsideError {
    /// Reading the existing questions file failed.
    #[error("cannot read questions file {path:?}")]
    Read {
        /// The path that could not be read.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// Checking whether a candidate set-aside path already exists failed.
    #[error("cannot inspect set-aside path {path:?}")]
    Probe {
        /// The candidate set-aside path.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// Renaming the stray questions file to its set-aside path failed.
    #[error("cannot move stray questions file {path:?} aside")]
    Rename {
        /// The stray questions file path.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// All `u32` set-aside copy numbers are already taken.
    #[error("no set-aside copy number left for {path:?}")]
    Exhausted {
        /// The stray questions file path.
        path: PathBuf,
    },
}

/// Moves aside any existing file at `task`'s questions path `number` whose bytes differ from `text`, so the harness
/// never overwrites an agent's questions file.
///
/// # Errors
/// [`SetAsideError`] when reading, probing candidate paths, or renaming fails, or when no copy number remains.
#[cfg_attr(not(test), expect(dead_code, reason = "wired in the GREEN commit of item 2.1"))]
pub(super) async fn set_aside_stray(
    _home: &Home,
    _task: &TaskId,
    _number: NonZeroU32,
    _text: &str,
) -> Result<SetAside, SetAsideError> {
    Ok(SetAside::Moved(PathBuf::from("stub")))
}

#[cfg(test)]
mod tests;
