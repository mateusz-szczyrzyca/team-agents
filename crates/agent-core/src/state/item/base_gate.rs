//! Fix passes caused by a failed gate after the harness merged the base.

use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use super::{
    AgentName, BranchName, CommitId, GateResult, InvalidAdvance, ItemPhase, ItemProgress, PhaseKind, Timestamp,
};

/// The failed gate that caused a fix pass, independently of the reviewers' approvals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseGateFixPass {
    /// One-based position in the item's complete fix-pass history.
    pub pass: NonZeroU32,
    /// When the holder was asked to fix the failed gate.
    pub requested_at: Timestamp,
    /// The base branch merged before the gate failed.
    pub base: BranchName,
    /// The recorded failure of the updated commit.
    pub gate: GateResult,
}

/// Why an approved item could not be sent back for its failed base gate.
#[derive(Debug, thiserror::Error)]
pub enum StartBaseGateFixError {
    /// Only an approved item can start this exceptional fix pass.
    #[error(transparent)]
    Transition(#[from] InvalidAdvance),
    /// A successful gate cannot cause a fix pass.
    #[error("gate passed on {head}")]
    PassedGate {
        /// The commit whose gate passed.
        head: CommitId,
    },
    /// The history cannot represent another numbered pass.
    #[error("cannot number base gate fix pass after {count} passes")]
    PassLimit {
        /// Number of already recorded passes.
        count: usize,
        /// The checked conversion failure, absent when addition exceeds the pass range.
        #[source]
        source: Option<std::num::TryFromIntError>,
    },
}

/// Numbers the next pass without truncation or arithmetic overflow.
fn number_pass(count: usize) -> Result<NonZeroU32, StartBaseGateFixError> {
    let number = u32::try_from(count).map_err(|source| StartBaseGateFixError::PassLimit {
        count,
        source: Some(source),
    })?;
    number
        .checked_add(1)
        .and_then(NonZeroU32::new)
        .ok_or(StartBaseGateFixError::PassLimit { count, source: None })
}

/// An invalid gate cause found at the storage boundary.
#[derive(Debug, thiserror::Error)]
pub(super) enum InvalidBaseGateFixPass {
    /// Causes must follow their fix-pass positions without duplicates.
    #[error("base gate fix pass {pass} does not follow {previous}")]
    Order {
        /// Previously recorded pass.
        previous: NonZeroU32,
        /// Duplicate or earlier pass.
        pass: NonZeroU32,
    },
    /// The pass number does not fit the host's address space.
    #[error("cannot address base gate fix pass {pass}")]
    Position {
        /// Stored one-based pass position.
        pass: NonZeroU32,
        /// The checked integer conversion failure.
        source: std::num::TryFromIntError,
    },
    /// A gate cause names a pass that does not exist.
    #[error("base gate fix pass {pass} is outside the history of {count} passes")]
    Missing {
        /// Nonexistent one-based pass position.
        pass: NonZeroU32,
        /// Number of real fix passes.
        count: usize,
    },
    /// Successful gates never cause a fix pass.
    #[error("base gate fix pass {pass} records a passed gate")]
    Passed {
        /// Pass with the invalid gate cause.
        pass: NonZeroU32,
    },
}

/// Validates storage metadata once and returns zero-based positions for review validation.
pub(super) fn check(item: &ItemProgress) -> Result<std::collections::HashSet<usize>, InvalidBaseGateFixPass> {
    let mut previous = None;
    let mut positions = std::collections::HashSet::new();
    for cause in &item.base_gate_fix_passes {
        if let Some(previous) = previous
            && cause.pass <= previous
        {
            return Err(InvalidBaseGateFixPass::Order {
                previous,
                pass: cause.pass,
            });
        }
        let number = usize::try_from(cause.pass.get()).map_err(|source| InvalidBaseGateFixPass::Position {
            pass: cause.pass,
            source,
        })?;
        let index = number.saturating_sub(1);
        if item.fix_passes.get(index).is_none() {
            return Err(InvalidBaseGateFixPass::Missing {
                pass: cause.pass,
                count: item.fix_passes.len(),
            });
        }
        match cause.gate.outcome {
            super::super::GateOutcome::Passed => return Err(InvalidBaseGateFixPass::Passed { pass: cause.pass }),
            super::super::GateOutcome::Failed { .. }
            | super::super::GateOutcome::TimedOut
            | super::super::GateOutcome::TestCensusMismatch { .. } => {}
        }
        positions.insert(index);
        previous = Some(cause.pass);
    }
    Ok(positions)
}

impl ItemProgress {
    /// Sends an approved item back to its holder because the updated branch failed its gate.
    ///
    /// # Errors
    /// [`StartBaseGateFixError::Transition`] unless approved, [`StartBaseGateFixError::PassedGate`] for a passed
    /// gate, or [`StartBaseGateFixError::PassLimit`] if another pass cannot be numbered.
    pub fn start_base_gate_fix(
        &mut self,
        holder: AgentName,
        base: BranchName,
        gate: GateResult,
        requested_at: Timestamp,
    ) -> Result<(), StartBaseGateFixError> {
        let ItemPhase::Approved { pr, reviews } = &mut self.phase else {
            return Err(InvalidAdvance {
                item: self.id,
                from: self.phase.kind(),
                to: PhaseKind::Fixing,
            }
            .into());
        };
        match gate.outcome {
            super::super::GateOutcome::Passed => return Err(StartBaseGateFixError::PassedGate { head: gate.head }),
            super::super::GateOutcome::Failed { .. }
            | super::super::GateOutcome::TimedOut
            | super::super::GateOutcome::TestCensusMismatch { .. } => {}
        }
        let pass = number_pass(self.fix_passes.len())?;
        let next = ItemPhase::Fixing {
            assignee: holder,
            branch: pr.branch.clone(),
            pr: pr.clone(),
        };
        let requested_by = std::mem::take(reviews);
        self.security = None;
        self.phase = next;
        self.fix_passes.push(super::FixPass { requested_by });
        self.base_gate_fix_passes.push(BaseGateFixPass {
            pass,
            requested_at,
            base,
            gate,
        });
        Ok(())
    }

    /// Gate-caused passes, in increasing order of their one-based history position.
    #[must_use]
    pub fn base_gate_fix_passes(&self) -> &[BaseGateFixPass] {
        &self.base_gate_fix_passes
    }

    /// The active gate-caused fix, absent outside its fixing phase.
    #[must_use]
    pub fn active_base_gate_fix(&self) -> Option<&BaseGateFixPass> {
        if !matches!(self.phase, ItemPhase::Fixing { .. }) {
            return None;
        }
        self.base_gate_fix_passes
            .last()
            .filter(|cause| usize::try_from(cause.pass.get()).is_ok_and(|number| number == self.fix_passes.len()))
    }

    /// Passes requested by reviews, excluding passes charged to the gate send-back budget.
    #[must_use]
    pub fn review_requested_fix_passes(&self) -> usize {
        self.fix_passes.len().saturating_sub(self.base_gate_fix_passes.len())
    }
}

#[cfg(test)]
mod tests;

impl super::CheckedMut<'_, ItemProgress> {
    /// Sends the approved item to its holder for a base-gate fix, preserving its actual reviews.
    ///
    /// # Errors
    /// [`StartBaseGateFixError`], as for [`ItemProgress::start_base_gate_fix`].
    pub fn start_base_gate_fix(
        &mut self,
        holder: AgentName,
        base: BranchName,
        gate: GateResult,
        requested_at: Timestamp,
    ) -> Result<(), StartBaseGateFixError> {
        self.value.start_base_gate_fix(holder, base, gate, requested_at)
    }
}
