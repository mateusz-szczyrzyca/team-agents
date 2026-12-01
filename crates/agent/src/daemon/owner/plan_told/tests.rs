//! Tests of the memory of what was told about unreadable plans, and the helpers other tests of the owner use to seed
//! and inspect it. They live in a child module, which sees the private parts of [`PlanTold`] without their being
//! widened for the sake of tests.

use std::collections::BTreeSet;

use agent_core::ids::TaskId;

use super::{PlanTextDigest, PlanTold};
use crate::fixtures::task;

impl PlanTold {
    /// Notes every task of `tasks` as told about the text with this `digest`.
    pub(in crate::daemon::owner) fn seed(&mut self, tasks: &[TaskId], digest: PlanTextDigest) {
        for task in tasks {
            self.remember(task, digest);
        }
    }

    /// The tasks that have a record, whatever the text told.
    pub(in crate::daemon::owner) fn recorded_tasks(&self) -> BTreeSet<TaskId> {
        self.last.keys().cloned().collect()
    }
}

#[test]
fn a_text_is_told_for_the_task_that_was_told_it_only() {
    let mut told = PlanTold::default();
    let digest = PlanTextDigest::of("a plan that does not read");
    told.remember(&task(1), digest);

    assert!(told.is_told(&task(1), digest));
    assert!(!told.is_told(&task(2), digest));
    assert!(!told.is_told(&task(1), PlanTextDigest::of("another text")));
}

#[test]
fn forget_tasks_drops_the_records_of_the_given_tasks_only() {
    let mut told = PlanTold::default();
    let digest = PlanTextDigest::of("a plan that does not read");
    told.seed(&[task(1), task(2), task(3)], digest);

    told.forget_tasks(&[task(1), task(2)]);

    assert_eq!(told.recorded_tasks(), BTreeSet::from([task(3)]));
}
