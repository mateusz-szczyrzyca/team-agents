//! Relocates `<common>/packed-refs` behind a relative symlink into `<common>/packed-refs.d/` so sandboxed git runs
//! can update packed refs while the top level of the git common directory stays read-only (#760).

use std::io;
use std::path::Path;

/// Outcome of preparing `<common>/packed-refs` for a sandboxed run.
///
/// Relocation never aborts a run: any non-ready outcome is logged once and the run proceeds.
#[derive(Debug)]
pub(super) enum PackedRefsOutcome {
    /// `<common>/packed-refs` is now (or was already) the relative symlink `packed-refs.d/packed-refs`.
    Ready,
    /// `<common>/packed-refs.lock` already existed, so nothing was changed.
    Busy,
    /// `<common>/packed-refs` was neither missing, a regular file, nor the expected symlink; nothing was changed.
    Unexpected,
    /// A filesystem operation failed while relocating `packed-refs`.
    Failed {
        /// Short label for the failing filesystem step.
        operation: &'static str,
        /// Underlying OS error.
        source: io::Error,
    },
}

/// Ensures `<common>/packed-refs` is a relative symlink to `packed-refs.d/packed-refs` so git's lockfile lands inside
/// the writable `packed-refs.d/` directory rather than the read-only `<common>` top level.
pub(super) fn prepare_packed_refs(_common: &Path) -> PackedRefsOutcome {
    PackedRefsOutcome::Failed {
        operation: "stub",
        source: io::Error::other("not implemented"),
    }
}

#[cfg(test)]
mod tests;
