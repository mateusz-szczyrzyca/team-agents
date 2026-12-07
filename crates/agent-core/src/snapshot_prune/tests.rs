use std::num::NonZeroU32;

use super::*;

fn task(letter: char) -> TaskId {
    format!("task-20261207-100000-aaa{letter}").parse().unwrap()
}

fn held(letter: char, numbers: &[u32]) -> Vec<HeldSnapshot> {
    numbers
        .iter()
        .map(|number| HeldSnapshot {
            task: task(letter),
            number: *number,
        })
        .collect()
}

fn newest(keep: u32) -> Retention {
    Retention::Newest(NonZeroU32::new(keep).unwrap())
}

/// One row of the table: what is held, the rule, what is in use, and what goes.
struct Case {
    name: &'static str,
    held: Vec<HeldSnapshot>,
    retention: Retention,
    in_use: Vec<HeldSnapshot>,
    removed: Vec<HeldSnapshot>,
}

fn cases() -> Vec<Case> {
    let mut all = bound_cases();
    all.extend(in_use_and_merged_cases());
    all
}

/// The rows about the bound: fewer, exactly, more, one, tasks apart.
fn bound_cases() -> Vec<Case> {
    vec![
        Case {
            name: "fewer than the bound: nothing goes",
            held: held('a', &[1, 2]),
            retention: newest(3),
            in_use: vec![],
            removed: vec![],
        },
        Case {
            name: "exactly the bound: nothing goes",
            held: held('a', &[1, 2, 3]),
            retention: newest(3),
            in_use: vec![],
            removed: vec![],
        },
        Case {
            name: "one more than the bound: the oldest goes",
            held: held('a', &[1, 2, 3, 4]),
            retention: newest(3),
            in_use: vec![],
            removed: held('a', &[1]),
        },
        Case {
            name: "five snapshots leave the newest three",
            held: held('a', &[1, 2, 3, 4, 5]),
            retention: newest(3),
            in_use: vec![],
            removed: held('a', &[1, 2]),
        },
        Case {
            name: "keep one: only the newest stays",
            held: held('a', &[1, 2, 3]),
            retention: newest(1),
            in_use: vec![],
            removed: held('a', &[1, 2]),
        },
        Case {
            name: "numbers that are not consecutive and not in order: the newest by number stay",
            held: held('a', &[9, 2, 40, 7, 5]),
            retention: newest(3),
            in_use: vec![],
            removed: held('a', &[2, 5]),
        },
        Case {
            name: "two tasks of one round are counted apart",
            held: [held('a', &[1, 2, 3, 4]), held('b', &[1, 2, 3])].concat(),
            retention: newest(3),
            in_use: vec![],
            removed: held('a', &[1]),
        },
        Case {
            name: "two tasks both over the bound lose their own oldest, by task and number",
            held: [held('b', &[5, 6, 7, 8]), held('a', &[1, 2, 3, 4, 5])].concat(),
            retention: newest(2),
            in_use: vec![],
            removed: [held('a', &[1, 2, 3]), held('b', &[5, 6])].concat(),
        },
    ]
}

/// The rows about a snapshot in use, a merged round and the odd inputs.
fn in_use_and_merged_cases() -> Vec<Case> {
    vec![
        Case {
            name: "a snapshot of a briefing not yet told stays although it is old",
            held: held('a', &[1, 2, 3, 4, 5]),
            retention: newest(2),
            in_use: held('a', &[2]),
            removed: held('a', &[1, 3]),
        },
        Case {
            name: "a snapshot in use that is among the newest changes nothing",
            held: held('a', &[1, 2, 3]),
            retention: newest(2),
            in_use: held('a', &[3]),
            removed: held('a', &[1]),
        },
        Case {
            name: "a snapshot in use of another task protects nothing here",
            held: held('a', &[1, 2, 3]),
            retention: newest(1),
            in_use: held('b', &[1]),
            removed: held('a', &[1, 2]),
        },
        Case {
            name: "a snapshot in use that is not held is no matter",
            held: held('a', &[1, 2]),
            retention: newest(1),
            in_use: held('a', &[9]),
            removed: held('a', &[1]),
        },
        Case {
            name: "a merged round loses every snapshot of every task",
            held: [held('a', &[1, 2, 3]), held('b', &[4])].concat(),
            retention: Retention::Nothing,
            in_use: vec![],
            removed: [held('a', &[1, 2, 3]), held('b', &[4])].concat(),
        },
        Case {
            name: "a merged round loses the one in use as well: nobody is briefed from it any more",
            held: held('a', &[1, 2]),
            retention: Retention::Nothing,
            in_use: held('a', &[2]),
            removed: held('a', &[1, 2]),
        },
        Case {
            name: "nothing held, nothing to remove",
            held: vec![],
            retention: newest(3),
            in_use: vec![],
            removed: vec![],
        },
        Case {
            name: "a snapshot listed twice is removed once",
            held: [held('a', &[1, 1, 2, 3, 4])].concat(),
            retention: newest(3),
            in_use: vec![],
            removed: held('a', &[1]),
        },
    ]
}

#[test]
fn the_snapshots_that_go_are_decided_by_the_table() {
    for case in cases() {
        assert_eq!(
            snapshots_to_remove(&case.held, case.retention, &case.in_use),
            case.removed,
            "{}",
            case.name
        );
    }
}
