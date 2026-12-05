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
    },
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
        let ItemPhase::Approved { pr, .. } = &self.phase else {
            return Err(InvalidAdvance {
                item: self.id,
                from: self.phase.kind(),
                to: PhaseKind::Fixing,
            }
            .into());
        };
        match gate.outcome {
            super::super::GateOutcome::Passed => return Err(StartBaseGateFixError::PassedGate { head: gate.head }),
            super::super::GateOutcome::Failed { .. } | super::super::GateOutcome::TimedOut => {}
        }
        let count = self.fix_passes.len();
        let pass = u32::try_from(count)
            .ok()
            .and_then(|count| count.checked_add(1))
            .and_then(NonZeroU32::new)
            .ok_or(StartBaseGateFixError::PassLimit { count })?;
        let next = ItemPhase::Fixing {
            assignee: holder,
            branch: pr.branch.clone(),
            pr: pr.clone(),
        };
        let ItemPhase::Approved { reviews, .. } = std::mem::replace(&mut self.phase, next) else {
            return Err(InvalidAdvance {
                item: self.id,
                from: self.phase.kind(),
                to: PhaseKind::Fixing,
            }
            .into());
        };
        self.fix_passes.push(super::FixPass { requested_by: reviews });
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
