//! Corrections without a located finding must not invent one.
use super::*;

#[tokio::test]
async fn an_unlocated_error_requests_all_numbers_without_offering_a_finding_specific_answer() {
    let texts = agent_runtime::autopilot_prompts::AutopilotPrompts::load(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &agent_core::config::Language::default(),
    )
    .await
    .unwrap();

    assert_eq!(
        unlocated_correction(&texts).unwrap(),
        texts
            .render(AutopilotPrompt::ReviewResponseNumbers, &Variables::new())
            .unwrap()
    );
}

#[tokio::test]
async fn rendered_diagnostic_quotes_the_refused_line_and_its_own_unknown_number() {
    let texts = agent_runtime::autopilot_prompts::AutopilotPrompts::load(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &agent_core::config::Language::default(),
    )
    .await
    .unwrap();
    let detail = agent_core::review_findings::AnswerDiagnostic {
        source_line: Some("  FINDING 99: FIXED — café".to_owned()),
        number: std::num::NonZeroU32::new(99),
        mistake: agent_core::review_findings::AnswerMistake::UnknownNumber,
    };
    let rendered = answer_diagnostic(&texts, &detail, "FINDING 1: FIXED\nFINDING 2: FIXED or EXPLAINED — why").unwrap();
    assert!(rendered.contains("FINDING 99"), "{rendered}");
    assert!(rendered.contains("unknown number"), "{rendered}");
    assert!(rendered.contains("  FINDING 99: FIXED — café"), "{rendered}");
    assert!(
        rendered.contains("FINDING 1: FIXED\nFINDING 2: FIXED or EXPLAINED — why"),
        "{rendered}"
    );
}

#[tokio::test]
async fn a_verifier_is_shown_a_form_for_every_open_finding_minor_ones_included() {
    use agent_core::review_findings::{Finding, Severity};
    use agent_core::state::{FindingStatus, Findings, RecordedFinding};
    let texts = agent_runtime::autopilot_prompts::AutopilotPrompts::load(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &agent_core::config::Language::default(),
    )
    .await
    .unwrap();
    let entry = |number: u32, severity| RecordedFinding {
        number: std::num::NonZeroU32::new(number).unwrap(),
        finding: Finding {
            severity,
            rule: "DOC-3".into(),
            place: "src/lib.rs:1".into(),
            text: "wording → clarify".into(),
            check: "read src/lib.rs:1".into(),
        },
        reporter: "inv-codex".parse().unwrap(),
        pass: std::num::NonZeroU32::MIN,
        status: FindingStatus::Open,
    };
    let ledger = Findings::new(vec![entry(1, Severity::Blocker), entry(2, Severity::Minor)]).unwrap();

    let forms = verifier_forms(&texts, &ledger).unwrap();

    assert!(forms.contains("FINDING 1:"), "{forms}");
    assert!(forms.contains("FINDING 2:"), "{forms}");
}

#[tokio::test]
async fn lead_forms_omit_findings_awaiting_an_explanation_verdict_or_opinion() {
    use agent_core::review_findings::{Finding, Report, Severity};
    use agent_core::state::{Findings, Review, ReviewOutcome};
    use std::num::NonZeroU32;
    let texts = agent_runtime::autopilot_prompts::AutopilotPrompts::load(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &agent_core::config::Language::default(),
    )
    .await
    .unwrap();
    let pass = NonZeroU32::MIN;
    let head = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse().unwrap();
    let review = Review {
        reviewer: "inv-codex".parse().unwrap(),
        task: "task-20261111-193007-k3x9".parse().unwrap(),
        requested_at: "2026-11-11T19:30:07Z".parse().unwrap(),
        outcome: ReviewOutcome::Pending,
    };
    let mut ledger = Findings::verifying(
        agent_core::config::Config::from_toml_str("")
            .unwrap()
            .review()
            .min_first_full_reviews(),
    );
    ledger.record(
        review.task.clone(),
        Report {
            findings: [Severity::Major, Severity::Blocker, Severity::Major, Severity::Minor]
                .into_iter()
                .map(|severity| Finding {
                    severity,
                    rule: "ERR-1".into(),
                    place: "src/lib.rs:1".into(),
                    text: "café defect".into(),
                    check: "read src/lib.rs:1".into(),
                })
                .collect(),
            answers: vec![],
        },
    );
    ledger.finish(&[review], pass).unwrap();
    ledger.answer_opinions(
        "FINDING 1: EXPLAINED — the contract covers it\nFINDING 2: SECOND OPINION — the branch is unreachable\nFINDING 3: FIXED",
        pass,
        &head,
        Permission::Enabled,
    ).unwrap();

    let forms = lead_forms(&texts, &ledger, Permission::Enabled).unwrap();

    assert_eq!(
        forms,
        texts
            .render(
                AutopilotPrompt::ReviewResponseForm,
                &Variables::new()
                    .with("number", "3")
                    .unwrap()
                    .with(
                        "allowed",
                        texts
                            .render(AutopilotPrompt::ReviewResponseExplain, &Variables::new())
                            .unwrap()
                            .trim_end()
                    )
                    .unwrap(),
            )
            .unwrap()
    );
}
