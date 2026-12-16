//! Structured review findings and the answers of a later review pass.

use crate::status::ReviewVerdict;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

/// The importance of a review finding; only minor findings permit approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Severity {
    /// Broken logic, build, or gate.
    Blocker,
    /// An unexplained deviation from a specification.
    Major,
    /// Advice that never blocks approval.
    Minor,
}

impl Severity {
    /// The plain word used in reports and state.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Blocker => "BLOCKER",
            Self::Major => "MAJOR",
            Self::Minor => "MINOR",
        }
    }
    /// Whether an open finding prevents approval.
    #[must_use]
    pub const fn blocks(self) -> bool {
        !matches!(self, Self::Minor)
    }
}

/// One newly reported finding, before the harness gives it a permanent number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    /// Its importance.
    pub severity: Severity,
    /// The specification rule, separate from severity.
    pub rule: String,
    /// File and line, or another concrete location.
    pub place: String,
    /// Problem and proposed fix.
    pub text: String,
    /// A short verification instruction.
    pub check: String,
}

/// A verifier's answer about one existing finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Answer {
    /// The check no longer fails.
    Resolved,
    /// The verifier accepts the lead's explanation.
    Accepted {
        /// Evidence supporting acceptance.
        why: String,
    },
    /// The verifier rejects the explanation; the defect must be fixed.
    Rejected {
        /// Evidence requiring a code fix.
        why: String,
    },
    /// The finding warrants a higher severity.
    Raised {
        /// Its increased severity.
        severity: Severity,
        /// Why the increase is necessary.
        why: String,
    },
    /// The problem remains, for this reason.
    Open {
        /// Why the check still fails.
        why: String,
    },
}

/// The structured part of a report, alongside its separately parsed verdict.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    /// New findings, in report order.
    pub findings: Vec<Finding>,
    /// Answers for the open findings, in report order.
    pub answers: Vec<(NonZeroU32, Answer)>,
}

/// The precise protocol mistake, independent of the correction's permitted forms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerMistake {
    /// The supplied number is not open in this pull request.
    UnknownNumber,
    /// The same finding was answered twice.
    Duplicate,
    /// An answer followed the final status line.
    AfterStatus,
    /// The answer is not permitted for this finding's severity or protocol state.
    NotAllowed,
    /// A required answer was omitted.
    Missing,
    /// An answer followed the section for new findings.
    AfterFindings,
    /// The line has invalid syntax.
    Malformed,
    /// The verdict contradicts the findings.
    Verdict,
}

/// Source evidence needed to correct a refused answer without guessing its number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerDiagnostic {
    /// The original untrimmed source line; absent for an omitted answer.
    pub source_line: Option<String>,
    /// The supplied or missing finding number, when one can be read.
    pub number: Option<NonZeroU32>,
    /// Why this particular line was refused.
    pub mistake: AnswerMistake,
}

/// A malformed finding or a verdict that contradicts the report.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid review report at line {line}: {kind}")]
pub struct ReportError {
    /// One-based source line, or the end of the report for an omitted answer.
    pub line: usize,
    /// Which part of the protocol failed.
    pub kind: ReportProblem,
    /// The exact refused source and mistake, separate from the protocol instruction.
    pub detail: AnswerDiagnostic,
}

/// The correction a report requires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ReportProblem {
    /// A modern verifier needs the explanation and raising syntax in its correction.
    #[error(
        "answer each open FINDING N exactly once before new findings: pending explanations require ACCEPTED — why or REJECTED — why; others require RESOLVED or OPEN — why; RAISED [MAJOR|BLOCKER] — why may only increase severity"
    )]
    DisputeAnswer,
    /// An accepted explanation is protected while its code is unchanged.
    #[error(
        "accepted explanation remains MINOR until its file changes; answer FINDING N: RESOLVED or FINDING N: OPEN — why"
    )]
    UnchangedExplanation,
    /// A finding does not have the specified syntax.
    #[error("expected N. [BLOCKER|MAJOR|MINOR] RULE file:line — problem → fix")]
    Finding,
    /// The verification instruction is missing.
    #[error("expected an indented CHECK: instruction after the finding")]
    Check,
    /// An answer is absent, duplicated, unknown, or malformed.
    #[error(
        "expected exactly one FINDING N: RESOLVED or FINDING N: OPEN — why for every open finding, before new findings"
    )]
    Answer,
    /// Blocking findings and verdict disagree.
    #[error("APPROVE requires no open BLOCKER or MAJOR; REQUEST_CHANGES requires at least one")]
    Verdict,
}

