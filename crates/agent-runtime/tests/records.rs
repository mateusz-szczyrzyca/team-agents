//! Trusted task records are kept outside the run's writable task directory.

use std::num::NonZeroU32;
use std::path::PathBuf;

use agent_core::config::AbsolutePath;
use agent_core::ids::TaskId;
use agent_core::state::PrNumber;
use agent_runtime::store::Home;

#[test]
fn records_paths_are_outside_the_writable_task_directory() {
    let home = Home::new(&"/srv/agents".parse::<AbsolutePath>().unwrap());
    let task: TaskId = "task-20261111-153601-k3x9".parse().unwrap();
    let root = PathBuf::from("/srv/agents/records/task-20261111-153601-k3x9");
    let pr = PrNumber::new(NonZeroU32::new(7).unwrap());
    for (actual, expected) in [
        (home.records_dir(&task), root.clone()),
        (home.gate_record_file(&task), root.join("gate.json")),
        (home.checks_file(&task), root.join("checks.json")),
        (home.review_report_file(&task, pr, 2), root.join("review-pr7-pass2.md")),
    ] {
        assert_eq!(actual, expected);
        assert!(!actual.starts_with(home.task_dir(&task)));
    }
}
