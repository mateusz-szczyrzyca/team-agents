//! Unit tests of the control authorization: what authority a request gets and who that says decided.

use super::{Authority, DecidedBy};
use crate::ids::{RunId, SupervisorName, TaskId};

#[test]
fn each_authority_decides_as_its_kind() {
    let task: TaskId = "task-20261111-193001-k3x9".parse().unwrap();
    let run: RunId = "run-20261111-193001-r4b7".parse().unwrap();
    assert_eq!(DecidedBy::from(&Authority::Owner), DecidedBy::Human);
    assert_eq!(DecidedBy::from(&Authority::Legacy), DecidedBy::Human);
    assert_eq!(
        DecidedBy::from(&Authority::Run {
            task: task.clone(),
            run,
        }),
        DecidedBy::Run { task }
    );
}

#[test]
fn a_supervisor_authority_decides_as_the_supervisor() {
    let name: SupervisorName = "alpha".parse().unwrap();
    assert_eq!(
        DecidedBy::from(&Authority::Supervisor { name: name.clone() }),
        DecidedBy::Supervisor { name }
    );
}