/// Reads findings and verification answers, checking the verdict against all open problems.
///
/// # Errors
/// [`ReportError`] identifies the malformed line or contradictory verdict.
pub fn parse_report(
    text: &str,
    verdict: ReviewVerdict,
    open: &[(NonZeroU32, Severity)],
) -> Result<Report, ReportError> {
    read_report(text, verdict, open, None)
}

/// The common syntax reader; `Some` enables the explanation protocol.
fn read_report(
    text: &str,
    verdict: ReviewVerdict,
    open: &[(NonZeroU32, Severity)],
    explained: Option<&[NonZeroU32]>,
) -> Result<Report, ReportError> {
    let lines: Vec<&str> = text.lines().collect();
    let mut report = Report::default();
    let mut in_findings = false;
    let mut ended = false;
    let mut fence: Option<Fence> = None;
    for (index, line) in lines.iter().enumerate() {
        let line_number = index.saturating_add(1);
        let fail = |kind| ReportError {
            line: line_number,
            kind,
            detail: AnswerDiagnostic {
                source_line: Some((*line).to_owned()),
                number: answer_number(line),
                mistake: AnswerMistake::Malformed,
            },
        };
        let answer_fail = |mistake| {
            let mut error = fail(ReportProblem::Answer);
            error.detail.mistake = mistake;
            error
        };
        match (fence, fence_marker(line)) {
            (None, Some(open)) => {
                fence = Some(open);
                continue;
            }
            (Some(open), Some(marker)) if marker.closes(open) => {
                fence = None;
                continue;
            }
            (Some(_), _) => continue,
            (None, None) => {}
        }
        let trimmed = line.trim().trim_start_matches('#').trim();
        if trimmed.trim_matches(['*', '`']) == "FINDINGS" {
            in_findings = true;
            continue;
        }
        if finding_like(trimmed) && !(in_findings && numbered(trimmed)) {
            return Err(fail(ReportProblem::Finding));
        }
        if trimmed.starts_with("STATUS:") {
            ended = true;
        }
        if let Some(answer) = trimmed.strip_prefix("FINDING ") {
            if ended {
                return Err(answer_fail(AnswerMistake::AfterStatus));
            }
            if !report.findings.is_empty() {
                return Err(answer_fail(AnswerMistake::AfterFindings));
            }
            let Some((id, value)) = answer.split_once(':') else {
                return Err(answer_fail(AnswerMistake::Malformed));
            };
            let Some((id, _)) = open.iter().find(|(number, _)| number.to_string() == id.trim()) else {
                return Err(answer_fail(AnswerMistake::UnknownNumber));
            };
            let id = *id;
            if report.answers.iter().any(|(n, _)| *n == id) {
                return Err(answer_fail(AnswerMistake::Duplicate));
            }
            let severity = open
                .iter()
                .find(|(n, _)| *n == id)
                .map(|(_, severity)| *severity)
                .ok_or_else(|| answer_fail(AnswerMistake::UnknownNumber))?;
            let answer = read_answer(value.trim(), severity, explained.map(|ids| ids.contains(&id)))
                .ok_or_else(|| answer_fail(AnswerMistake::NotAllowed))?;
            report.answers.push((id, answer));
        } else if in_findings && numbered(trimmed) {
            let mut finding = read_finding(trimmed).ok_or_else(|| fail(ReportProblem::Finding))?;
            let check = lines
                .iter()
                .skip(index.saturating_add(1))
                .find(|next| !next.trim().is_empty())
                .and_then(|next| next.trim().strip_prefix("CHECK:"))
                .map(str::trim)
                .filter(|check| !check.is_empty())
                .ok_or_else(|| fail(ReportProblem::Check))?;
            check.clone_into(&mut finding.check);
            report.findings.push(finding);
        }
    }
    finish_report(&lines, verdict, open, report)
}

/// Checks completeness and consistency after source lines have been read.
fn finish_report(
    lines: &[&str],
    verdict: ReviewVerdict,
    open: &[(NonZeroU32, Severity)],
    report: Report,
) -> Result<Report, ReportError> {
    if report.answers.len() != open.len() {
        return Err(ReportError {
            line: lines.len().saturating_add(1),
            kind: ReportProblem::Answer,
            detail: AnswerDiagnostic {
                source_line: None,
                number: open
                    .iter()
                    .find(|(id, _)| !report.answers.iter().any(|(n, _)| n == id))
                    .map(|(id, _)| *id),
                mistake: AnswerMistake::Missing,
            },
        });
    }
    let blocking = report.findings.iter().any(|finding| finding.severity.blocks())
        || open.iter().any(|(id, severity)| {
            report.answers.iter().any(|(n, answer)| {
                n == id
                    && match answer {
                        Answer::Raised { .. } => true,
                        Answer::Open { .. } | Answer::Rejected { .. } => severity.blocks(),
                        Answer::Resolved | Answer::Accepted { .. } => false,
                    }
            })
        });
    if blocking != (verdict == ReviewVerdict::RequestChanges) {
        return Err(ReportError {
            line: lines
                .iter()
                .position(|line| line.contains("VERDICT:"))
                .map_or(1, |n| n.saturating_add(1)),
            kind: ReportProblem::Verdict,
            detail: AnswerDiagnostic {
                source_line: lines
                    .iter()
                    .find(|line| line.contains("VERDICT:"))
                    .or_else(|| lines.first())
                    .map(|line| (*line).to_owned()),
                number: None,
                mistake: AnswerMistake::Verdict,
            },
        });
    }
    Ok(report)
}

