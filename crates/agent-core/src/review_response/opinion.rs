//! Pure second-opinion protocol, activated by the daemon in part 2.
use crate::review_findings::Severity;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

/// Nonempty reasoning or evidence supplied by an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Evidence(String);

impl TryFrom<String> for Evidence {
    type Error = OpinionError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.trim().is_empty() {
            Err(OpinionError::MissingEvidence)
        } else {
            Ok(Self(value.trim().to_owned()))
        }
    }
}
impl From<Evidence> for String {
    fn from(value: Evidence) -> Self {
        value.0
    }
}
impl Evidence {
    /// The supplied reasoning, with outer whitespace removed.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Whether the finding holds at the requested commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The reported defect exists and must be fixed.
    Confirmed,
    /// The reported defect does not hold at this commit.
    NotConfirmed,
}

/// The investigator's decision and supporting observations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpinionReport {
    /// Whether the finding holds.
    pub outcome: Outcome,
    /// What the investigator read or ran and what it showed.
    pub evidence: Evidence,
}

/// A malformed opinion protocol message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OpinionError {
    /// The report does not start with exactly one recognized verdict.
    #[error("opinion report has no unambiguous opening verdict")]
    MissingVerdict,
    /// Reasoning or evidence is required.
    #[error("opinion requires evidence")]
    MissingEvidence,
    /// The lead omitted the reason for a particular opinion request.
    #[error("finding {number} requires opinion evidence at line {line}")]
    MissingReason {
        /// Permanent finding number needing a reason.
        number: NonZeroU32,
        /// One-based response line needing correction.
        line: usize,
    },
    /// The lead accepted a finding without the reason written after the questions reference.
    #[error("finding {number} is accepted without a reason at line {line}")]
    MissingAcceptanceReason {
        /// Permanent finding number whose acceptance has no reason.
        number: NonZeroU32,
        /// One-based response line needing correction.
        line: usize,
    },
    /// The lead's message violates the existing response protocol.
    #[error(transparent)]
    Response(#[from] super::ResponseError),
    /// The requested finding is not eligible for an opinion.
    #[error("finding {number} cannot receive a second opinion at line {line}: {reason:?}")]
    Forbidden {
        /// Permanent finding number.
        number: NonZeroU32,
        /// One-based source line of the refused request.
        line: usize,
        /// Why this finding cannot receive an opinion.
        reason: Refusal,
    },
}

/// Why a request for a second opinion is sent back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The configuration does not allow second opinions.
    KeyDisabled,
    /// Only a blocker can receive a second opinion.
    NotBlocker,
    /// The finding already had its one second opinion.
    AlreadyAsked,
    /// The lead asked to accept the finding, but no answer of the human names it.
    NotAcceptedByHuman,
}

/// Configuration permission, kept explicit at the pure protocol boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    /// One opinion per open blocker is permitted.
    Enabled,
    /// Every request must be corrected to a code fix.
    Disabled,
}

/// Eligibility of a finding before reading the lead's message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenFinding {
    /// Permanent finding number.
    pub number: NonZeroU32,
    /// Reported severity.
    pub severity: Severity,
    /// Whether the major's explanation was already used.
    pub explained: bool,
    /// Whether any second opinion was already requested.
    pub opinion_used: bool,
}

/// A checked answer to one open finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeadAnswer {
    /// Code has been corrected.
    Fixed,
    /// A major's intentional deviation is explained.
    Explained(String),
    /// One investigator must check this blocker with the supplied reason.
    SecondOpinion(Evidence),
    /// The human accepted the finding as a known limitation in their answer to the questions file number `questions`.
    Accepted {
        /// Number of the human-answered questions file that names the finding.
        questions: NonZeroU32,
        /// The lead's reason, as written after the questions reference.
        why: String,
    },
}

/// The findings that the human named as accepted, by the questions file (of this round) that names them.
///
/// Built by the daemon from the questions files the human answered after the round opened; an empty value accepts
/// nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HumanAcceptances(std::collections::BTreeMap<NonZeroU32, std::collections::BTreeSet<NonZeroU32>>);

impl HumanAcceptances {
    /// No acceptances: the answer of a response that names no questions file of the round.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records that the questions file `questions` names the finding `finding` as accepted by the human.
    pub fn insert(&mut self, questions: NonZeroU32, finding: NonZeroU32) {
        self.0.entry(questions).or_default().insert(finding);
    }

    /// Whether the questions file `questions` names the finding `finding` as accepted by the human.
    #[must_use]
    pub fn names(&self, questions: NonZeroU32, finding: NonZeroU32) -> bool {
        self.0
            .get(&questions)
            .is_some_and(|findings| findings.contains(&finding))
    }
}

