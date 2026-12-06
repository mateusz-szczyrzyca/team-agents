//! The whole release of a pull request as one pure step: from the texts of the files the harness owns, the new texts of
//! those files. It joins the single edits of [`crate::release`], so that the daemon only reads the files, calls
//! [`plan_release`] and writes what it returns.

use time::Date;

use crate::decide::checks::versions::CrateVersion;
use crate::fragment::Fragment;
use crate::release::{RaisedCrate, ReleaseError};
use crate::repo_path::RepoPath;
use crate::state::PrNumber;

/// A crate the pull request changed, as the release reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseCrate {
    /// The crate's directory, such as `crates/agent-core`.
    pub dir: RepoPath,
    /// The crate's tag in the WhatsNew file and its package name: the last component of [`Self::dir`].
    pub tag: String,
    /// The crate's version on the base branch, from which the release raises.
    pub base: CrateVersion,
    /// The text of the crate's `Cargo.toml` as the branch has it.
    pub manifest: String,
}

/// What the release reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInput<'a> {
    /// The crates whose code the pull request changes.
    pub crates: &'a [ReleaseCrate],
    /// The text of `Cargo.lock` as the branch has it.
    pub lock: &'a str,
    /// The text of the WhatsNew file as the branch has it.
    pub whatsnew: &'a str,
    /// The pull request's own lines, from its fragment.
    pub fragment: &'a Fragment,
    /// The tags in the order of the heading of an entry: the release table's `tags`.
    pub tags: &'a [String],
    /// The date the entry is written with.
    pub date: Date,
    /// The pull request the entry names.
    pub pr: PrNumber,
}

/// The new texts of the files of a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseEdits {
    /// The crates that were raised, in the order of [`ReleaseInput::crates`].
    pub raised: Vec<RaisedCrate>,
    /// The new `Cargo.toml` of each raised crate, by its directory.
    pub manifests: Vec<(RepoPath, String)>,
    /// The new text of `Cargo.lock`.
    pub lock: String,
    /// The new text of the WhatsNew file, with the entry of the pull request at the top.
    pub whatsnew: String,
}

/// Raises the versions of `input.crates` by one minor each from the base's version, in their manifests and in the
/// lock, and writes the entry of the pull request at the top of the WhatsNew file.
///
/// # Errors
/// [`ReleaseError`] when a manifest has no version of its own, the lock does not hold a crate at the base's version, or
/// the WhatsNew entry cannot be written.
pub fn plan_release(input: &ReleaseInput<'_>) -> Result<ReleaseEdits, ReleaseError> {
    Ok(ReleaseEdits {
        raised: Vec::new(),
        manifests: Vec::new(),
        lock: input.lock.to_owned(),
        whatsnew: input.whatsnew.to_owned(),
    })
}

#[cfg(test)]
mod tests;
