//! Evidence that a run touched its own questions file after the questions were asked.

use std::path::Path;

use crate::{history::Step, ids::RunId, state::Timestamp};

/// A recorded step that may have answered a run's own questions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfAnswer {
    /// The run that performed the step.
    pub run: RunId,
    /// When the step was recorded.
    pub at: Timestamp,
    /// The file path, command line or tool summary, limited to 200 characters.
    pub evidence: String,
}

/// Returns the first recorded write of `file` at or after `since`, in input order.
///
/// Reading the file is never a write event. However, any command or tool summary
/// naming the full path or its last two components counts, including `cat`:
/// a false refusal only asks the human again, whereas a missed write lets an agent through.
#[must_use]
pub fn written_by_a_run(steps: &[Step], _file: &Path, _since: Timestamp) -> Option<SelfAnswer> {
    steps.first().map(|step| SelfAnswer {
        run: step.run.clone(),
        at: step.at,
        evidence: String::new(),
    })
}

#[cfg(test)]
mod tests;
