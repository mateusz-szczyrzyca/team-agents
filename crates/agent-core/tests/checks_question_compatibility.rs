//! Checks written before supervisor permissions keep their exact serialized representation.

use agent_core::state::ChecksRecord;

/// A checks record in the format written before question issue kinds were retained.
const BEFORE: &str = include_str!("fixtures/checks-before-supervisor-permission.json");

#[test]
fn checks_without_question_kinds_load_and_save_byte_for_byte() {
    let record: ChecksRecord = serde_json::from_str(BEFORE).expect("earlier checks record");

    assert_eq!(serde_json::to_string_pretty(&record).expect("serialize checks"), BEFORE);
}
