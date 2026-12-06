//! Pure text resolver for git merge conflict markers in release-owned files.
//!
//! When the harness merges the base branch into a per-item pull request branch, git may leave conflict markers in
//! files owned by the release (`Cargo.toml`, `Cargo.lock`, `WhatsNew.md`). [`resolve_owned_conflicts`] resolves blocks
//! that touch only release-owned lines by taking the base (`theirs`) side, and refuses any other conflict so the
//! caller can fall back to the normal human/agent conflict path.

#[cfg(test)]
mod tests;

/// A release-owned file whose merge conflicts may be resolved automatically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnedFile {
    /// A workspace crate's `Cargo.toml` manifest.
    Manifest,
    /// The workspace's `Cargo.lock` lockfile.
    Lock,
    /// The repository's `WhatsNew.md` release notes file.
    WhatsNew,
}

/// Why [`resolve_owned_conflicts`] could not resolve the conflict markers in a file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConflictError {
    /// A conflict block touches lines that are not owned by the release.
    #[error("conflict at line {line} touches lines not owned by the release")]
    NotOwned {
        /// 1-based line number of the `<<<<<<<` marker that opens the block.
        line: usize,
    },
    /// A conflict block started with `<<<<<<<` was never closed before the end of the file.
    #[error("unterminated conflict marker starting at line {line}")]
    Unterminated {
        /// 1-based line number of the `<<<<<<<` marker that opened the block.
        line: usize,
    },
    /// A conflict marker appeared out of order or unexpectedly.
    #[error("malformed conflict marker at line {line}")]
    Malformed {
        /// 1-based line number of the unexpected marker.
        line: usize,
    },
}

/// A git merge conflict marker recognised at the start of a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Marker {
    /// `<<<<<<<` opening a conflict block.
    Start,
    /// `|||||||` opening the optional diff3 common-ancestor section.
    Base,
    /// `=======` separating ours/base from theirs.
    Separator,
    /// `>>>>>>>` closing a conflict block.
    End,
}

/// Parser state while scanning lines of a file for git conflict blocks.
#[derive(Debug)]
enum BlockState<'a> {
    /// Currently outside any conflict block.
    Outside,
    /// Reading the `ours` section of a conflict block.
    InOurs {
        /// 1-based line number of the opening `<<<<<<<` marker.
        start_line: usize,
        /// Lines collected from the `ours` section.
        ours: Vec<&'a str>,
    },
    /// Skipping the optional diff3 `base` section.
    InBase {
        /// 1-based line number of the opening `<<<<<<<` marker.
        start_line: usize,
        /// Lines collected from the `ours` section before `|||||||`.
        ours: Vec<&'a str>,
    },
    /// Reading the `theirs` section of a conflict block.
    InTheirs {
        /// 1-based line number of the opening `<<<<<<<` marker.
        start_line: usize,
        /// Lines collected from the `ours` section.
        ours: Vec<&'a str>,
        /// Lines collected from the `theirs` section.
        theirs: Vec<&'a str>,
    },
}

/// Resolves git merge conflict markers in a release-owned `file` by taking the `theirs` (base) side of each
/// resolvable block, leaving every byte outside conflict blocks unchanged.
///
/// For [`OwnedFile::Manifest`] and [`OwnedFile::Lock`], a block is resolvable only when both sides have the same
/// number of lines, every pair of differing lines is a `version = "x.y.z"` line on both sides, and every such line is
/// the release's own: the `version` of `[package]` in a manifest, or of a stanza without a `source =` line in
/// `Cargo.lock`. A dependency's version is never taken from the base. For
/// [`OwnedFile::WhatsNew`], every well-formed conflict block is resolvable.
///
/// # Errors
/// - [`ConflictError::NotOwned`] if a conflict block in a manifest or lockfile differs outside the release's own
///   `version = "x.y.z"` lines or has different line counts between sides.
/// - [`ConflictError::Unterminated`] if a conflict block is not closed by `>>>>>>>` before the end of `text`.
/// - [`ConflictError::Malformed`] if a conflict marker appears out of order.
pub fn resolve_owned_conflicts(file: OwnedFile, text: &str) -> Result<String, ConflictError> {
    let mut out = String::with_capacity(text.len());
    let mut state = BlockState::Outside;
    let lines: Vec<&str> = text.split_inclusive('\n').collect();

    for (idx, raw_line) in lines.iter().copied().enumerate() {
        let line_no = idx.saturating_add(1);
        let marker = classify_marker(raw_line);
        state = step_state(file, &lines, state, line_no, raw_line, marker, &mut out)?;
    }

    match state {
        BlockState::Outside => Ok(out),
        BlockState::InOurs { start_line, .. }
        | BlockState::InBase { start_line, .. }
        | BlockState::InTheirs { start_line, .. } => Err(ConflictError::Unterminated { line: start_line }),
    }
}

