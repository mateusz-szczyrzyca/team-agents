//! The board of the shared devices: what a status answer shows for each resource.

use std::collections::BTreeMap;
use std::time::Duration;

use agent_core::config::CheckName;
use agent_core::decide::resources::Limits;
use agent_core::protocol::ResourceStatus;

use super::Board;

use super::Refusal;
use agent_core::decide::resources::{Caller, Use};

/// The name of a resource, as a rules file writes it.
fn name(text: &str) -> CheckName {
    CheckName::try_from(String::from(text)).unwrap()
}

#[test]
fn the_board_lists_each_resource_free_or_with_its_missing_device() {
    let limits = BTreeMap::from([
        (
            name("rp2350"),
            Limits::new(Duration::from_mins(30), Duration::from_mins(60)),
        ),
        (
            name("scope"),
            Limits::new(Duration::from_mins(5), Duration::from_mins(5)),
        ),
    ]);
    let missing = BTreeMap::from([(name("scope"), String::from("/dev/ttyACM1"))]);
    let board = Board::new(limits, missing);

    assert_eq!(
        board.statuses(),
        vec![
            ResourceStatus {
                name: name("rp2350"),
                holder: None,
                waiting: 0,
                missing: None,
            },
            ResourceStatus {
                name: name("scope"),
                holder: None,
                waiting: 0,
                missing: Some(String::from("/dev/ttyACM1")),
            },
        ]
    );
}

#[test]
fn a_use_of_an_unusable_resource_is_refused_with_its_missing_path_and_queues_nobody() {
    let limits = BTreeMap::from([(
        name("scope"),
        Limits::new(Duration::from_mins(5), Duration::from_mins(5)),
    )]);
    let missing = BTreeMap::from([(name("scope"), String::from("/dev/ttyACM1"))]);
    let board = Board::new(limits, missing);
    let caller = Caller {
        task: "task-20261224-010000-0000".parse().unwrap(),
        what: Use::Command(String::from("scope --capture")),
        at: "2026-12-24T10:00:00Z".parse().unwrap(),
    };

    let refused = board.acquire(&name("scope"), caller);

    assert!(matches!(refused, Err(Refusal::Unusable { ref path, .. }) if path == "/dev/ttyACM1"));
    assert_eq!(board.statuses()[0].holder, None);
    assert_eq!(board.statuses()[0].waiting, 0);
}

#[test]
fn a_use_of_an_undeclared_resource_is_refused_and_changes_no_state() {
    let limits = BTreeMap::from([(
        name("rp2350"),
        Limits::new(Duration::from_mins(30), Duration::from_mins(60)),
    )]);
    let board = Board::new(limits, BTreeMap::new());
    let caller = Caller {
        task: "task-20261224-010000-0000".parse().unwrap(),
        what: Use::Command(String::from("scope --capture")),
        at: "2026-12-24T10:00:00Z".parse().unwrap(),
    };

    let refused = board.acquire(&name("scope"), caller);

    assert!(matches!(refused, Err(Refusal::Undeclared(_))));
    assert_eq!(board.statuses()[0].holder, None);
    assert_eq!(board.statuses()[0].waiting, 0);
}
