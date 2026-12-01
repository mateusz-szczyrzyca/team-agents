//! The run records of one task, newest first, read a page at a time from a sequence cursor: the page of a task's
//! history never decodes the records of the other tasks or the older runs it leaves out.

use std::num::NonZeroUsize;

use agent_core::history::{Record, SequencedRecord};
use agent_core::ids::{TaskId, TeamId};
use agent_runtime::history::{Reader, Store};

use super::support::{database, world};

/// A world whose runs are all of one task, with the task and the team of its first run.
fn runs_of_one_task() -> (super::support::World, TaskId, TeamId) {
    let mut written = (1..200)
        .map(world)
        .find(|world| world.runs.len() >= 3)
        .expect("a seed with three runs");
    let task = written.runs[0].start.task.clone();
    let team = written.runs[0].start.team.clone();
    for run in &mut written.runs {
        run.start.task = task.clone();
    }
    (written, task, team)
}

/// The sequences of the run records of `task` in the history of `team`, newest first: what a page must give.
fn expected_sequences(reader: &Reader, team: &TeamId, task: &TaskId) -> Vec<u64> {
    let records: Vec<SequencedRecord> = reader.team_records(team).expect("the team's records");
    let mut sequences: Vec<u64> = records
        .iter()
        .filter(|record| matches!(&record.record, Record::Run(run) if run.task == *task))
        .map(|record| record.sequence)
        .collect();
    sequences.reverse();
    sequences
}

/// The sequences of the records of a page, in the order of the page.
fn sequences_of(records: &[SequencedRecord]) -> Vec<u64> {
    records.iter().map(|record| record.sequence).collect()
}

#[test]
fn the_newest_run_records_of_a_task_come_first_and_the_limit_takes_that_many() {
    let (_dir, path, mut db) = database();
    let (written, task, team) = runs_of_one_task();
    db.write(&written.records()).unwrap();
    let reader = Reader::open(&path).unwrap();
    let expected = expected_sequences(&reader, &team, &task);

    let page = reader
        .task_run_records(&task, None, NonZeroUsize::new(2).unwrap())
        .unwrap();

    assert_eq!(sequences_of(&page), expected[..2]);
}

#[test]
fn a_cursor_takes_only_the_records_older_than_its_sequence() {
    let (_dir, path, mut db) = database();
    let (written, task, team) = runs_of_one_task();
    db.write(&written.records()).unwrap();
    let reader = Reader::open(&path).unwrap();
    let expected = expected_sequences(&reader, &team, &task);

    let page = reader
        .task_run_records(&task, Some(expected[0]), NonZeroUsize::new(10).unwrap())
        .unwrap();

    assert_eq!(sequences_of(&page), expected[1..]);
}

#[test]
fn a_limit_above_the_count_gives_every_run_record_newest_first() {
    let (_dir, path, mut db) = database();
    let (written, task, team) = runs_of_one_task();
    db.write(&written.records()).unwrap();
    let reader = Reader::open(&path).unwrap();
    let expected = expected_sequences(&reader, &team, &task);

    let page = reader
        .task_run_records(&task, None, NonZeroUsize::new(expected.len() + 5).unwrap())
        .unwrap();

    assert_eq!(sequences_of(&page), expected);
}

#[test]
fn a_task_with_no_run_has_no_run_records() {
    let (_dir, path, mut db) = database();
    let (written, _, _) = runs_of_one_task();
    db.write(&written.records()).unwrap();
    let other = world(9000).runs[0].start.task.clone();
    let reader = Reader::open(&path).unwrap();

    let page = reader
        .task_run_records(&other, None, NonZeroUsize::new(3).unwrap())
        .unwrap();

    assert_eq!(sequences_of(&page), Vec::<u64>::new());
}
