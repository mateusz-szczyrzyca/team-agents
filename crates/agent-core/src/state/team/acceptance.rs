//! The acceptance of a finished team by its repository's `before_task_closes` checks.

use serde::{Deserialize, Serialize};

use super::Team;
use crate::config::CheckName;
use crate::ids::TeamId;
use crate::state::checked::CheckedMut;
use crate::state::strict::strict_enum;
use crate::state::values::{CommitId, Timestamp};

/// Where a finished team is in its `before_task_closes` checks before it becomes done; unknown fields are refused.
///
/// A team without this value closes as soon as every item is done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Acceptance {
    /// Every item is done; the checks have not started.
    Pending,
    /// The checks run on the base branch's `commit`.
    Checking {
        /// The commit of the base branch whose checks run.
        commit: CommitId,
        /// When the checks started.
        since: Timestamp,
    },
    /// The checks failed on `commit`; the team stays open until they pass or the base moves.
    Failed {
        /// The commit of the base branch whose checks failed.
        commit: CommitId,
        /// The names of the checks that failed, in the order of the stage.
        checks: Vec<CheckName>,
        /// When the failure was recorded.
        since: Timestamp,
        /// When the failed checks are tried again.
        next_look: Timestamp,
    },
    /// The checks passed; the team is closed.
    Accepted {
        /// When the checks passed.
        at: Timestamp,
        /// What accepted the team.
        by: AcceptanceBy,
    },
}

/// What accepted a finished team.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcceptanceBy {
    /// The checks of `before_task_closes` passed on the base branch.
    Checks,
    /// The human accepted the team before its checks passed.
    Human,
    /// A follow-up team, started by a failed `follow_up_task` check, does the work the checks asked for.
    FollowUp(TeamId),
}

/// How an [`Acceptance`] is read; see [`strict_enum!`].
#[derive(Deserialize)]
#[serde(remote = "Acceptance", tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum AcceptanceWire {
    Pending,
    Checking {
        commit: CommitId,
        since: Timestamp,
    },
    Failed {
        commit: CommitId,
        checks: Vec<CheckName>,
        since: Timestamp,
        next_look: Timestamp,
    },
    Accepted {
        at: Timestamp,
        by: AcceptanceBy,
    },
}

strict_enum!(Acceptance, AcceptanceWire);

impl Team {
    /// The acceptance of a finished team by its `before_task_closes` checks.
    #[must_use]
    pub const fn acceptance(&self) -> Option<&Acceptance> {
        self.acceptance.as_ref()
    }

    /// Records where a finished team is in the acceptance checks.
    pub fn record_acceptance(&mut self, acceptance: Acceptance) {
        self.acceptance = Some(acceptance);
    }
}

impl CheckedMut<'_, Team> {
    /// See [`Team::record_acceptance`].
    pub fn record_acceptance(&mut self, acceptance: Acceptance) {
        self.value.record_acceptance(acceptance);
    }

    /// Moves a failed acceptance on `commit` to its next look; returns whether it did.
    pub fn advance_acceptance(&mut self, commit: &CommitId, next_look: Timestamp) -> bool {
        if let Some(Acceptance::Failed {
            commit: failed,
            next_look: look,
            ..
        }) = &mut self.value.acceptance
            && failed == commit
        {
            *look = next_look;
            return true;
        }
        false
    }
}
