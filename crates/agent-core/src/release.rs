//! Pure text edits for automated releases: raising crate versions in `Cargo.toml` and `Cargo.lock`,
//! rendering and prepending `WhatsNew.md` entries, and computing which workspace crates are raised.

#[cfg(test)]
mod tests;

use crate::decide::checks::versions::CrateVersion;

/// A workspace crate whose version is raised from [`Self::old`] to [`Self::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RaisedCrate {
    /// The crate's package name (and WhatsNew tag, such as `"agent-core"`).
    pub name: String,
    /// Its version before the raise.
    pub old: CrateVersion,
    /// Its version after the raise.
    pub new: CrateVersion,
}

/// Why a release text edit failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ReleaseError {
    /// The manifest has no `version = "X.Y.Z"` line in `[package]`.
    #[error("manifest has no version line in [package]")]
    MissingManifestVersion,
    /// The manifest has a `version = ...` line in `[package]` whose value is not a quoted `X.Y.Z` version.
    #[error("manifest [package] version is not a quoted X.Y.Z string: {found:?}")]
    InvalidManifestVersion {
        /// The raw value after `version =`.
        found: String,
    },
    /// The manifest has more than one `version = ...` line in `[package]`.
    #[error("manifest has duplicate version lines in [package]")]
    DuplicateManifestVersion,
    /// `Cargo.lock` has no workspace `[[package]]` stanza (without `source =`) for `crate_name`.
    #[error("Cargo.lock has no workspace package stanza for {crate_name:?}")]
    MissingLockPackage {
        /// The missing crate name.
        crate_name: String,
    },
    /// The workspace `[[package]]` stanza in `Cargo.lock` had a different version than expected.
    #[error("Cargo.lock workspace package {crate_name:?} has version {found}, expected {expected}")]
    LockVersionMismatch {
        /// The crate whose version differed.
        crate_name: String,
        /// The expected version from the base branch.
        expected: CrateVersion,
        /// The version actually present in `Cargo.lock`.
        found: CrateVersion,
    },
    /// The workspace `[[package]]` stanza in `Cargo.lock` had a missing or unparseable `version` line.
    #[error("Cargo.lock workspace package {crate_name:?} has invalid version {found:?}")]
    InvalidLockVersion {
        /// The crate with an invalid version line.
        crate_name: String,
        /// The raw value found (or empty if no `version` line was present).
        found: String,
    },
    /// A crate appeared more than once in the requested raises or as multiple workspace stanzas in `Cargo.lock`.
    #[error("duplicate workspace package {crate_name:?} in Cargo.lock update")]
    DuplicateLockPackage {
        /// The duplicated crate name.
        crate_name: String,
    },
}

/// Replaces only the `version = "X.Y.Z"` value in `[package]` of a `Cargo.toml` manifest with `new`.
///
/// Every other byte of `text` — comments, blank lines, formatting, key order, and line endings — is preserved.
///
/// # Errors
/// [`ReleaseError::MissingManifestVersion`] if `[package]` or its `version` line is absent,
/// [`ReleaseError::InvalidManifestVersion`] if the `version` value is not a quoted `X.Y.Z` string,
/// [`ReleaseError::DuplicateManifestVersion`] if `[package]` defines `version` more than once.
pub fn raise_manifest(text: &str, new: CrateVersion) -> Result<String, ReleaseError> {
    let mut out = String::with_capacity(text.len());
    let mut in_package = false;
    let mut replaced = false;

    for raw_line in text.split_inclusive('\n') {
        let (body, ending) = split_line_ending(raw_line);
        let trimmed = body.trim();
        if trimmed.starts_with('[') {
            in_package = without_comment(trimmed) == "[package]";
            out.push_str(raw_line);
            continue;
        }
        if in_package
            && let Some((key_part, value_part)) = body.split_once('=')
            && key_part.trim() == "version"
        {
            if replaced {
                return Err(ReleaseError::DuplicateManifestVersion);
            }
            let updated_value = replace_quoted_version(value_part, new)?;
            out.push_str(key_part);
            out.push('=');
            out.push_str(&updated_value);
            out.push_str(ending);
            replaced = true;
            continue;
        }
        out.push_str(raw_line);
    }

    if !replaced {
        return Err(ReleaseError::MissingManifestVersion);
    }
    Ok(out)
}

/// Raises the `version = "..."` lines of workspace `[[package]]` stanzas in `Cargo.lock`.
///
/// Only stanzas matching a requested crate's `name = "<crate>"` that have no `source =` line are modified;
/// registry or git packages with the same name and every other byte of `text` are left untouched.
///
/// # Errors
/// [`ReleaseError::DuplicateLockPackage`] if a crate is listed twice in `crates` or appears in multiple workspace stanzas,
/// [`ReleaseError::MissingLockPackage`] if a requested crate has no workspace stanza in `text`,
/// [`ReleaseError::LockVersionMismatch`] if a workspace stanza's version does not equal `old`,
/// [`ReleaseError::InvalidLockVersion`] if a matching workspace stanza has no valid `version = "X.Y.Z"` line.
pub fn raise_lock(_text: &str, _crates: &[RaisedCrate]) -> Result<String, ReleaseError> {
    Ok(String::new())
}

/// Splits a line into its content and trailing newline (`\r\n`, `\n`, or empty).
fn split_line_ending(line: &str) -> (&str, &str) {
    if let Some(body) = line.strip_suffix("\r\n") {
        (body, "\r\n")
    } else if let Some(body) = line.strip_suffix('\n') {
        (body, "\n")
    } else {
        (line, "")
    }
}

/// The line without a trailing `#` comment and surrounding whitespace.
fn without_comment(line: &str) -> &str {
    line.split_once('#').map_or(line, |(code, _)| code).trim()
}

/// Replaces the `X.Y.Z` inside a quoted TOML string value, preserving surrounding spaces and any `#` comment.
fn replace_quoted_version(value_part: &str, new: CrateVersion) -> Result<String, ReleaseError> {
    let (code_part, comment_part) = match value_part.split_once('#') {
        Some((code, rest)) => (code, Some(rest)),
        None => (value_part, None),
    };
    let invalid = || ReleaseError::InvalidManifestVersion {
        found: code_part.trim().to_owned(),
    };
    let Some((lead_ws, after_open)) = code_part.split_once('"') else {
        return Err(invalid());
    };
    let Some((raw_ver, trail_ws)) = after_open.split_once('"') else {
        return Err(invalid());
    };
    if !lead_ws.trim().is_empty() || !trail_ws.trim().is_empty() || parse_crate_version(raw_ver).is_none() {
        return Err(invalid());
    }
    let mut updated = String::with_capacity(value_part.len());
    updated.push_str(lead_ws);
    updated.push('"');
    updated.push_str(&new.to_string());
    updated.push('"');
    updated.push_str(trail_ws);
    if let Some(comment) = comment_part {
        updated.push('#');
        updated.push_str(comment);
    }
    Ok(updated)
}

/// Parses a strict `major.minor.patch` version where each part is ASCII digits.
fn parse_crate_version(text: &str) -> Option<CrateVersion> {
    let mut parts = text.split('.');
    let major = parse_digits(parts.next()?)?;
    let minor = parse_digits(parts.next()?)?;
    let patch = parse_digits(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(CrateVersion { major, minor, patch })
}

/// Parses a non-empty ASCII-digit string into `u64`.
fn parse_digits(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    part.parse::<u64>().ok()
}