/// Reads a verification with pending explanations, retaining the legacy parser for older pull requests.
///
/// # Errors
/// [`ReportError`] when an answer or verdict contradicts the supplied findings or explanations.
pub fn parse_verification(
    text: &str,
    verdict: ReviewVerdict,
    open: &[(NonZeroU32, Severity)],
    explained: &[NonZeroU32],
) -> Result<Report, ReportError> {
    read_report(text, verdict, open, Some(explained)).map_err(|mut error| {
        if error.kind == ReportProblem::Answer {
            error.kind = ReportProblem::DisputeAnswer;
        }
        error
    })
}

/// Reads an optional numeric label for diagnostics; malformed labels remain in the source line.
/// A failed conversion is not a second error: the caller already refuses that source as malformed or unknown.
pub(crate) fn answer_number(line: &str) -> Option<NonZeroU32> {
    let (number, _) = line
        .trim()
        .trim_start_matches('#')
        .trim()
        .strip_prefix("FINDING ")?
        .split_once(':')?;
    // A malformed label has no numeric diagnostic value; the refused source line retains it verbatim.
    number.trim().parse().ok()
}

/// Parses one permitted verifier answer, with a nonempty evidence string.
fn read_answer(value: &str, severity: Severity, pending: Option<bool>) -> Option<Answer> {
    if accepts_reason(value, "RESOLVED") && pending != Some(true) {
        return Some(Answer::Resolved);
    }
    let (kind, why) = value.split_once(" — ")?;
    let why = why.trim();
    if why.is_empty() {
        return None;
    }
    match (kind, pending) {
        ("OPEN", None | Some(false)) => Some(Answer::Open { why: why.to_owned() }),
        ("ACCEPTED", Some(true)) => Some(Answer::Accepted { why: why.to_owned() }),
        ("REJECTED", Some(true)) => Some(Answer::Rejected { why: why.to_owned() }),
        ("RAISED [BLOCKER]", Some(_)) if severity != Severity::Blocker => Some(Answer::Raised {
            severity: Severity::Blocker,
            why: why.to_owned(),
        }),
        ("RAISED [MAJOR]", Some(_)) if severity == Severity::Minor => Some(Answer::Raised {
            severity: Severity::Major,
            why: why.to_owned(),
        }),
        _ => None,
    }
}

/// The keywords that begin a lead's answer; a line in Markdown form is read as an answer only after one of them, so
/// that a heading or a list item that merely names a finding stays prose.
const LEAD_KEYWORDS: [&str; 4] = ["FIXED", "EXPLAINED", "SECOND OPINION", "ACCEPTED"];

/// A lead's answer line in the plain form `FINDING <n>: <answer>` that the readers take, when `line` writes it in
/// Markdown (#849): after a list marker or heading marks, in bold, with a bracketed label after the number such as
/// `(BLOCKER)`, or as `FIXED.` / `FIXED,` before its reason. Any other line comes back as it is, so a line the
/// readers refuse today is refused the same way.
pub(crate) fn lead_answer_line(line: &str) -> std::borrow::Cow<'_, str> {
    let trimmed = line.trim();
    let unmarked = strip_list_marker(trimmed.trim_start_matches('#').trim_start());
    let plain = if unmarked.starts_with("**FINDING ") {
        unmarked.replace("**", "")
    } else {
        unmarked.to_owned()
    };
    let Some((label, value)) = plain.strip_prefix("FINDING ").and_then(|rest| rest.split_once(':')) else {
        return std::borrow::Cow::Borrowed(line);
    };
    let label = label.trim();
    let (number, tag) = label
        .split_once(' ')
        .map_or((label, ""), |(number, tag)| (number, tag.trim()));
    let bracketed = |open: char, close: char| tag.starts_with(open) && tag.ends_with(close);
    let value = value.trim();
    let answer = value
        .strip_prefix("FIXED")
        .and_then(|tail| tail.strip_prefix('.').or_else(|| tail.strip_prefix(',')))
        .map_or_else(
            || value.to_owned(),
            |reason| match reason.trim() {
                "" => "FIXED".to_owned(),
                reason => format!("FIXED — {reason}"),
            },
        );
    let normalized = format!("FINDING {number}: {answer}");
    if number.is_empty()
        || !number.bytes().all(|byte| byte.is_ascii_digit())
        || !(tag.is_empty() || bracketed('(', ')') || bracketed('[', ']'))
        || !LEAD_KEYWORDS.iter().any(|keyword| answer.starts_with(keyword))
        || normalized == trimmed
    {
        return std::borrow::Cow::Borrowed(line);
    }
    std::borrow::Cow::Owned(normalized)
}

