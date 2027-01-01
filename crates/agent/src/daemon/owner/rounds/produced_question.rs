//! Post-merge produced task list questions: reading and checking an item's `Produces:` file at the merge commit,
//! asking the producing team's lead, settling the human's answer, holding the producing team open while a question is
//! open, and recovering open questions after a daemon restart.

use std::num::NonZeroU32;

use agent_core::ids::{ItemId, TaskId, TeamId};
use agent_core::questions::QuestionsFile;
use agent_core::state::{MergeReceipt, PrNumber};

use super::{Owner, OwnerError};

#[expect(dead_code, reason = "RED stub wired in GREEN commit")]
impl Owner {
    /// Whether question `number` of `task` is a produced-list question waiting for the human's answer.
    pub(in crate::daemon::owner) fn produced_list_question_waits(&self, _task: &TaskId, _number: NonZeroU32) -> bool {
        false
    }

    /// Whether `team` must stay open for an open produced-list question.
    pub(in crate::daemon::owner) fn produced_list_question_open(&self, _team: &TeamId) -> bool {
        false
    }

    /// Records produced-list questions for merged `items` of `pr` and asks the first deferred question when the lead
    /// can take it.
    pub(super) async fn record_produced_list_questions(
        &mut self,
        _team: &TeamId,
        _pr: PrNumber,
        _items: &[ItemId],
        _receipt: Option<&MergeReceipt>,
    ) -> Result<(), OwnerError> {
        Ok(())
    }

    /// Asks deferred produced-list questions of `team` whose lead can take one now.
    pub(in crate::daemon::owner) async fn ask_deferred_produced_list_for_team(
        &mut self,
        _team: &TeamId,
    ) -> Result<(), OwnerError> {
        Ok(())
    }

    /// Applies the human's answer `file` to produced-list question `number` of `task`.
    pub(in crate::daemon::owner) async fn settle_produced_list_answer(
        &mut self,
        _task: &TaskId,
        _number: NonZeroU32,
        _file: &QuestionsFile,
    ) -> Result<(), OwnerError> {
        Ok(())
    }

    /// Recovers produced-list questions from `produced-lists.json` after a daemon restart.
    pub(in crate::daemon::owner) async fn recover_produced_list_questions(&mut self) -> Result<(), OwnerError> {
        Ok(())
    }
}