/// Advances the conflict parser by one line, appending resolved or non-conflict lines to `out`.
fn step_state<'a>(
    file: OwnedFile,
    lines: &[&str],
    state: BlockState<'a>,
    line_no: usize,
    raw_line: &'a str,
    marker: Option<Marker>,
    out: &mut String,
) -> Result<BlockState<'a>, ConflictError> {
    match (state, marker) {
        (BlockState::Outside, None) => {
            out.push_str(raw_line);
            Ok(BlockState::Outside)
        }
        (BlockState::Outside, Some(Marker::Start)) => Ok(BlockState::InOurs {
            start_line: line_no,
            ours: Vec::new(),
        }),
        (BlockState::InOurs { start_line, mut ours }, None) => {
            ours.push(raw_line);
            Ok(BlockState::InOurs { start_line, ours })
        }
        (BlockState::InOurs { start_line, ours }, Some(Marker::Base))
        | (BlockState::InBase { start_line, ours }, None) => Ok(BlockState::InBase { start_line, ours }),
        (
            BlockState::InOurs { start_line, ours } | BlockState::InBase { start_line, ours },
            Some(Marker::Separator),
        ) => Ok(BlockState::InTheirs {
            start_line,
            ours,
            theirs: Vec::new(),
        }),
        (
            BlockState::InTheirs {
                start_line,
                ours,
                mut theirs,
            },
            None,
        ) => {
            theirs.push(raw_line);
            Ok(BlockState::InTheirs {
                start_line,
                ours,
                theirs,
            })
        }
        (
            BlockState::InTheirs {
                start_line,
                ours,
                theirs,
            },
            Some(Marker::End),
        ) => {
            let around = Around {
                preceding: non_marker_lines(lines.get(..start_line.saturating_sub(1)).unwrap_or_default()),
                following: non_marker_lines(lines.get(line_no..).unwrap_or_default()),
            };
            if !is_resolvable(file, &ours, &theirs, &around) {
                return Err(ConflictError::NotOwned { line: start_line });
            }
            for line in theirs {
                out.push_str(line);
            }
            Ok(BlockState::Outside)
        }
        (
            BlockState::Outside | BlockState::InOurs { .. } | BlockState::InBase { .. } | BlockState::InTheirs { .. },
            Some(Marker::Start | Marker::Base | Marker::Separator | Marker::End),
        ) => Err(ConflictError::Malformed { line: line_no }),
    }
}

/// Classifies `raw_line` as a git conflict marker, if it is one.
fn classify_marker(raw_line: &str) -> Option<Marker> {
    let trimmed = raw_line.trim_end_matches(['\r', '\n']);
    if trimmed == "<<<<<<<" || trimmed.starts_with("<<<<<<< ") {
        Some(Marker::Start)
    } else if trimmed == "|||||||" || trimmed.starts_with("||||||| ") {
        Some(Marker::Base)
    } else if trimmed == "=======" {
        Some(Marker::Separator)
    } else if trimmed == ">>>>>>>" || trimmed.starts_with(">>>>>>> ") {
        Some(Marker::End)
    } else {
        None
    }
}

/// The lines around a conflict block that tell which table or stanza its lines belong to.
#[derive(Debug, Clone)]
struct Around<'a> {
    /// The lines before the opening marker, without the markers of other blocks.
    preceding: Vec<&'a str>,
    /// The lines after the closing marker, without the markers of other blocks.
    following: Vec<&'a str>,
}

/// The lines of `lines` that are not conflict markers.
fn non_marker_lines<'a>(lines: &[&'a str]) -> Vec<&'a str> {
    lines
        .iter()
        .copied()
        .filter(|line| classify_marker(line).is_none())
        .collect()
}

/// Reports whether a conflict block between `ours` and `theirs` may be resolved by taking `theirs`.
fn is_resolvable(file: OwnedFile, ours: &[&str], theirs: &[&str], around: &Around<'_>) -> bool {
    match file {
        OwnedFile::WhatsNew => true,
        OwnedFile::Manifest | OwnedFile::Lock => {
            ours.len() == theirs.len()
                && ours.iter().zip(theirs.iter()).all(|(our_line, their_line)| {
                    our_line == their_line || (is_version_line(our_line) && is_version_line(their_line))
                })
                && side_versions_are_owned(file, ours, around)
                && side_versions_are_owned(file, theirs, around)
        }
    }
}

