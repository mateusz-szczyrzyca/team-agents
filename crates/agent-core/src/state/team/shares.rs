//! The transitions of the shares of a team: opened, given, reminded, answered, returned, requeued and dropped.
//!
//! A share moves only along these transitions; any other move is refused with [`ShareError::Transition`], and a share
//! the team does not record is refused with [`ShareError::Unknown`].

use std::num::NonZeroU16;

use super::{CheckedMut, Team};
use crate::ids::{AgentName, ItemId, TaskId};
use crate::state::share::{OwedAnswer, ReturnReason, ShareError, ShareRecord, ShareState};
use crate::state::values::Timestamp;
use crate::task_list::ShareId;

impl Team {
    /// The shares the team has recorded, in the order they were opened; empty for a team without shares.
    #[must_use]
    pub fn shares(&self) -> &[ShareRecord] {
        &self.shares
    }

    /// Records every share of `item` that has no record yet, as waiting since `now`; a share already recorded keeps its
    /// state.
    ///
    /// # Errors
    /// [`ShareError::TooMany`] when the item has more shares than a share number can name.
    pub fn open_shares(&mut self, item: ItemId, now: Timestamp) -> Result<(), ShareError> {
        let count = self.task_list.list().shares(item).len();
        let Ok(count) = u16::try_from(count) else {
            return Err(ShareError::TooMany { item, count });
        };
        // Share numbers start at 1, so the filter drops nothing: it only converts to the non-zero type.
        for number in (1..=count).filter_map(NonZeroU16::new) {
            let id = ShareId::new(item, number);
            if !self.shares.iter().any(|record| record.id() == id) {
                self.shares
                    .push(ShareRecord::new(id, ShareState::Waiting { since: now }));
            }
        }
        Ok(())
    }

    /// Gives a waiting share to member `to`, in its task `task`, at `now`.
    ///
    /// # Errors
    /// [`ShareError::Unknown`] or [`ShareError::Transition`] from anything but waiting.
    pub fn give_share(&mut self, id: ShareId, to: AgentName, task: TaskId, now: Timestamp) -> Result<(), ShareError> {
        self.move_share(id, |state| match state {
            ShareState::Waiting { .. } => Some(ShareState::Given {
                to,
                task,
                at: now,
                reminded: false,
            }),
            ShareState::Given { .. }
            | ShareState::Answered { .. }
            | ShareState::Returned { .. }
            | ShareState::Dropped { .. } => None,
        })
    }

    /// Marks a given share as reminded once; the reminder is sent after the first period.
    ///
    /// # Errors
    /// [`ShareError::Unknown`] or [`ShareError::Transition`] from anything but a given share not yet reminded.
    pub fn remind_share(&mut self, id: ShareId) -> Result<(), ShareError> {
        self.move_share(id, |state| match state {
            ShareState::Given {
                to,
                task,
                at,
                reminded: false,
            } => Some(ShareState::Given {
                to: to.clone(),
                task: task.clone(),
                at: *at,
                reminded: true,
            }),
            ShareState::Given { reminded: true, .. }
            | ShareState::Waiting { .. }
            | ShareState::Answered { .. }
            | ShareState::Returned { .. }
            | ShareState::Dropped { .. } => None,
        })
    }

    /// Records the answer of member `by` to a given share, at `now`.
    ///
    /// # Errors
    /// [`ShareError::Unknown`] or [`ShareError::Transition`] from anything but given.
    pub fn answer_share(&mut self, id: ShareId, by: AgentName, now: Timestamp) -> Result<(), ShareError> {
        self.move_share(id, |state| match state {
            ShareState::Given { .. } => Some(ShareState::Answered { by, at: now }),
            ShareState::Waiting { .. }
            | ShareState::Answered { .. }
            | ShareState::Returned { .. }
            | ShareState::Dropped { .. } => None,
        })
    }

    /// Gives a waiting or given share back to the holder of its item, for `why`, at `now`.
    ///
    /// # Errors
    /// [`ShareError::Unknown`] or [`ShareError::Transition`] from anything but waiting or given.
    pub fn return_share(&mut self, id: ShareId, why: ReturnReason, now: Timestamp) -> Result<(), ShareError> {
        self.move_share(id, |state| match state {
            ShareState::Waiting { .. } | ShareState::Given { .. } => Some(ShareState::Returned { at: now, why }),
            ShareState::Answered { .. } | ShareState::Returned { .. } | ShareState::Dropped { .. } => None,
        })
    }

    /// Puts a given share back to waiting at `now`, for a member to take it again.
    ///
    /// # Errors
    /// [`ShareError::Unknown`] or [`ShareError::Transition`] from anything but given.
    pub fn requeue_share(&mut self, id: ShareId, now: Timestamp) -> Result<(), ShareError> {
        self.move_share(id, |state| match state {
            ShareState::Given { .. } => Some(ShareState::Waiting { since: now }),
            ShareState::Waiting { .. }
            | ShareState::Answered { .. }
            | ShareState::Returned { .. }
            | ShareState::Dropped { .. } => None,
        })
    }

    /// Drops a waiting share at `now`, because its item left the phases in which shares are given out.
    ///
    /// # Errors
    /// [`ShareError::Unknown`] or [`ShareError::Transition`] from anything but waiting.
    pub fn drop_share(&mut self, id: ShareId, now: Timestamp) -> Result<(), ShareError> {
        self.move_share(id, |state| match state {
            ShareState::Waiting { .. } => Some(ShareState::Dropped { at: now }),
            ShareState::Given { .. }
            | ShareState::Answered { .. }
            | ShareState::Returned { .. }
            | ShareState::Dropped { .. } => None,
        })
    }

