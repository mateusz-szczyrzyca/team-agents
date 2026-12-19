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
    /// The lines of the finding, up to the next finding or section heading.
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

/// Reads a security checker's report from its final message.
///
/// The first non-empty line must be `SECURITY VERDICT: PASS`, `SECURITY VERDICT: ASK HUMAN` or
/// `SECURITY VERDICT: BLOCK`, with surrounding `*` and whitespace allowed. A line `FINDING S<n> [T<n>] <place>`
/// starts a finding; the finding's text is the lines up to the next finding, a `NOTES` or `GAPS TOUCHED` heading,
/// or the end. A block or an ask needs at least one finding. The findings of a pass are the report's notes.
///
/// # Errors
/// [`SecurityReportProblem::Missing`] when no line is a verdict line, [`SecurityReportProblem::Unknown`] when the
/// verdict line names another word, [`SecurityReportProblem::NoFindings`] when a block or an ask names no finding.
pub fn parse(_report: &str) -> Result<SecurityReport, SecurityReportProblem> {
    Err(SecurityReportProblem::Unknown {
        word: "STUB".to_owned(),
    })
}

#[cfg(test)]
mod tests;
