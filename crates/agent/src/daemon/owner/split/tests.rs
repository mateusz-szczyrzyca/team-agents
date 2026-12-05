//! Exact catalog explanations for every split-policy fault.
use super::*;
use agent_core::decide::split::approval::ProposalFault;
use agent_core::state::split::proposal::Estimate;

#[tokio::test]
async fn every_fault_has_its_own_catalog_text_and_names_its_part() {
    let texts = agent_runtime::team_prompts::TeamPrompts::load(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &agent_core::config::Language::default(),
    )
    .await
    .unwrap();
    let a = "a".to_owned().try_into().unwrap();
    let b = "b".to_owned().try_into().unwrap();
    let cases = [
        (
            ProposalFault::Unreadable { part: Some(b) },
            "Part b cannot be read in the proposal form. Correct its fields and submit the whole proposal again.\n",
        ),
        (
            ProposalFault::Unreadable { part: None },
            "Part unknown cannot be read in the proposal form. Correct its fields and submit the whole proposal again.\n",
        ),
        (
            ProposalFault::MissingChecks { part: a },
            "Part a has no checks. State how its deliverable will be checked and submit the whole proposal again.\n",
        ),
        (
            ProposalFault::Cycle { part: b },
            "Part b belongs to a dependency cycle. Remove the cycle and submit the whole proposal again.\n",
        ),
        (
            ProposalFault::FirstPartDepends { part: a },
            "Part a must depend on nothing. Reorder the parts or remove its dependencies and submit the whole proposal again.\n",
        ),
        (
            ProposalFault::UnknownDependency { part: b, dependency: a },
            "Part b depends on unknown part a. Use only parts in this proposal and submit the whole proposal again.\n",
        ),
        (
            ProposalFault::DuplicateDependency { part: b, dependency: a },
            "Part b repeats dependency a. List it once and submit the whole proposal again.\n",
        ),
        (
            ProposalFault::EmptyTitle { part: a },
            "Part a has no title. Name its deliverable and submit the whole proposal again.\n",
        ),
        (
            ProposalFault::EmptyDeliverable { part: a },
            "Part a has no deliverable. State its independent result and submit the whole proposal again.\n",
        ),
        (
            ProposalFault::PartCount { count: 1 },
            "The proposal has 1 parts. Supply between 2 and 26 independently checkable parts and submit the whole proposal again.\n",
        ),
        (
            ProposalFault::AboveLimit {
                part: a,
                estimate: Estimate::new(2000.into(), "pages".to_owned()).unwrap(),
                limit: 1500,
            },
            "Part a estimates 2000 pages, above the limit of 1500. Split it further and submit the whole proposal again.\n",
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(fault, _)| fault_text(&texts, fault).unwrap())
        .collect();
    let expected: Vec<_> = cases.iter().map(|(_, text)| text.to_string()).collect();
    assert_eq!(actual, expected);
}

#[test]
fn unreadable_example_keeps_the_parts_with_the_fields_a_verdict_accepts() {
    let item: ItemId = "1.1".parse().unwrap();
    let text = serde_json::json!({
        "parent": "9.9", "scope": {"kind": "unchanged"}, "extra": true,
        "parts": [
            {"title": "Première", "delivers": "Doc", "checks": "Read", "depends_on": [], "estimate": {"amount": 1, "unit": "pages"}, "tier": "worker", "note": "dropped"},
            {"title": "Second", "delivers": "Bundle", "checks": "", "depends_on": ["a"]},
            "not a part"
        ]
    })
    .to_string();

    let example = unreadable_example(&text, item);

    assert_eq!(
        example,
        serde_json::json!({"parent": "1.1", "parts": [
            {"title": "Première", "delivers": "Doc", "checks": "Read", "depends_on": [], "estimate": {"amount": 1, "unit": "pages"}, "tier": "worker"},
            {"title": "Second", "delivers": "Bundle", "checks": "", "depends_on": ["a"]}
        ]})
    );
}

#[test]
fn unreadable_example_has_no_parts_when_the_text_is_not_json_or_has_none() {
    let item: ItemId = "1.1".parse().unwrap();
    for text in ["", "{not json", "[1, 2]", r#"{"parent":"1.1"}"#, r#"{"parts":"none"}"#] {
        assert_eq!(
            unreadable_example(text, item),
            serde_json::json!({"parent": "1.1", "parts": []}),
            "{text:?}"
        );
    }
}

#[tokio::test]
async fn split_question_keeps_self_answer_markers() {
    use crate::daemon::owner::fixture::Daemon;
    use crate::fixtures::{solo_state, task};
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let located = owner.locate(&task(1)).unwrap();
    std::fs::create_dir_all(daemon.home.task_dir(&task(1))).unwrap();
    let keeping = ProposalKeeping::new(serde_json::json!({
        "parent": "1.1", "scope": {"kind": "more", "reason": "extra work"},
        "parts": [
            {"title":"First", "delivers":"First doc", "checks":"Read", "depends_on":[], "estimate":{"amount":1,"unit":"lines"}},
            {"title":"Second", "delivers":"Second doc", "checks":"Read", "depends_on":["a"], "estimate":{"amount":1,"unit":"lines"}}
        ]
    }).to_string()).unwrap();
    assert!(matches!(
        owner
            .decide_split(&task(1), &located, "1.1".parse().unwrap(), keeping)
            .await
            .unwrap(),
        ProposalEnd::Questions
    ));
    let number = std::num::NonZeroU32::new(1).unwrap();
    let text = std::fs::read(daemon.questions_file(1, 1)).unwrap();
    assert_ne!(text, [] as [u8; 0]);
    assert_eq!(
        std::fs::read(daemon.home.questions_asked_file(&task(1), number)).unwrap(),
        text
    );
    assert!(daemon.home.questions_checked_since_file(&task(1), number).exists());
}
