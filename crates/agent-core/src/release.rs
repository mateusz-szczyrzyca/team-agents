//! Pure text edits for automated releases: raising crate versions in `Cargo.toml` and `Cargo.lock`,
//! rendering and prepending `WhatsNew.md` entries, and computing which workspace crates are raised.

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use time::Date;

use crate::decide::checks::versions::CrateVersion;
use crate::fragment::Fragment;
use crate::repo_path::RepoPath;
use crate::state::PrNumber;

/// A versioned crate directory and its version on the base branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseCrateVersion {
    /// The crate's directory in the repository, such as `crates/agent-core`.
    pub dir: RepoPath,
    /// The crate's package name (and `WhatsNew` tag, such as `"agent-core"`).
    pub name: String,
    /// Its version on the base branch.
    pub version: CrateVersion,
}

/// A workspace crate whose version is raised from [`Self::old`] to [`Self::new`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RaisedCrate {
    /// The crate's package name (and `WhatsNew` tag, such as `"agent-core"`).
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
    /// The `WhatsNew` entry passed to [`prepend_entry`] was empty or whitespace-only.
    #[error("WhatsNew entry must not be empty")]
    EmptyEntry,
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
pub fn raise_lock(text: &str, crates: &[RaisedCrate]) -> Result<String, ReleaseError> {
    let mut targets: HashMap<&str, (&RaisedCrate, bool)> = HashMap::with_capacity(crates.len());
    for req in crates {
        if targets.insert(req.name.as_str(), (req, false)).is_some() {
            return Err(ReleaseError::DuplicateLockPackage {
                crate_name: req.name.clone(),
            });
        }
    }
    if crates.is_empty() {
        return Ok(text.to_owned());
    }

    let mut out = String::with_capacity(text.len());
    let mut stanza: Vec<&str> = Vec::new();
    let mut in_package = false;

    for raw_line in text.split_inclusive('\n') {
        let (body, _) = split_line_ending(raw_line);
        let trimmed = body.trim();
        if trimmed.starts_with('[') {
            if in_package {
                flush_lock_stanza(&stanza, &mut targets, &mut out)?;
                stanza.clear();
            }
            if without_comment(trimmed) == "[[package]]" {
                in_package = true;
                stanza.push(raw_line);
            } else {
                in_package = false;
                out.push_str(raw_line);
            }
            continue;
        }
        if in_package {
            stanza.push(raw_line);
        } else {
            out.push_str(raw_line);
        }
    }
    if in_package {
        flush_lock_stanza(&stanza, &mut targets, &mut out)?;
    }

    for req in crates {
        let seen = targets.get(req.name.as_str()).is_some_and(|(_, seen)| *seen);
        if !seen {
            return Err(ReleaseError::MissingLockPackage {
                crate_name: req.name.clone(),
            });
        }
    }
    Ok(out)
}

/// Inserts `entry` into `whatsnew_text` right before the first `## ` heading with one blank line around it.
///
/// When `whatsnew_text` has no `## ` line, `entry` is placed after the introduction separated by one blank line.
///
/// # Errors
/// [`ReleaseError::EmptyEntry`] if `entry` is empty or contains only whitespace.
pub fn prepend_entry(whatsnew_text: &str, entry: &str) -> Result<String, ReleaseError> {
    let trimmed_entry = entry.trim_matches(['\r', '\n']);
    if trimmed_entry.trim().is_empty() {
        return Err(ReleaseError::EmptyEntry);
    }

    let mut before = String::new();
    let mut after = String::new();
    let mut found_h2 = false;
    for raw_line in whatsnew_text.split_inclusive('\n') {
        if !found_h2 && raw_line.starts_with("## ") {
            found_h2 = true;
        }
        if found_h2 {
            after.push_str(raw_line);
        } else {
            before.push_str(raw_line);
        }
    }

    let intro = before.trim_end_matches(['\r', '\n']);
    let mut out = String::with_capacity(
        whatsnew_text
            .len()
            .saturating_add(trimmed_entry.len())
            .saturating_add(4),
    );
    if !intro.is_empty() {
        out.push_str(intro);
        out.push_str("\n\n");
    }
    out.push_str(trimmed_entry);
    if found_h2 {
        out.push_str("\n\n");
        out.push_str(&after);
    } else {
        out.push('\n');
    }
    Ok(out)
}

/// Computes the raised versions for every crate in `base_versions` whose directory is in `changed_dirs`,
/// setting `new = old.raised()`.
#[must_use]
pub fn raised_crates(changed_dirs: &[RepoPath], base_versions: &[BaseCrateVersion]) -> Vec<RaisedCrate> {
    let changed: HashSet<&RepoPath> = changed_dirs.iter().collect();
    base_versions
        .iter()
        .filter(|base| changed.contains(&base.dir))
        .map(|base| RaisedCrate {
            name: base.name.clone(),
            old: base.version,
            new: base.version.raised(),
        })
        .collect()
}