/// `line` without a leading Markdown list marker (`- `, `* `, `+ `, `1. `, `1) `).
fn strip_list_marker(line: &str) -> &str {
    if let Some(rest) = ["- ", "* ", "+ "].iter().find_map(|marker| line.strip_prefix(marker)) {
        return rest.trim_start();
    }
    let digits = line.bytes().take_while(u8::is_ascii_digit).count();
    line.get(digits..)
        .filter(|_| digits > 0)
        .and_then(|rest| rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")))
        .map_or(line, str::trim_start)
}

/// Whether a fixed-outcome keyword is bare or followed by a nonempty optional reason.
pub(crate) fn accepts_reason(value: &str, keyword: &str) -> bool {
    value == keyword
        || value.strip_prefix(keyword).is_some_and(|tail| {
            [" — ", " - ", ": "].iter().any(|separator| {
                tail.strip_prefix(separator)
                    .is_some_and(|reason| !reason.trim().is_empty())
            })
        })
}

/// A Markdown code fence line: its character (backtick or tilde) and how many of them it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Fence {
    /// The fence character, `` ` `` or `~`.
    character: char,
    /// How many of the character open the line; at least three.
    length: usize,
    /// Whether nothing but the fence stands on the line, as a closing fence requires.
    bare: bool,
}

impl Fence {
    /// Whether this line closes `open`: the same character, at least as many, and nothing else on the line.
    pub(crate) fn closes(self, open: Self) -> bool {
        self.bare && self.character == open.character && self.length >= open.length
    }
}

/// The fence a line is, if it starts with three or more backticks or tildes.
pub(crate) fn fence_marker(line: &str) -> Option<Fence> {
    let line = line.trim_start();
    let character = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let length = line.chars().take_while(|c| *c == character).count();
    // The info string of a backtick fence cannot hold a backtick: such a line is inline code.
    let inline_code = character == '`' && line.chars().skip(length).any(|c| c == '`');
    (length >= 3 && !inline_code).then(|| Fence {
        character,
        length,
        bare: line.trim_end().chars().all(|c| c == character),
    })
}

/// Whether a line looks like a finding: an optional report-local number, then a bracketed upper-case tag such as
/// `[MAJOR]` or `[ERR-3]`. Such a line outside the numbered list of `FINDINGS` would otherwise be dropped silently.
fn finding_like(line: &str) -> bool {
    let rest = match line.split_once('.') {
        Some((n, rest)) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => rest,
        _ => line,
    };
    let Some(tag) = rest.trim().trim_start_matches(['*', '`']).strip_prefix('[') else {
        return false;
    };
    let Some((tag, _)) = tag.split_once(']') else {
        return false;
    };
    !tag.is_empty()
        && tag
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '-')
}

/// Whether a line starts with a report-local numbered entry, including malformed zero entries.
fn numbered(line: &str) -> bool {
    line.split_once('.')
        .is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// Parses the finding header; the following line supplies its check.
fn read_finding(line: &str) -> Option<Finding> {
    let (number, value) = line.split_once('.')?;
    if number.is_empty() || !number.chars().all(|c| c.is_ascii_digit()) || number.chars().all(|c| c == '0') {
        return None;
    }
    let (severity, rest) = value
        .trim()
        .trim_start_matches(['*', '`'])
        .strip_prefix('[')?
        .split_once(']')?;
    let severity = match severity {
        "BLOCKER" => Severity::Blocker,
        "MAJOR" => Severity::Major,
        "MINOR" => Severity::Minor,
        _ => return None,
    };
    let (location, text) = rest.trim_start_matches(['*', '`']).trim().split_once(" — ")?;
    let (rule, place) = location.split_once(char::is_whitespace)?;
    let (problem, fix) = text.split_once(" → ")?;
    if rule.is_empty() || place.trim().is_empty() || problem.trim().is_empty() || fix.trim().is_empty() {
        return None;
    }
    Some(Finding {
        severity,
        rule: rule.to_owned(),
        place: place.trim().to_owned(),
        text: text.to_owned(),
        check: String::new(),
    })
}

#[cfg(test)]
mod tests;
