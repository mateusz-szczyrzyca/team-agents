//! Compatibility of baseline gate records and census mismatch outcomes.

use agent_core::state::GateRecord;

#[test]
fn census_failure_round_trips_with_the_original_gate_record_fields() {
    let original: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/gate-before-verification.json")).unwrap();
    let mut census = original.clone();
    census["result"]["outcome"] = serde_json::json!({"kind":"test_census_mismatch","listed":2,"ran":1,"skipped":1});
    for value in [original, census] {
        let parsed = serde_json::from_value::<GateRecord>(value.clone());
        assert!(
            matches!(&parsed, Ok(record) if serde_json::to_value(record).unwrap() == value),
            "{parsed:?}"
        );
    }
}
