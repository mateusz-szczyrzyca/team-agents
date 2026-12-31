//! Checks an item's `Produces:` task list at the round's tip before a review is requested.

use super::PublishError;
use super::checks::{Held, Reviewing};
use super::publish::Site;
use crate::daemon::owner::Owner;

impl Owner {
    /// Checks every `Produces:` task list declared by `reviewing.items` at `reviewing.ready.tip`.
    ///
    /// Returns `Ok(None)` when no item declares `Produces:` or every produced task list exists and passes
    /// `check_like_run`.
    ///
    /// # Errors
    /// [`PublishError`] when git cannot read the produced file at the round's tip.
    #[expect(clippy::unused_async, reason = "RED stub; GREEN awaits Git::file_at")]
    pub(super) async fn check_produced_lists(
        &self,
        site: Site<'_>,
        reviewing: &Reviewing<'_>,
    ) -> Result<Option<Held>, PublishError> {
        let Some(team) = self.parts.state.team(site.team) else {
            return Ok(None);
        };
        let list = team.task_list().list();
        let has_produces = reviewing.items.iter().any(|id| !matches!(list.produced(*id), Ok(None)));
        if !has_produces {
            return Ok(None);
        }
        Ok(Some(Held::ProducedList {
            tip: reviewing.ready.tip.clone(),
            text: "stub".to_owned(),
        }))
    }
}
