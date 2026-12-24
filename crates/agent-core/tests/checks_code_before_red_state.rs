//! The record of the checks keeps the `CodeBeforeRed` subject, and a record written before it existed still loads.

#[cfg(test)]
mod checks_code_before_red_state {
    use agent_core::decide::checks::Subject;
    use agent_core::decide::control::DecidedBy;
    use agent_core::ids::ItemId;
    use agent_core::state::ChecksRecord;

    const BEFORE: &str = include_str!("fixtures/checks-before-code-before-red.json");

    fn item() -> ItemId {
        "1.1".parse().unwrap()
    }

    #[test]
    fn a_record_written_before_code_before_red_loads_with_its_subjects() {
        let record: ChecksRecord = serde_json::from_str(BEFORE).unwrap();

        assert_eq!(
            record.allowed_of(&[item()]),
            [Subject::Path("tests/old.txt".parse().unwrap()), Subject::NoTests]
        );
        assert_eq!(record.passes_of(&[item()]), 1);
    }

    #[test]
    fn a_record_with_code_before_red_allowed_and_refused_round_trips() {
        let mut record: ChecksRecord = serde_json::from_str(BEFORE).unwrap();
        record.allow(&[item()], &[Subject::CodeBeforeRed], DecidedBy::Human);

        let json = serde_json::to_string(&record).unwrap();
        let back: ChecksRecord = serde_json::from_str(&json).unwrap();

        assert!(json.contains(r#""code_before_red""#), "{json}");
        assert_eq!(back, record);
        assert_eq!(
            back.allowed_of(&[item()]),
            [
                Subject::Path("tests/old.txt".parse().unwrap()),
                Subject::NoTests,
                Subject::CodeBeforeRed
            ]
        );
    }

    #[test]
    fn a_record_with_code_before_red_refused_round_trips() {
        let record: ChecksRecord =
            serde_json::from_str(r#"{"items": {"1.1": {"passes": 2, "allowed": [], "refused": ["code_before_red"]}}}"#)
                .unwrap();

        let json = serde_json::to_string(&record).unwrap();
        let back: ChecksRecord = serde_json::from_str(&json).unwrap();

        assert_eq!(back, record);
        assert_eq!(back.refused_of(&[item()]), [Subject::CodeBeforeRed]);
        assert_eq!(back.allowed_of(&[item()]), Vec::<Subject>::new());
    }
}
