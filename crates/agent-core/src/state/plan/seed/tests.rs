use super::*;

#[test]
fn seeded_steps_roundtrip_and_reset_only_for_another_item() {
    let mut keeping = PlanKeeping::new();
    let steps = vec![SeededStep {
        id: "1.7".parse().unwrap(),
        title: "Zażółć".into(),
    }];
    keeping.record_seeded_steps(steps.clone());
    assert_eq!(keeping.seeded_steps(), steps);
    let json = serde_json::to_string(&keeping).unwrap();
    let mut loaded: PlanKeeping = serde_json::from_str(&json).unwrap();
    assert_eq!(loaded.seeded_steps(), steps);
    loaded.send_back(PlanReason::Missing);
    assert_eq!(loaded.seeded_steps(), steps);
    loaded.close_for_next_item();
    assert_eq!(loaded.seeded_steps(), []);
    assert!(!serde_json::to_string(&loaded).unwrap().contains("seeded_steps"));
}

#[test]
fn plan_keeping_written_before_worker_seeding_still_loads() {
    let keeping: PlanKeeping = serde_json::from_str(include_str!("before.json")).unwrap();
    assert_eq!(keeping.sent_back(), 2);
    assert_eq!(keeping.granted(), 1);
    assert!(keeping.judging());
    assert!(keeping.requirements_tied());
    assert_eq!(keeping.seeded_steps(), []);
    assert!(!serde_json::to_string(&keeping).unwrap().contains("seeded_steps"));
}