    /// Moves the share `id` to the state `next` gives, or refuses the move.
    ///
    /// # Errors
    /// [`ShareError::Unknown`] when the team records no share `id`; otherwise what [`ShareRecord::step`] refuses.
    fn move_share(
        &mut self,
        id: ShareId,
        next: impl FnOnce(&ShareState) -> Option<ShareState>,
    ) -> Result<(), ShareError> {
        match self.shares.iter_mut().find(|record| record.id() == id) {
            Some(record) => record.step(next),
            None => Err(ShareError::Unknown { id }),
        }
    }
}

impl CheckedMut<'_, Team> {
    /// See [`Team::open_shares`].
    ///
    /// # Errors
    /// [`ShareError::TooMany`] when the item has more shares than a share number can name.
    pub fn open_shares(&mut self, item: ItemId, now: Timestamp) -> Result<(), ShareError> {
        self.value.open_shares(item, now)
    }

    /// See [`Team::give_share`].
    ///
    /// # Errors
    /// [`ShareError::Unknown`] or [`ShareError::Transition`] from anything but waiting.
    pub fn give_share(&mut self, id: ShareId, to: AgentName, task: TaskId, now: Timestamp) -> Result<(), ShareError> {
        self.value.give_share(id, to, task, now)
    }

    /// See [`Team::remind_share`].
    ///
    /// # Errors
    /// [`ShareError::Unknown`] or [`ShareError::Transition`] from anything but a given share not yet reminded.
    pub fn remind_share(&mut self, id: ShareId) -> Result<(), ShareError> {
        self.value.remind_share(id)
    }

    /// See [`Team::answer_share`].
    ///
    /// # Errors
    /// [`ShareError::Unknown`] or [`ShareError::Transition`] from anything but given.
    pub fn answer_share(&mut self, id: ShareId, by: AgentName, now: Timestamp) -> Result<(), ShareError> {
        self.value.answer_share(id, by, now)
    }

    /// See [`Team::return_share`].
    ///
    /// # Errors
    /// [`ShareError::Unknown`] or [`ShareError::Transition`] from anything but waiting or given.
    pub fn return_share(&mut self, id: ShareId, why: ReturnReason, now: Timestamp) -> Result<(), ShareError> {
        self.value.return_share(id, why, now)
    }

    /// See [`Team::requeue_share`].
    ///
    /// # Errors
    /// [`ShareError::Unknown`] or [`ShareError::Transition`] from anything but given.
    pub fn requeue_share(&mut self, id: ShareId, now: Timestamp) -> Result<(), ShareError> {
        self.value.requeue_share(id, now)
    }

    /// See [`Team::drop_share`].
    ///
    /// # Errors
    /// [`ShareError::Unknown`] or [`ShareError::Transition`] from anything but waiting.
    pub fn drop_share(&mut self, id: ShareId, now: Timestamp) -> Result<(), ShareError> {
        self.value.drop_share(id, now)
    }
}

impl Team {
    /// Records that the member of share `id` was asked for the answer file of the share, which had no text: returns `true`
    /// the first time and `false` after it. The mark lives in the team, so a share of another team is asked on its own.
    ///
    /// # Errors
    /// [`ShareError::Unknown`] when the team records no share `id`.
    pub fn mark_share_file_asked(&mut self, id: ShareId) -> Result<bool, ShareError> {
        self.known_share(id)?;
        if self.share_files_asked.contains(&id) {
            return Ok(false);
        }
        self.share_files_asked.push(id);
        Ok(true)
    }

    /// Whether the member of share `id` was already asked for the answer file of the share.
    #[must_use]
    pub fn share_file_asked(&self, id: ShareId) -> bool {
        self.share_files_asked.contains(&id)
    }

    /// Keeps the answer `text` of share `id`, for `to`, until the bus has taken its chat.
    ///
    /// # Errors
    /// [`ShareError::Unknown`] when the team records no share `id`.
    pub fn owe_share_answer(&mut self, id: ShareId, to: AgentName, text: String) -> Result<(), ShareError> {
        self.known_share(id)?;
        self.share_answers_owed.push(OwedAnswer::new(id, to, text));
        Ok(())
    }

    /// The answers the bus has not taken yet, oldest first; empty for a team without any.
    #[must_use]
    pub fn owed_share_answers(&self) -> &[OwedAnswer] {
        &self.share_answers_owed
    }

    /// Drops the owed answer of share `id` once the bus has taken its chat; `false` when none is owed.
    pub fn settle_share_answer(&mut self, id: ShareId) -> bool {
        let before = self.share_answers_owed.len();
        self.share_answers_owed.retain(|owed| owed.share() != id);
        self.share_answers_owed.len() != before
    }

    /// Refuses a share the team does not record.
    fn known_share(&self, id: ShareId) -> Result<(), ShareError> {
        if self.shares.iter().any(|record| record.id() == id) {
            Ok(())
        } else {
            Err(ShareError::Unknown { id })
        }
    }
}

impl CheckedMut<'_, Team> {
    /// See [`Team::mark_share_file_asked`].
    ///
    /// # Errors
    /// [`ShareError::Unknown`] when the team records no share `id`.
    pub fn mark_share_file_asked(&mut self, id: ShareId) -> Result<bool, ShareError> {
        self.value.mark_share_file_asked(id)
    }

    /// See [`Team::owe_share_answer`].
    ///
    /// # Errors
    /// [`ShareError::Unknown`] when the team records no share `id`.
    pub fn owe_share_answer(&mut self, id: ShareId, to: AgentName, text: String) -> Result<(), ShareError> {
        self.value.owe_share_answer(id, to, text)
    }

    /// See [`Team::settle_share_answer`].
    pub fn settle_share_answer(&mut self, id: ShareId) -> bool {
        self.value.settle_share_answer(id)
    }
}
