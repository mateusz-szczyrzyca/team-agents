use super::*;

#[test]
fn after_ids_stay_in_note_and_write_back_unchanged() {
    let text = "1. Prepare\n[x] 1.1 First\n[ ] 1.2 Second\n    After:  1.1 , 2.1  \n2. Later\n[x] 2.1 Other\n";
    let plan = parse_plan(text).expect("valid forward and backward references");
    assert_eq!(
        plan.step(&"1.2".parse().unwrap()).unwrap().after(),
        vec!["1.1".parse().unwrap(), "2.1".parse().unwrap()]
    );
    assert_eq!(plan.to_text(), text);
    assert_eq!(plan.step(&"1.1".parse().unwrap()).unwrap().after(), vec![]);
}

#[test]
fn after_refuses_each_invalid_line_with_its_source_line() {
    for (body, kind, expected_line) in [
        ("After:", "empty", 3),
        ("After: word", "bad", 3),
        ("After: 1.9", "unknown", 3),
        ("After: 1.1", "self", 3),
        ("After: 1.2\n    After: 1.2", "duplicate", 4),
        ("After: 1.2,", "bad", 3),
    ] {
        let error = parse_plan(&format!("1. Stage\n[ ] 1.1 Step\n    {body}\n[x] 1.2 Dependency\n")).expect_err(body);
        assert_eq!(error.line().unwrap().get(), expected_line);
        assert!(
            match kind {
                "empty" => matches!(error, PlanError::EmptyAfter { .. }),
                "bad" => matches!(error, PlanError::BadAfter { .. }),
                "unknown" => matches!(error, PlanError::UnknownAfter { step, .. } if step == "1.9".parse().unwrap()),
                "self" => matches!(error, PlanError::SelfAfter { step, .. } if step == "1.1".parse().unwrap()),
                "duplicate" => matches!(
                    error,
                    PlanError::DuplicatePart {
                        part: StepPart::After,
                        ..
                    }
                ),
                _ => panic!("unknown case"),
            },
            "{body}"
        );
    }
}