/// Renders a `WhatsNew.md` release entry from the raised crates, date, pull request number, and parsed fragment.
///
/// The heading lists the raised crates in `tag_order` (with any crate absent from `tag_order` after them in input
/// order), formatted as `## <crate> <version> · ... — DD.MM.YYYY — PR #<number>`. Each non-empty section of `fragment`
/// follows in standard `WhatsNew` order (`New features`, `Bug fixes`, `Enhancements`, `Configuration`), with one blank
/// line between sections and a trailing newline.
#[must_use]
pub fn whatsnew_entry(
    raised: &[RaisedCrate],
    tag_order: &[String],
    date: Date,
    pr: PrNumber,
    fragment: &Fragment,
) -> String {
    let mut ordered: Vec<&RaisedCrate> = raised.iter().collect();
    ordered.sort_by_key(|crate_bump| {
        tag_order
            .iter()
            .position(|tag| tag == &crate_bump.name)
            .unwrap_or(usize::MAX)
    });

    let mut out = String::new();
    out.push_str("## ");
    for (idx, crate_bump) in ordered.iter().enumerate() {
        if idx > 0 {
            out.push_str(" · ");
        }
        out.push_str(&crate_bump.name);
        out.push(' ');
        out.push_str(&crate_bump.new.to_string());
    }
    if !ordered.is_empty() {
        out.push_str(" — ");
    }
    let date_text = format!("{:02}.{:02}.{:04}", date.day(), u8::from(date.month()), date.year());
    out.push_str(&date_text);
    out.push_str(" — PR #");
    out.push_str(&pr.to_string());
    out.push('\n');

    for (heading, lines) in fragment.sections() {
        if lines.is_empty() {
            continue;
        }
        out.push_str("\n### ");
        out.push_str(heading.title());
        out.push('\n');
        for line in lines {
            out.push_str("- ");
            for tag in &line.tags {
                out.push('[');
                out.push_str(tag);
                out.push_str("] ");
            }
            out.push_str(&line.text);
            out.push('\n');
        }
    }

    out
}

/// Processes one `[[package]]` stanza from `Cargo.lock`, raising its `version` if it is a requested workspace crate.
fn flush_lock_stanza<'a>(
    stanza: &[&str],
    targets: &mut HashMap<&'a str, (&'a RaisedCrate, bool)>,
    out: &mut String,
) -> Result<(), ReleaseError> {
    let mut pkg_name: Option<&str> = None;
    let mut has_source = false;
    let mut version_idx: Option<usize> = None;
    let mut in_array = false;

    for (idx, raw_line) in stanza.iter().enumerate().skip(1) {
        let (body, _) = split_line_ending(raw_line);
        let trimmed = without_comment(body.trim());
        if in_array {
            if trimmed.ends_with(']') {
                in_array = false;
            }
            continue;
        }
        let Some((key, value)) = body.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val_code = without_comment(value.trim());
        if val_code.starts_with('[') && !val_code.ends_with(']') {
            in_array = true;
            continue;
        }
        match key {
            "name" => pkg_name = parse_quoted_string(val_code),
            "source" => has_source = true,
            "version" => version_idx = Some(idx),
            _ => {}
        }
    }

    let Some(name) = pkg_name.filter(|_| !has_source) else {
        for raw_line in stanza {
            out.push_str(raw_line);
        }
        return Ok(());
    };
    let Some((req, seen)) = targets.get_mut(name) else {
        for raw_line in stanza {
            out.push_str(raw_line);
        }
        return Ok(());
    };
    if *seen {
        return Err(ReleaseError::DuplicateLockPackage {
            crate_name: req.name.clone(),
        });
    }
    *seen = true;

    let Some(ver_idx) = version_idx else {
        return Err(ReleaseError::InvalidLockVersion {
            crate_name: req.name.clone(),
            found: String::new(),
        });
    };

    for (idx, raw_line) in stanza.iter().enumerate() {
        if idx == ver_idx {
            let updated_line = replace_lock_version_line(raw_line, req)?;
            out.push_str(&updated_line);
        } else {
            out.push_str(raw_line);
        }
    }
    Ok(())
}

/// Replaces the version on a `version = "..."` line of `Cargo.lock` after verifying it matches `req.old`.
fn replace_lock_version_line(raw_line: &str, req: &RaisedCrate) -> Result<String, ReleaseError> {
    let (body, ending) = split_line_ending(raw_line);
    let Some((key_part, value_part)) = body.split_once('=') else {
        return Err(ReleaseError::InvalidLockVersion {
            crate_name: req.name.clone(),
            found: body.trim().to_owned(),
        });
    };
    let (found, updated_value) =
        parse_and_replace_quoted_version(value_part, req.new).map_err(|found| ReleaseError::InvalidLockVersion {
            crate_name: req.name.clone(),
            found,
        })?;
    if found != req.old {
        return Err(ReleaseError::LockVersionMismatch {
            crate_name: req.name.clone(),
            expected: req.old,
            found,
        });
    }
    let mut updated = String::with_capacity(raw_line.len());
    updated.push_str(key_part);
    updated.push('=');
    updated.push_str(&updated_value);
    updated.push_str(ending);
    Ok(updated)
}

/// Extracts the content of a double-quoted TOML string literal with no extra tokens around it.
fn parse_quoted_string(code: &str) -> Option<&str> {
    let inner = code.strip_prefix('"')?.strip_suffix('"')?;
    (!inner.contains('"')).then_some(inner)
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
    parse_and_replace_quoted_version(value_part, new)
        .map(|(_, updated)| updated)
        .map_err(|found| ReleaseError::InvalidManifestVersion { found })
}

/// Parses a quoted `X.Y.Z` TOML string value and returns `(old_version, updated_value_part)` preserving formatting.
fn parse_and_replace_quoted_version(value_part: &str, new: CrateVersion) -> Result<(CrateVersion, String), String> {
    let (code_part, comment_part) = match value_part.split_once('#') {
        Some((code, rest)) => (code, Some(rest)),
        None => (value_part, None),
    };
    let raw_trimmed = || code_part.trim().to_owned();
    let Some((lead_ws, after_open)) = code_part.split_once('"') else {
        return Err(raw_trimmed());
    };
    let Some((raw_ver, trail_ws)) = after_open.split_once('"') else {
        return Err(raw_trimmed());
    };
    if !lead_ws.trim().is_empty() || !trail_ws.trim().is_empty() {
        return Err(raw_trimmed());
    }
    let Some(old) = parse_crate_version(raw_ver) else {
        return Err(raw_trimmed());
    };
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
    Ok((old, updated))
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