/// The numbers of the findings that `text` answers on a line of its own outside a fenced block, in any form: the
/// lines [`parse_lead`] would read, whether or not it accepts them.
pub(crate) fn answered_numbers(text: &str) -> std::collections::BTreeSet<NonZeroU32> {
    let mut numbers = std::collections::BTreeSet::new();
    let mut fence = None;
    for line in text.lines() {
        match (fence, crate::review_findings::fence_marker(line)) {
            (None, Some(marker)) => fence = Some(marker),
            (Some(marker), Some(end)) if end.closes(marker) => fence = None,
            (Some(_), _) => {}
            (None, None) => {
                let number: Option<NonZeroU32> = crate::review_findings::lead_answer_line(line)
                    .trim()
                    .strip_prefix("FINDING ")
                    .and_then(|value| value.split_once(':'))
                    .and_then(|(number, _)| number.trim().parse().ok());
                numbers.extend(number);
            }
        }
    }
    numbers
}

/// Reads all answers atomically, including eligible second-opinion requests.
///
/// # Errors
/// Returns [`OpinionError`] for malformed, duplicated, missing or forbidden answers.
pub fn parse_lead(
    text: &str,
    open: &[OpenFinding],
    permission: Permission,
) -> Result<Vec<(NonZeroU32, LeadAnswer)>, OpinionError> {
    without_missing_reason(parse_lead_located(text, open, permission))
}

/// Reads the response like [`parse_lead`], and also an `ACCEPTED` line that `accepted` names.
///
/// # Errors
/// Returns [`OpinionError`] for malformed, duplicated, missing or forbidden answers.
pub fn parse_lead_accepting(
    text: &str,
    open: &[OpenFinding],
    permission: Permission,
    accepted: &HumanAcceptances,
) -> Result<Vec<(NonZeroU32, LeadAnswer)>, OpinionError> {
    without_missing_reason(parse_lead_located_accepting(text, open, permission, accepted, &[]))
}

/// Reads a missing reason of a legacy answer as missing evidence, the form that the legacy protocol reports.
fn without_missing_reason(
    result: Result<Vec<(NonZeroU32, LeadAnswer)>, OpinionError>,
) -> Result<Vec<(NonZeroU32, LeadAnswer)>, OpinionError> {
    match result {
        Err(OpinionError::MissingReason { .. } | OpinionError::MissingAcceptanceReason { .. }) => {
            Err(OpinionError::MissingEvidence)
        }
        result => result,
    }
}

/// A request of one line of a response that is read beyond the legacy answers.
enum Request<'a> {
    /// A second opinion with its reason, as written after `SECOND OPINION —`.
    Opinion(&'a str),
    /// An acceptance by the human, citing the questions file and the reason written after it.
    Accepted {
        /// Number of the questions file that the acceptance cites.
        questions: NonZeroU32,
        /// The reason written after the questions reference, possibly empty.
        why: &'a str,
    },
}

/// The second-opinion request of `line` for an open blocker or major, if it is one.
fn opinion_request<'a>(line: &'a str, open: &[OpenFinding]) -> Option<(NonZeroU32, &'a str)> {
    let (number, value) = line.trim().strip_prefix("FINDING ")?.split_once(':')?;
    let finding = open.iter().find(|entry| entry.number.to_string() == number.trim())?;
    if finding.severity == Severity::Minor {
        return None;
    }
    let reason = value.trim().strip_prefix("SECOND OPINION —")?;
    Some((finding.number, reason.trim()))
}

/// The acceptance of `line` for an open blocker or major, if it is one: the finding, the questions file it cites and
/// the reason. A line that cites no valid questions number is not an acceptance and is left to the legacy reader.
fn accepted_request<'a>(line: &'a str, open: &[OpenFinding]) -> Option<(NonZeroU32, NonZeroU32, &'a str)> {
    let (number, value) = line.trim().strip_prefix("FINDING ")?.split_once(':')?;
    let finding = open.iter().find(|entry| entry.number.to_string() == number.trim())?;
    if finding.severity == Severity::Minor {
        return None;
    }
    let (questions, why) = value
        .trim()
        .strip_prefix("ACCEPTED —")?
        .trim()
        .strip_prefix("questions-")?
        .split_once(':')?;
    let questions = questions.trim().parse::<NonZeroU32>().ok()?;
    Some((finding.number, questions, why.trim()))
}

/// Reads a response with precise source locations, as [`parse_lead`] does, for the legacy answers only.
///
/// # Errors
/// Returns [`OpinionError`] for malformed, duplicated, missing or forbidden answers.
pub(crate) fn parse_lead_located(
    text: &str,
    open: &[OpenFinding],
    permission: Permission,
) -> Result<Vec<(NonZeroU32, LeadAnswer)>, OpinionError> {
    parse_lead_located_accepting(text, open, permission, &HumanAcceptances::new(), &[])
}

