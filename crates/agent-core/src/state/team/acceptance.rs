//! The acceptance of a finished team by its repository's `before_task_closes` checks.

use serde::{Deserialize, Serialize};

use super::Team;
use crate::config::CheckName;
use crate::state::checked::CheckedMut;
use crate::state::strict::strict_enum;
use crate::state::values::{CommitId, Timestamp};

/// Where a finished team is in the checks of `before_task_closes` before it becomes done.
///
/// A team without this value closes as soon as every item is done. Deserialization refuses fields that the variant
/// does not have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Acceptance {
    /// Every item is done; the checks have not started yet.
    Pending,
    /// The checks run on the base branch's `commit`.
    Checking {
        /// The commit of the base branch whose checks run.
        commit: CommitId,
        /// When the checks started.
        since: Timestamp,
    },
    /// The checks failed on `commit`; the team stays open until they pass or the base branch moves.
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
    /// The checks passed on the base branch; the team is closed.
    Accepted {
        /// When the checks passed.
        at: Timestamp,
        /// What accepted the team.
        by: AcceptanceBy,
    },
}

/// What accepted a finished team.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcceptanceBy {
    /// The checks of `before_task_closes` passed on the base branch.
    Checks,
}

/// How an [`Acceptance`] is read; see [`strict_enum!`].
#[derive(Deserialize)]
#[serde(remote = "Acceptance", tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum AcceptanceWire {
    /// See [`Acceptance::Pending`].
    Pending,
    /// See [`Acceptance::Checking`].
    Checking {
        /// See [`Acceptance::Checking`].
        commit: CommitId,
        /// See [`Acceptance::Checking`].
        since: Timestamp,
    },
    /// See [`Acceptance::Failed`].
    Failed {
        /// See [`Acceptance::Failed`].
        commit: CommitId,
        /// See [`Acceptance::Failed`].
        checks: Vec<CheckName>,
        /// See [`Acceptance::Failed`].
        since: Timestamp,
        /// See [`Acceptance::Failed`].
        next_look: Timestamp,
    },
    /// See [`Acceptance::Accepted`].
    Accepted {
        /// See [`Acceptance::Accepted`].
        at: Timestamp,
        /// See [`Acceptance::Accepted`].
        by: AcceptanceBy,
    },
}

strict_enum!(Acceptance, AcceptanceWire);

impl Team {
    /// The acceptance of a finished team by its repository's `before_task_closes` checks; absent on teams that close
    /// as soon as every item is done.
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
}
