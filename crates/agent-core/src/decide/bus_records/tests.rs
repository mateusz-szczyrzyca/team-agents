//! Pairing ignores cycles, incomplete records and already matching assignments.
use super::*;
use crate::state::fixtures::{agent, task};

#[test]
fn only_exact_crossed_pairs_are_returned_once_in_name_order() {
    let records = |pairs: &[(&str, u32)]| pairs.iter().map(|(name, id)| (agent(name), task(*id))).collect();
    let daemon: BTreeMap<AgentName, TaskId> = records(&[("a", 1), ("b", 2), ("c", 3), ("d", 4)]);
    for (label, bus, expected) in [
        (
            "pair",
            records(&[("a", 2), ("b", 1), ("c", 3), ("d", 4)]),
            vec![(agent("a"), agent("b"))],
        ),
        ("equal", daemon.clone(), vec![]),
        ("cycle", records(&[("a", 2), ("b", 3), ("c", 1), ("d", 4)]), vec![]),
        ("missing", records(&[("a", 2), ("c", 3), ("d", 4)]), vec![]),
        (
            "two",
            records(&[("d", 3), ("c", 4), ("b", 1), ("a", 2)]),
            vec![(agent("a"), agent("b")), (agent("c"), agent("d"))],
        ),
    ] {
        assert_eq!(trades(&daemon, &bus), expected, "{label}");
    }
}