/// Reads a response with precise source locations for the daemon's correction, and the acceptances that `accepted`
/// names.
pub(crate) fn parse_lead_located_accepting(
    text: &str,
    open: &[OpenFinding],
    permission: Permission,
    accepted: &HumanAcceptances,
    known: &[NonZeroU32],
) -> Result<Vec<(NonZeroU32, LeadAnswer)>, OpinionError> {
    let mut requests = std::collections::BTreeMap::new();
    let mut normalized = String::new();
    let mut fence = None;
    // The requests borrow their reasons from the plain form of each line, which must outlive the loop.
    let answers: Vec<_> = text.lines().map(crate::review_findings::lead_answer_line).collect();
    for (index, (line, answer)) in text.lines().zip(&answers).enumerate() {
        match (fence, crate::review_findings::fence_marker(line)) {
            (None, Some(marker)) => fence = Some(marker),
            (Some(marker), Some(end)) if end.closes(marker) => fence = None,
            _ => {}
        }
        let request = if fence.is_none() {
            opinion_request(answer, open)
                .map(|(number, reason)| (number, Request::Opinion(reason)))
                .or_else(|| {
                    accepted_request(answer, open)
                        .map(|(number, questions, why)| (number, Request::Accepted { questions, why }))
                })
        } else {
            None
        };
        if let Some((number, request)) = request {
            requests.insert(number, (index.saturating_add(1), request));
            normalized.push_str("FINDING ");
            normalized.push_str(&number.to_string());
            normalized.push_str(": FIXED");
        } else {
            normalized.push_str(line);
        }
        normalized.push('\n');
    }
    for (&number, (line, request)) in &requests {
        match request {
            Request::Opinion(_) => {
                if let Some(reason) = refusal(open, number, permission) {
                    return Err(OpinionError::Forbidden {
                        number,
                        line: *line,
                        reason,
                    });
                }
            }
            Request::Accepted { questions, why } => {
                if why.is_empty() {
                    return Err(OpinionError::MissingAcceptanceReason { number, line: *line });
                }
                if !accepted.names(*questions, number) {
                    return Err(OpinionError::Forbidden {
                        number,
                        line: *line,
                        reason: Refusal::NotAcceptedByHuman,
                    });
                }
            }
        }
    }
    let legacy: Vec<_> = open
        .iter()
        .map(|entry| (entry.number, entry.severity, entry.explained))
        .collect();
    super::parse_lead_known(&normalized, &legacy, known)
        .map_err(|mut error| {
            // Normalization must never replace the source evidence shown to the lead.
            error.detail.source_line = text.lines().nth(error.line.saturating_sub(1)).map(str::to_owned);
            error
        })?
        .into_iter()
        .map(|(number, answer)| {
            let answer = match requests.get(&number) {
                Some((line, Request::Opinion(reason))) => {
                    if let Some(reason) = refusal(open, number, permission) {
                        return Err(OpinionError::Forbidden {
                            number,
                            line: *line,
                            reason,
                        });
                    }
                    if reason.is_empty() {
                        return Err(OpinionError::MissingReason { number, line: *line });
                    }
                    LeadAnswer::SecondOpinion((*reason).to_owned().try_into()?)
                }
                Some((_, Request::Accepted { questions, why })) => LeadAnswer::Accepted {
                    questions: *questions,
                    why: (*why).to_owned(),
                },
                None => match answer {
                    super::Response::Fixed => LeadAnswer::Fixed,
                    super::Response::Explained(why) => LeadAnswer::Explained(why),
                },
            };
            Ok((number, answer))
        })
        .collect()
}

/// Why a request for the finding must be sent back, or `None` when it is allowed.
fn refusal(open: &[OpenFinding], number: NonZeroU32, permission: Permission) -> Option<Refusal> {
    if permission == Permission::Disabled {
        return Some(Refusal::KeyDisabled);
    }
    let entry = open.iter().find(|entry| entry.number == number)?;
    if entry.severity != Severity::Blocker {
        Some(Refusal::NotBlocker)
    } else if entry.opinion_used {
        Some(Refusal::AlreadyAsked)
    } else {
        None
    }
}

/// Reads an opening opinion verdict followed by nonempty evidence.
///
/// # Errors
/// Returns [`OpinionError::MissingVerdict`] or [`OpinionError::MissingEvidence`].
pub fn parse_report(text: &str) -> Result<OpinionReport, OpinionError> {
    let mut lines = text.trim().lines();
    let first = lines.next().ok_or(OpinionError::MissingVerdict)?;
    let keyword = |line: &str| {
        line.replace(['*', '`'], "")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let outcome = match keyword(first).as_str() {
        "OPINION: CONFIRMED" => Outcome::Confirmed,
        "OPINION: NOT CONFIRMED" => Outcome::NotConfirmed,
        _ => return Err(OpinionError::MissingVerdict),
    };
    let mut remaining: Vec<_> = lines.collect();
    // The runner appends the final status line to every message; it is not evidence.
    let last = remaining.iter().rposition(|line| !line.trim().is_empty());
    if let Some(last) = last.filter(|&last| {
        remaining
            .get(last)
            .is_some_and(|line| line.trim().starts_with("STATUS:"))
    }) {
        remaining.truncate(last);
    }
    if remaining.iter().any(|line| keyword(line).starts_with("OPINION:")) {
        return Err(OpinionError::MissingVerdict);
    }
    Ok(OpinionReport {
        outcome,
        evidence: remaining.join("\n").try_into()?,
    })
}

#[cfg(test)]
mod tests;
