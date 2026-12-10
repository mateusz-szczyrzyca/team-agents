//! Containment regressions for the hosted delegation reader.

use super::{PlanProblem, read_plan};
use std::fs;
use std::os::unix::fs::symlink;

const PLAN: &str = "A plan.\n\n1. Work\n[ ] 1.1 Do work\n    For: R1\n    Check: reviewer\n";

#[test]
fn refuses_symlinked_plan_and_parent_directory() {
    for link_parent in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let actual = temp.path().join("actual");
        fs::create_dir(&actual).unwrap();
        fs::write(actual.join("plan.md"), PLAN).unwrap();
        let path = if link_parent {
            let alias = temp.path().join("alias");
            symlink(&actual, &alias).unwrap();
            alias.join("plan.md")
        } else {
            let alias = temp.path().join("plan.md");
            symlink(actual.join("plan.md"), &alias).unwrap();
            alias
        };
        assert!(
            matches!(read_plan(&path), Err(PlanProblem::Read { .. })),
            "symlink parent={link_parent}"
        );
    }
}

#[test]
fn refuses_plan_larger_than_one_mebibyte() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("plan.md");
    fs::write(&path, format!("{PLAN}{}", " ".repeat(1024 * 1024))).unwrap();
    assert!(matches!(read_plan(&path), Err(PlanProblem::Read { .. })));
}

#[test]
fn refuses_special_plan_file_without_waiting_for_a_writer() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("plan.md");
    fs::create_dir(&path).unwrap();
    assert!(matches!(read_plan(&path), Err(PlanProblem::Read { .. })));
}
