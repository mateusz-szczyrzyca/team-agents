//! The verdict of a security check's report and the findings it names, read from the checker's final message.

/// The verdict a security checker's report states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecurityVerdict {
    /// The change is safe to merge.
    Pass,
    /// The checker will not decide: the human is asked.
    AskHuman,
    /// The change must not be merged as it is: the team gets the findings.
    Block,
}

/// One finding of a security checker's report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityFinding {
    /// The finding's identifier, `S<n>`, as the report writes it.
    pub id: String,
    /// The threat it concerns, `T<n>`, without its brackets.
    pub threat: String,
    /// Where the finding is, as `file:line`.
    pub place: String,
    /// The lines of the finding, up to the next finding, a section heading or the report's `STATUS:` line.
    pub text: String,
}

/// A security checker's report: its verdict and the findings it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecurityReport {
    /// The verdict of the report.
    pub verdict: SecurityVerdict,
    /// The findings, in the order the report writes them; empty only for [`SecurityVerdict::Pass`].
    pub findings: Vec<SecurityFinding>,
}

/// Why a security checker's report could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecurityReportProblem {
    /// The report has no verdict line: the first non-empty line is not one.
    #[error("the report has no `SECURITY VERDICT:` line")]
    Missing,
    /// The verdict line names a word that is not a verdict.
    #[error("the verdict line says {word:?}")]
    Unknown {
        /// What the verdict line says after the key.
        word: String,
    },
    /// A block or an ask names no finding.
    #[error("a block or an ask names no `FINDING` line")]
    NoFindings,
}

/// The key that starts a verdict line.
const VERDICT_KEY: &str = "SECURITY VERDICT:";

/// The word of a pass verdict.
const PASS_WORD: &str = "PASS";

/// The word of the verdict that asks the human.
const ASK_HUMAN_WORD: &str = "ASK HUMAN";

/// The word of a block verdict.
const BLOCK_WORD: &str = "BLOCK";

/// The key that starts a finding line.
const FINDING_KEY: &str = "FINDING";

/// The headings that end the text of a finding.
const SECTION_HEADS: [&str; 2] = ["NOTES", "GAPS TOUCHED"];

/// The key that starts the report's closing line.
const STATUS_KEY: &str = "STATUS:";

/// Reads a security checker's report from its final message.
///
/// The first non-empty line must be `SECURITY VERDICT: PASS`, `SECURITY VERDICT: ASK HUMAN` or
/// `SECURITY VERDICT: BLOCK`, with surrounding `*` and whitespace allowed. A line `FINDING S<n> [T<n>] <place>`
/// starts a finding; the finding's text is the lines up to the next finding, a `NOTES` or `GAPS TOUCHED` heading, a
/// `STATUS:` line, or the end. A block or an ask needs at least one finding. The findings of a pass are the report's
/// notes.
///
/// # Errors
/// [`SecurityReportProblem::Missing`] when no line is a verdict line, [`SecurityReportProblem::Unknown`] when the
/// verdict line names another word, [`SecurityReportProblem::NoFindings`] when a block or an ask names no finding.
pub fn parse(report: &str) -> Result<SecurityReport, SecurityReportProblem> {
    let mut lines = report.lines();
    let Some(first) = lines.find(|line| !line.trim().is_empty()) else {
        return Err(SecurityReportProblem::Missing);
    };
    let verdict = verdict_of(first)?;
    let findings = read_findings(lines);
    if findings.is_empty() && verdict != SecurityVerdict::Pass {
        return Err(SecurityReportProblem::NoFindings);
    }
    Ok(SecurityReport { verdict, findings })
}

/// The verdict a line states, or the problem that keeps the line from being one.
fn verdict_of(line: &str) -> Result<SecurityVerdict, SecurityReportProblem> {
    let plain = line.trim().trim_matches('*').trim();
    let Some(word) = plain.strip_prefix(VERDICT_KEY) else {
        return Err(SecurityReportProblem::Missing);
    };
    match word.trim() {
        PASS_WORD => Ok(SecurityVerdict::Pass),
        ASK_HUMAN_WORD => Ok(SecurityVerdict::AskHuman),
        BLOCK_WORD => Ok(SecurityVerdict::Block),
        other => Err(SecurityReportProblem::Unknown { word: other.to_owned() }),
    }
}

/// Reads the findings of a report from the lines that follow its verdict line.
fn read_findings<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<SecurityFinding> {
    let mut findings = Vec::new();
    let mut current: Option<SecurityFinding> = None;
    for line in lines {
        if let Some((id, threat, place)) = finding_head(line) {
            if let Some(finding) = current.take() {
                findings.push(finish(finding));
            }
            current = Some(SecurityFinding {
                id,
                threat,
                place,
                text: String::new(),
            });
        } else if is_section_head(line) {
            if let Some(finding) = current.take() {
                findings.push(finish(finding));
            }
        } else if is_status_line(line) {
            if let Some(finding) = current.take() {
                findings.push(finish(finding));
            }
            break;
        } else if let Some(finding) = current.as_mut() {
            finding.text.push_str(line.trim_end());
            finding.text.push('\n');
        }
    }
    if let Some(finding) = current {
        findings.push(finish(finding));
    }
    findings
}

/// The finding with the surrounding whitespace of its collected text removed.
fn finish(mut finding: SecurityFinding) -> SecurityFinding {
    let text = finding.text.trim().to_owned();
    finding.text = text;
    finding
}

/// The identifier, threat and place of a `FINDING S<n> [T<n>] <place>` line, or `None` when it is not one.
fn finding_head(line: &str) -> Option<(String, String, String)> {
    let mut words = line.split_whitespace();
    if words.next() != Some(FINDING_KEY) {
        return None;
    }
    let id = words.next()?;
    if !is_finding_id(id) {
        return None;
    }
    let threat = threat_of(words.next()?)?;
    let place = words.next()?;
    if words.next().is_some() {
        return None;
    }
    Some((id.to_owned(), threat, place.to_owned()))
}

/// Whether `word` is a finding identifier: `S` followed by at least one digit.
fn is_finding_id(word: &str) -> bool {
    word.strip_prefix('S')
        .is_some_and(|digits| !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()))
}

/// The threat `T<n>` written inside a bracketed token, or `None` when the token is not one.
fn threat_of(word: &str) -> Option<String> {
    let inner = word.strip_prefix('[')?.strip_suffix(']')?;
    let digits = inner.strip_prefix('T')?;
    (!digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())).then(|| inner.to_owned())
}

/// Whether `line` opens a `NOTES` or `GAPS TOUCHED` section.
fn is_section_head(line: &str) -> bool {
    let head = line.trim_start_matches(|c: char| !c.is_alphanumeric());
    SECTION_HEADS.iter().any(|section| head.starts_with(section))
}

/// Whether `line` is the report's closing `STATUS:` line, which ends the message and so the last finding's text.
fn is_status_line(line: &str) -> bool {
    line.trim_start().starts_with(STATUS_KEY)
}

#[cfg(test)]
mod tests;
