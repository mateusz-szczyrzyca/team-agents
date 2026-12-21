//! Gate records retain the pre-verification format for existing installations.

use agent_core::state::{GateOutcome, GateRecord, GateResult, GateTree};

#[test]
fn a_gate_record_in_the_baseline_format_remains_readable_without_new_fields() {
    let fixture = include_str!("fixtures/gate-before-verification.json");
    let record: GateRecord = serde_json::from_str(fixture).expect("baseline gate record");
    let expected = GateRecord {
        tree: GateTree::Clean,
        result: GateResult {
            head: "40479dbee9daf86e2f7662c08baf96e3e246146b"
                .parse()
                .expect("baseline commit"),
            finished_at: "2026-12-11T00:26:41Z".parse().expect("timestamp"),
            outcome: GateOutcome::Passed,
            check: None,
            log: "/home/example/agents/tasks/task-20261211-002641-dh30/gate-1.log"
                .parse()
                .expect("log path"),
        },
    };
    assert_eq!(record, expected);
    assert_eq!(
        serde_json::to_value(&record).expect("current record"),
        serde_json::from_str::<serde_json::Value>(fixture).expect("baseline JSON")
    );
}

#[test]
fn a_gate_record_without_a_check_field_still_loads() {
    let fixture = include_str!("fixtures/gate-before-check-field.json");
    let record: GateRecord = serde_json::from_str(fixture).expect("gate record without a check field");
    assert_eq!(record.result.check, None);
    let expected = GateRecord {
        tree: GateTree::Clean,
        result: GateResult {
            head: "40479dbee9daf86e2f7662c08baf96e3e246146b"
                .parse()
                .expect("baseline commit"),
            finished_at: "2026-12-11T00:26:41Z".parse().expect("timestamp"),
            outcome: GateOutcome::Passed,
            check: None,
            log: "/home/example/agents/tasks/task-20261211-002641-dh30/gate-1.log"
                .parse()
                .expect("log path"),
        },
    };
    assert_eq!(record, expected);
    assert_eq!(
        serde_json::to_value(&record).expect("current record"),
        serde_json::from_str::<serde_json::Value>(fixture).expect("gate JSON without a check field")
    );
}
