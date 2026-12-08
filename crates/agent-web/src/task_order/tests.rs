//! Contracts of the order of the tasks: running first, then by the end of the last run, then the rest as given.

use super::*;

/// The timestamp of a fixture.
fn at(text: &str) -> Timestamp {
    text.parse().expect("fixture timestamp")
}

/// A run that started at `started` and ended at `ended`; `None` while it goes on.
fn run(started: &str, ended: Option<&str>) -> RunTimes {
    RunTimes {
        started: at(started),
        ended: ended.map(at),
    }
}

/// The labels of `tasks` after a stable sort by their order.
fn listed<'a>(tasks: &[(&'a str, TaskStatus, Vec<RunTimes>)]) -> Vec<&'a str> {
    let mut keyed: Vec<(&str, TaskOrder)> = tasks
        .iter()
        .map(|(label, status, runs)| (*label, task_order(*status, runs)))
        .collect();
    keyed.sort_by_key(|(_, order)| *order);
    keyed.into_iter().map(|(label, _)| label).collect()
}

#[test]
fn a_running_task_comes_before_a_task_that_ended_and_one_that_never_ran() {
    let tasks = [
        ("a", TaskStatus::Queued, Vec::new()),
        (
            "b",
            TaskStatus::Done,
            vec![run("2026-12-08T10:00:00Z", Some("2026-12-08T11:00:00Z"))],
        ),
        ("c", TaskStatus::Running, vec![run("2026-12-08T09:00:00Z", None)]),
    ];
    assert_eq!(listed(&tasks), ["c", "b", "a"]);
}

#[test]
fn a_waiting_task_is_not_running_so_it_is_ordered_by_its_last_end() {
    let tasks = [
        (
            "a",
            TaskStatus::Waiting,
            vec![run("2026-12-08T09:00:00Z", Some("2026-12-08T10:00:00Z"))],
        ),
        ("b", TaskStatus::Running, vec![run("2026-12-08T08:00:00Z", None)]),
    ];
    assert_eq!(listed(&tasks), ["b", "a"]);
}

#[test]
fn two_running_tasks_are_newest_started_first() {
    let tasks = [
        ("a", TaskStatus::Running, vec![run("2026-12-08T09:00:00Z", None)]),
        ("b", TaskStatus::Running, vec![run("2026-12-08T11:00:00Z", None)]),
    ];
    assert_eq!(listed(&tasks), ["b", "a"]);
}

#[test]
fn a_running_task_is_keyed_by_the_start_of_its_newest_run() {
    let tasks = [
        (
            "a",
            TaskStatus::Running,
            vec![
                run("2026-12-08T12:00:00Z", Some("2026-12-08T12:30:00Z")),
                run("2026-12-08T09:00:00Z", Some("2026-12-08T09:30:00Z")),
            ],
        ),
        ("b", TaskStatus::Running, vec![run("2026-12-08T11:00:00Z", None)]),
    ];
    assert_eq!(listed(&tasks), ["a", "b"]);
}

#[test]
fn two_ended_tasks_are_newest_end_first() {
    let tasks = [
        (
            "a",
            TaskStatus::Done,
            vec![run("2026-12-08T09:00:00Z", Some("2026-12-08T10:00:00Z"))],
        ),
        (
            "b",
            TaskStatus::Failed,
            vec![run("2026-12-08T08:00:00Z", Some("2026-12-08T12:00:00Z"))],
        ),
    ];
    assert_eq!(listed(&tasks), ["b", "a"]);
}

#[test]
fn an_ended_task_is_keyed_by_the_end_of_its_newest_ended_run() {
    let tasks = [
        (
            "a",
            TaskStatus::Done,
            vec![
                run("2026-12-08T09:00:00Z", Some("2026-12-08T13:00:00Z")),
                run("2026-12-08T10:00:00Z", Some("2026-12-08T11:00:00Z")),
            ],
        ),
        (
            "b",
            TaskStatus::Done,
            vec![run("2026-12-08T08:00:00Z", Some("2026-12-08T12:00:00Z"))],
        ),
    ];
    assert_eq!(listed(&tasks), ["a", "b"]);
}

#[test]
fn tasks_that_never_ran_keep_the_order_they_were_given() {
    let tasks = [
        ("c", TaskStatus::Queued, Vec::new()),
        ("a", TaskStatus::Queued, Vec::new()),
        ("e", TaskStatus::Queued, Vec::new()),
    ];
    assert_eq!(listed(&tasks), ["c", "a", "e"]);
}

#[test]
fn tasks_with_the_same_end_keep_the_order_they_were_given() {
    let end = "2026-12-08T10:00:00Z";
    let tasks = [
        ("d", TaskStatus::Done, vec![run("2026-12-08T09:00:00Z", Some(end))]),
        ("b", TaskStatus::Done, vec![run("2026-12-08T09:00:00Z", Some(end))]),
    ];
    assert_eq!(listed(&tasks), ["d", "b"]);
}

#[test]
fn a_running_task_with_no_run_known_is_last_among_the_running() {
    let tasks = [
        ("a", TaskStatus::Running, Vec::new()),
        ("b", TaskStatus::Running, vec![run("2026-12-08T09:00:00Z", None)]),
    ];
    assert_eq!(listed(&tasks), ["b", "a"]);
}

#[test]
fn a_task_with_only_an_unended_run_that_is_not_running_is_not_ordered_by_an_end() {
    let tasks = [
        ("a", TaskStatus::Waiting, vec![run("2026-12-08T09:00:00Z", None)]),
        (
            "b",
            TaskStatus::Done,
            vec![run("2026-12-08T08:00:00Z", Some("2026-12-08T08:30:00Z"))],
        ),
    ];
    assert_eq!(listed(&tasks), ["b", "a"]);
}