/// Reports whether every `version = "x.y.z"` line of one side of a block is the release's own: the `version` of
/// `[package]` in a manifest, or of a stanza of `Cargo.lock` that has a `name` and no `source =` line anywhere (a
/// workspace crate).
fn side_versions_are_owned(file: OwnedFile, side: &[&str], around: &Around<'_>) -> bool {
    side.iter().enumerate().all(|(idx, line)| {
        if !is_version_line(line) {
            return true;
        }
        match file {
            OwnedFile::Manifest => side
                .get(..idx)
                .unwrap_or_default()
                .iter()
                .rev()
                .chain(around.preceding.iter().rev())
                .find_map(|candidate| toml_header(candidate))
                .is_some_and(|header| header == "[package]"),
            OwnedFile::Lock => lock_stanza_is_workspace(side, idx, around),
            OwnedFile::WhatsNew => true,
        }
    })
}

/// Reports whether the `Cargo.lock` stanza that holds line `idx` of `side` has a `name =` line and no `source =`
/// line, wherever in the stanza those lines are. The stanza runs from the `[[package]]` header before the line to
/// the next one, across the block and the text around it.
fn lock_stanza_is_workspace(side: &[&str], idx: usize, around: &Around<'_>) -> bool {
    let all: Vec<&str> = around
        .preceding
        .iter()
        .copied()
        .chain(side.iter().copied())
        .chain(around.following.iter().copied())
        .collect();
    let pos = around.preceding.len().saturating_add(idx);
    let is_header = |line: &&str| toml_header(line).is_some_and(|header| header == "[[package]]");
    let Some(start) = all.get(..pos).and_then(|head| head.iter().rposition(is_header)) else {
        return false;
    };
    let end = all
        .get(pos..)
        .and_then(|tail| tail.iter().position(is_header))
        .map_or(all.len(), |offset| pos.saturating_add(offset));
    let stanza = all.get(start..end).unwrap_or_default();
    stanza.iter().any(|line| assigns_key(line, "name")) && !stanza.iter().any(|line| assigns_key(line, "source"))
}

/// The table header on `raw_line` (`[package]`, `[[package]]`) with its whitespace and trailing comment removed, if the
/// line is one. Indented headers and `[ package ] # comment` count: seeing too many headers only makes the resolver
/// refuse more, seeing too few would let it take a dependency's version.
fn toml_header(raw_line: &str) -> Option<String> {
    let mut in_quotes = false;
    let mut code = String::new();
    for ch in raw_line.chars() {
        match ch {
            '"' | '\'' => {
                in_quotes = !in_quotes;
                code.push(ch);
            }
            '#' if !in_quotes => break,
            _ => code.push(ch),
        }
    }
    let code = code.trim();
    if code.starts_with('[') && code.ends_with(']') {
        Some(code.split_whitespace().collect())
    } else {
        None
    }
}

/// Reports whether `raw_line` assigns the bare key `key` (`key = "x"` or `key="x"`, possibly indented).
fn assigns_key(raw_line: &str, key: &str) -> bool {
    raw_line
        .trim_start()
        .strip_prefix(key)
        .is_some_and(|rest| rest.trim_start().starts_with('='))
}

/// Reports whether `raw_line` is a bare `version = "x.y.z"` assignment with three numeric components.
fn is_version_line(raw_line: &str) -> bool {
    let line = raw_line.trim_end_matches(['\r', '\n']).trim_matches([' ', '\t']);
    let Some(after_key) = line.strip_prefix("version") else {
        return false;
    };
    let after_key = after_key.trim_start_matches([' ', '\t']);
    let Some(after_eq) = after_key.strip_prefix('=') else {
        return false;
    };
    let value = after_eq.trim_matches([' ', '\t']);
    let Some(quoted) = value.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return false;
    };
    is_semver_triple(quoted)
}

/// Reports whether `raw` is a `major.minor.patch` triple of ASCII integers.
fn is_semver_triple(raw: &str) -> bool {
    let mut parts = raw.split('.');
    let valid_part = |part: Option<&str>| {
        part.is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u64>().is_ok())
    };
    valid_part(parts.next()) && valid_part(parts.next()) && valid_part(parts.next()) && parts.next().is_none()
}
