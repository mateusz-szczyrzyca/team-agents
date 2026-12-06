//! The checks record written before the `CodeBeforeRed` subject existed still loads, and a record that holds that
//! subject reads back as it was written.

#[cfg(test)]
mod checks_record_code_before_red {
    use agent_core::decide::checks::Subject;
    use agent_core::state::ChecksRecord;

    /// A checks record written by the daemon before `code_before_red` was a subject: it has the `no_tests` and path
    /// subjects only.
    const BEFORE: &str = include_str!("fixtures/checks-before-code-before-red.json");

    #[test]
    fn a_record_written_before_the_code_before_red_subject_loads() {
        let record: ChecksRecord = serde_json::from_str(BEFORE).expect("a record of the earlier daemon loads");

        let item = record.items.values().next().expect("the record has its item");
        assert!(item.allowed.contains(&Subject::NoTests));
        assert_eq!(item.allowed.len(), 3);
    }

    #[test]
    fn a_record_with_the_code_before_red_subject_reads_back_as_it_was_written() {
        let mut record: ChecksRecord = serde_json::from_str(BEFORE).expect("a record of the earlier daemon loads");
        for item in record.items.values_mut() {
            item.allowed.insert(Subject::CodeBeforeRed);
        }

        let json = serde_json::to_string(&record).expect("a record is written");

        assert!(json.contains("\"code_before_red\""), "{json}");
        assert_eq!(
            serde_json::from_str::<ChecksRecord>(&json).expect("it reads back"),
            record
        );
    }
}
