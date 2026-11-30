//! The transitions of the shares of a team: opened, given, reminded, answered, returned, requeued and dropped.
//!
//! Each method is a stub for the RED commit: it accepts every move and records nothing.

use super::Team;
use crate::ids::{AgentName, ItemId, TaskId};
use crate::state::share::{ReturnReason, ShareError, ShareRecord};
use crate::state::values::Timestamp;
use crate::task_list::ShareId;

impl Team {
    /// The shares the team has recorded, in the order they were opened; empty for a team without shares.
    #[must_use]
    pub fn shares(&self) -> &[ShareRecord] {
        &[]
    }

    /// Records every share of `item` that has no record yet, as waiting since `now`.
    ///
    /// # Errors
    /// [`ShareError::TooMany`] when the item has more shares than a share number can name.
    pub fn open_shares(&mut self, _item: ItemId, _now: Timestamp) -> Result<(), ShareError> {
        Ok(())
    }

    /// Gives a waiting share to member `to`, in its task `task`, at `now`.
    ///
    /// # Errors
    /// [`ShareError::Unknown`] or [`ShareError::Transition`] from waiting.
    pub fn give_share(
        &mut self,
        _id: ShareId,
        _to: AgentName,
        _task: TaskId,
        _now: Timestamp,
    ) -> Result<(), ShareError> {
        Ok(())
    }

    /// Marks a given share as reminded once.
    ///
    /// # Errors
    /// [`ShareError::Unknown`] or [`ShareError::Transition`] from a given share that was reminded.
    pub fn remind_share(&mut self, _id: ShareId) -> Result<(), ShareError> {
        Ok(())
    }

    /// Records the answer of member `by` to a given share, at `now`.
    ///
    /// # Errors
    /// [`ShareError::Unknown`] or [`ShareError::Transition`] from anything but given.
    pub fn answer_share(&mut self, _id: ShareId, _by: AgentName, _now: Timestamp) -> Result<(), ShareError> {
        Ok(())
    }

    /// Gives a waiting or given share back to the holder of its item, for `why`, at `now`.
    ///
    /// # Errors
    /// [`ShareError::Unknown`] or [`ShareError::Transition`] from anything but waiting or given.
    pub fn return_share(&mut self, _id: ShareId, _why: ReturnReason, _now: Timestamp) -> Result<(), ShareError> {
        Ok(())
    }

    /// Puts a given share back to waiting at `now`, for a member to take it again.
    ///
    /// # Errors
    /// [`ShareError::Unknown`] or [`ShareError::Transition`] from anything but given.
    pub fn requeue_share(&mut self, _id: ShareId, _now: Timestamp) -> Result<(), ShareError> {
        Ok(())
    }

    /// Drops a waiting share at `now`, because its item left the phases in which shares are given out.
    ///
    /// # Errors
    /// [`ShareError::Unknown`] or [`ShareError::Transition`] from anything but waiting.
    pub fn drop_share(&mut self, _id: ShareId, _now: Timestamp) -> Result<(), ShareError> {
        Ok(())
    }
}
