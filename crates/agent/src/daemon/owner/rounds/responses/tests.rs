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
                        format!(
                            "{}\n{}",
                            texts
                                .render(AutopilotPrompt::ReviewResponseExplain, &Variables::new())
                                .unwrap()
                                .trim_end(),
                            texts
                                .render(AutopilotPrompt::ReviewResponseAccepted, &Variables::new())
                                .unwrap()
                                .trim_end()
                        )
                    )
                    .unwrap(),
            )
            .unwrap()
    );
}

/// The pull request's texts, with no GitHub behind them: the answers of a fix pass are read without a call.
async fn pulls_without_github() -> Pulls {
    let prompts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    let language = agent_core::config::Language::default();
    Pulls {
        texts: std::sync::Arc::new(
            agent_runtime::autopilot_prompts::AutopilotPrompts::load(&prompts, &language)
                .await
                .unwrap(),
        ),
        checks: std::sync::Arc::new(
            agent_runtime::checks_prompts::ChecksPrompts::load(&prompts, &language)
                .await
                .unwrap(),
        ),
        settings: agent_runtime::github::GitHubSettings::default(),
        token: serde_json::from_value(serde_json::json!("test-token")).unwrap(),
        trusted: Vec::new(),
    }
}

/// A ledger of 21 findings from pass 1, of which the last is a blocker.
fn ledger_ending_with_a_blocker() -> agent_core::state::Findings {
    let entries = (1..=21_u32)
        .map(|number| agent_core::state::RecordedFinding {
            number: std::num::NonZeroU32::new(number).unwrap(),
            finding: agent_core::review_findings::Finding {
                severity: if number == 21 {
                    agent_core::review_findings::Severity::Blocker
                } else {
                    agent_core::review_findings::Severity::Minor
                },
                rule: "ERR-3".into(),
                place: "src/lib.rs:1".into(),
                text: "text".into(),
                check: "read src/lib.rs:1".into(),
            },
            reporter: "inv-codex".parse().unwrap(),
            pass: std::num::NonZeroU32::MIN,
            status: agent_core::state::FindingStatus::Open,
        })
        .collect();
    agent_core::state::Findings::new(entries).unwrap()
}

#[tokio::test]
async fn a_fix_response_accepting_a_finding_the_human_named_is_taken() {
    let pulls = pulls_without_github().await;
    let head = "0123456789abcdef0123456789abcdef01234567"
        .parse::<agent_core::state::CommitId>()
        .unwrap();
    let mut accepted = agent_core::review_response::opinion::HumanAcceptances::default();
    accepted.insert(
        std::num::NonZeroU32::new(8).unwrap(),
        std::num::NonZeroU32::new(21).unwrap(),
    );
    let mut ledger = ledger_ending_with_a_blocker();

    let answer = fix_answer(
        &pulls,
        &mut ledger,
        "FINDING 21: ACCEPTED — questions-8: known limitation",
        1,
        Some(&head),
        Permission::Enabled,
        &accepted,
    )
    .unwrap();

    assert!(matches!(answer, FixAnswer::Accepted(_)), "{answer:?}");
    assert_eq!(
        ledger.entries()[20].status,
        agent_core::state::FindingStatus::AcceptedByHuman
    );
}

#[tokio::test]
async fn a_fix_response_accepting_a_finding_without_a_human_answer_is_corrected() {
    let pulls = pulls_without_github().await;
    let head = "0123456789abcdef0123456789abcdef01234567"
        .parse::<agent_core::state::CommitId>()
        .unwrap();
    let mut ledger = ledger_ending_with_a_blocker();

    let answer = fix_answer(
        &pulls,
        &mut ledger,
        "FINDING 21: ACCEPTED — questions-8: known limitation",
        1,
        Some(&head),
        Permission::Enabled,
        &agent_core::review_response::opinion::HumanAcceptances::default(),
    )
    .unwrap();

    assert!(matches!(answer, FixAnswer::Correction(_)), "{answer:?}");
    assert_eq!(ledger.entries()[20].status, agent_core::state::FindingStatus::Open);
}

#[tokio::test]
async fn an_acceptance_without_its_reason_is_corrected_with_the_acceptance_form_for_each_severity() {
    let pulls = pulls_without_github().await;
    let head = "0123456789abcdef0123456789abcdef01234567"
        .parse::<agent_core::state::CommitId>()
        .unwrap();
    for severity in ["BLOCKER", "MAJOR"] {
        let mut value = serde_json::to_value(ledger_ending_with_a_blocker()).unwrap();
        value["entries"][20]["finding"]["severity"] = serde_json::json!(severity);
        let mut ledger: agent_core::state::Findings = serde_json::from_value(value).unwrap();

        let answer = fix_answer(
            &pulls,
            &mut ledger,
            "FINDING 21: ACCEPTED — questions-8:",
            1,
            Some(&head),
            Permission::Enabled,
            &agent_core::review_response::opinion::HumanAcceptances::default(),
        )
        .unwrap();

        let FixAnswer::Correction(text) = answer else {
            panic!("an acceptance without a reason is returned for correction, for {severity}");
        };
        assert!(text.contains("ACCEPTED — questions-K: why"), "{severity}: {text}");
        if severity == "MAJOR" {
            assert!(!text.contains("SECOND OPINION"), "{text}");
        }
    }
}

#[test]
fn a_questions_copy_names_the_findings_of_the_ledger_it_mentions() {
    let ledger = ledger_ending_with_a_blocker();

    let named = findings_named_in(
        "Accept finding 21 as a known limitation, see #3 and FINDING 99.",
        &ledger,
    );

    assert_eq!(
        named,
        std::collections::BTreeSet::from([
            std::num::NonZeroU32::new(3).unwrap(),
            std::num::NonZeroU32::new(21).unwrap(),
        ])
    );
}

/// The numbered set built from `numbers`, for comparing the result of [`findings_named_in`].
fn finding_numbers(numbers: impl IntoIterator<Item = u32>) -> std::collections::BTreeSet<std::num::NonZeroU32> {
    numbers
        .into_iter()
        .map(|number| std::num::NonZeroU32::new(number).unwrap())
        .collect()
}

/// A ledger whose findings are numbered from 1 to `last`, all open minor findings.
fn ledger_with_findings(last: u32) -> agent_core::state::Findings {
    let entries = (1..=last)
        .map(|number| agent_core::state::RecordedFinding {
            number: std::num::NonZeroU32::new(number).unwrap(),
            finding: agent_core::review_findings::Finding {
                severity: agent_core::review_findings::Severity::Minor,
                rule: "ERR-3".into(),
                place: "src/lib.rs:1".into(),
                text: "text".into(),
                check: "read src/lib.rs:1".into(),
            },
            reporter: "inv-codex".parse().unwrap(),
            pass: std::num::NonZeroU32::MIN,
            status: agent_core::state::FindingStatus::Open,
        })
        .collect();
    agent_core::state::Findings::new(entries).unwrap()
}

#[test]
fn plural_findings_with_and_name_each_number() {
    let ledger = ledger_ending_with_a_blocker();

    let named = findings_named_in("Findings 2 and 3 (part 3.2b)", &ledger);

    assert_eq!(named, finding_numbers([2, 3]));
}

#[test]
fn a_comma_list_and_an_or_name_each_number() {
    let ledger = ledger_ending_with_a_blocker();

    let named = findings_named_in("findings 1, 2 or 4", &ledger);

    assert_eq!(named, finding_numbers([1, 2, 4]));
}

#[test]
fn a_range_of_findings_names_every_number_in_it() {
    let ledger = ledger_ending_with_a_blocker();

    let hyphen = findings_named_in("findings 2-4", &ledger);
    let en_dash = findings_named_in("findings 2–4", &ledger);

    assert_eq!(hyphen, finding_numbers([2, 3, 4]));
    assert_eq!(en_dash, finding_numbers([2, 3, 4]));
}

#[test]
fn a_list_ends_at_the_first_other_word() {
    let ledger = ledger_ending_with_a_blocker();

    let named = findings_named_in("findings 2 and 3 of 2024, see 5", &ledger);

    assert_eq!(named, finding_numbers([2, 3]));
}

#[test]
fn an_ampersand_and_mixed_separators_name_each_number() {
    let ledger = ledger_ending_with_a_blocker();

    let named = findings_named_in("findings 1 & 3, 5 or 7", &ledger);

    assert_eq!(named, finding_numbers([1, 3, 5, 7]));
}

#[test]
fn a_serial_comma_before_a_conjunction_keeps_the_list_going() {
    let ledger = ledger_ending_with_a_blocker();

    let and = findings_named_in("findings 1, 2, and 3", &ledger);
    let or = findings_named_in("findings 1, 2, or 4", &ledger);
    let ampersand = findings_named_in("findings 1, 2, & 3", &ledger);

    assert_eq!(and, finding_numbers([1, 2, 3]));
    assert_eq!(or, finding_numbers([1, 2, 4]));
    assert_eq!(ampersand, finding_numbers([1, 2, 3]));
}

#[test]
fn a_reversed_or_huge_range_names_only_its_ends() {
    let reversed = findings_named_in("findings 4-2", &ledger_ending_with_a_blocker());
    assert_eq!(reversed, finding_numbers([2, 4]));

    let ledger = ledger_with_findings(60);
    let huge = findings_named_in("findings 2-60", &ledger);
    assert_eq!(huge, finding_numbers([2, 60]));

    let fifty = findings_named_in("findings 2-51", &ledger);
    assert_eq!(fifty, finding_numbers(2..=51));
}

#[test]
fn a_range_of_fifty_one_numbers_names_only_its_ends() {
    let ledger = ledger_with_findings(60);

    let named = findings_named_in("findings 2-52", &ledger);

    assert_eq!(named, finding_numbers([2, 52]));
}

/// Reads the human's copy of question 8 of task `k3x9` under `home` against a ledger whose finding 21 is a blocker.
fn acceptances_of_copy(home: &agent_runtime::store::Home) -> agent_core::review_response::opinion::HumanAcceptances {
    let task: agent_core::ids::TaskId = "task-20261111-153002-k3x9".parse().unwrap();
    // The reader is async, as the owner's is; these tests are not, so they run it on a runtime of their own.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(read_human_acceptances(
        home,
        &[(task, std::num::NonZeroU32::new(8).unwrap())],
        &ledger_ending_with_a_blocker(),
    ))
}

/// A home under a temporary directory, whose records hold the copy of question 8 at `copy_path`.
fn home_with_copy(dir: &tempfile::TempDir) -> agent_runtime::store::Home {
    use std::str::FromStr;

    let home = agent_runtime::store::Home::new(
        &agent_core::config::AbsolutePath::from_str(dir.path().to_str().unwrap()).unwrap(),
    );
    let task: agent_core::ids::TaskId = "task-20261111-153002-k3x9".parse().unwrap();
    std::fs::create_dir_all(home.records_dir(&task)).unwrap();
    home
}

#[test]
fn a_copy_that_is_a_fifo_names_nothing_and_does_not_wait_for_a_writer() {
    let dir = tempfile::tempdir().unwrap();
    let home = home_with_copy(&dir);
    let task: agent_core::ids::TaskId = "task-20261111-153002-k3x9".parse().unwrap();
    let copy = home.questions_file(&task, std::num::NonZeroU32::new(8).unwrap());
    rustix::fs::mkfifoat(rustix::fs::CWD, &copy, rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR).unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    // Without a non-blocking open the read waits for a writer that never comes: the thread is then left behind, and the
    // test fails at the timeout instead of hanging.
    std::thread::spawn(move || {
        sender
            .send(acceptances_of_copy(&home))
            .expect("the test is still waiting for the result");
    });

    let acceptances = receiver
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the copy is read without waiting for a writer");

    assert_eq!(
        acceptances,
        agent_core::review_response::opinion::HumanAcceptances::default()
    );
}

#[test]
fn a_copy_longer_than_the_limit_names_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let home = home_with_copy(&dir);
    let task: agent_core::ids::TaskId = "task-20261111-153002-k3x9".parse().unwrap();
    let copy = home.questions_file(&task, std::num::NonZeroU32::new(8).unwrap());
    let mut text = "accept finding 21 as a known limitation\n".to_owned();
    text.push_str(&"x".repeat(HUMAN_COPY_LIMIT));
    std::fs::write(&copy, text).unwrap();

    let acceptances = acceptances_of_copy(&home);

    assert_eq!(
        acceptances,
        agent_core::review_response::opinion::HumanAcceptances::default()
    );
}

/// The team of the findings fixture, whose member `task-20261111-193002-k3x9` answered question 1 at 19:37:30 and works
/// for round `round-20261111-193005-m4k2`, opened at 19:30:05; `answered_at` replaces that time when it is given.
fn fixture_team(answered_at: Option<&str>) -> agent_core::state::State {
    let mut value: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../agent-core/tests/fixtures/state-before-findings.json"
    ))
    .unwrap();
    if let Some(at) = answered_at {
        // The question is asked before the answer, so both move before the round opened at 19:30:05.
        value["teams"][0]["crew"]["members"][0]["questions"][0]["asked_at"] = serde_json::json!("2026-11-11T19:20:00Z");
        value["teams"][0]["crew"]["members"][0]["questions"][0]["state"]["at"] = serde_json::json!(at);
    }
    agent_core::state::State::from_json(&value.to_string()).unwrap()
}

#[test]
fn a_question_answered_after_the_round_opened_is_one_of_its_acceptances_candidates() {
    let state = fixture_team(None);
    let team = &state.teams()[0];
    let round = &team.rounds()[0];

    let answered = answered_since(team, round);

    assert_eq!(
        answered,
        vec![("task-20261111-193002-k3x9".parse().unwrap(), std::num::NonZeroU32::MIN,)]
    );
}

#[test]
fn a_question_answered_before_the_round_opened_is_not_one_of_its_acceptances_candidates() {
    let state = fixture_team(Some("2026-11-11T19:25:00Z"));
    let team = &state.teams()[0];
    let round = &team.rounds()[0];

    assert_eq!(answered_since(team, round), Vec::new());
}

#[test]
fn a_question_of_the_lead_that_names_no_run_of_the_round_is_a_candidate() {
    // The lead of the team has no run that names the round: its answer is still one of the round's acceptances.
    let mut value: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../agent-core/tests/fixtures/state-before-findings.json"
    ))
    .unwrap();
    let team = &mut value["teams"][0];
    team["crew"]["coordinator"]["runs"] = serde_json::json!([]);
    team["crew"]["coordinator"]["questions"] = serde_json::json!([{
        "number": 1,
        "file": "/home/dev/agents-test/tasks/task-20261111-193001-k3x9/questions-1.md",
        "asked_at": "2026-11-11T19:31:00Z",
        "state": { "status": "answered", "at": "2026-11-11T19:35:00Z", "via": "saved_file" }
    }]);
    // The member's answer is from before the round opened, so only the lead's answer is a candidate.
    team["crew"]["members"][0]["questions"][0]["asked_at"] = serde_json::json!("2026-11-11T19:20:00Z");
    team["crew"]["members"][0]["questions"][0]["state"]["at"] = serde_json::json!("2026-11-11T19:25:00Z");
    let state = agent_core::state::State::from_json(&value.to_string()).unwrap();
    let team = &state.teams()[0];
    let round = &team.rounds()[0];

    assert_eq!(
        answered_since(team, round),
        vec![("task-20261111-193001-k3x9".parse().unwrap(), std::num::NonZeroU32::MIN)]
    );
}

/// A home whose records hold `text` as the human's copy of question `number` of `task`.
fn home_with_human_copy(
    dir: &tempfile::TempDir,
    task: &agent_core::ids::TaskId,
    number: u32,
    text: &str,
) -> agent_runtime::store::Home {
    use std::str::FromStr;

    let home = agent_runtime::store::Home::new(
        &agent_core::config::AbsolutePath::from_str(dir.path().to_str().unwrap()).unwrap(),
    );
    std::fs::create_dir_all(home.records_dir(task)).unwrap();
    std::fs::write(
        home.questions_file(task, std::num::NonZeroU32::new(number).unwrap()),
        text,
    )
    .unwrap();
    home
}

/// The team of the findings fixture, whose lead `task-20261111-193001-k3x9` has no run that names the round and
/// answered question 1 after it opened; the member answered before the round opened.
fn state_with_a_lead_answer_after_the_opening() -> agent_core::state::State {
    let mut value: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../../agent-core/tests/fixtures/state-before-findings.json"
    ))
    .unwrap();
    let team = &mut value["teams"][0];
    team["crew"]["coordinator"]["runs"] = serde_json::json!([]);
    team["crew"]["coordinator"]["questions"] = serde_json::json!([{
        "number": 1,
        "file": "/home/dev/agents-test/tasks/task-20261111-193001-k3x9/questions-1.md",
        "asked_at": "2026-11-11T19:31:00Z",
        "state": { "status": "answered", "at": "2026-11-11T19:35:00Z", "via": "saved_file" }
    }]);
    team["crew"]["members"][0]["questions"][0]["asked_at"] = serde_json::json!("2026-11-11T19:20:00Z");
    team["crew"]["members"][0]["questions"][0]["state"]["at"] = serde_json::json!("2026-11-11T19:25:00Z");
    agent_core::state::State::from_json(&value.to_string()).unwrap()
}

#[tokio::test]
async fn a_copy_of_a_question_answered_after_the_round_opened_takes_its_acceptance() {
    let dir = tempfile::tempdir().unwrap();
    let task: agent_core::ids::TaskId = "task-20261111-193002-k3x9".parse().unwrap();
    let home = home_with_human_copy(&dir, &task, 1, "accept finding 21 as a known limitation\n");
    let state = fixture_team(None);
    let team = &state.teams()[0];
    let round = &team.rounds()[0];
    let copies = read_human_copies(&home, &answered_questions(team)).await;
    let pulls = pulls_without_github().await;
    let head = "0123456789abcdef0123456789abcdef01234567"
        .parse::<agent_core::state::CommitId>()
        .unwrap();
    let mut ledger = ledger_ending_with_a_blocker();
    let acceptances = human_acceptances(team, round, &ledger, &copies);

    let answer = fix_answer(
        &pulls,
        &mut ledger,
        "FINDING 21: ACCEPTED — questions-1: known limitation",
        1,
        Some(&head),
        Permission::Enabled,
        &acceptances,
    )
    .unwrap();

    assert!(matches!(answer, FixAnswer::Accepted(_)), "{answer:?}");
}

#[tokio::test]
async fn a_copy_of_a_question_answered_before_the_round_opened_is_not_read_and_is_corrected() {
    let dir = tempfile::tempdir().unwrap();
    let task: agent_core::ids::TaskId = "task-20261111-193002-k3x9".parse().unwrap();
    let home = home_with_human_copy(&dir, &task, 1, "accept finding 21 as a known limitation\n");
    let state = fixture_team(Some("2026-11-11T19:25:00Z"));
    let team = &state.teams()[0];
    let round = &team.rounds()[0];
    let copies = read_human_copies(&home, &answered_questions(team)).await;
    let pulls = pulls_without_github().await;
    let head = "0123456789abcdef0123456789abcdef01234567"
        .parse::<agent_core::state::CommitId>()
        .unwrap();
    let mut ledger = ledger_ending_with_a_blocker();
    let acceptances = human_acceptances(team, round, &ledger, &copies);

    let answer = fix_answer(
        &pulls,
        &mut ledger,
        "FINDING 21: ACCEPTED — questions-1: known limitation",
        1,
        Some(&head),
        Permission::Enabled,
        &acceptances,
    )
    .unwrap();

    assert!(matches!(answer, FixAnswer::Correction(_)), "{answer:?}");
}

#[tokio::test]
async fn a_copy_of_the_lead_answer_with_no_run_of_the_round_takes_its_acceptance() {
    let dir = tempfile::tempdir().unwrap();
    let lead: agent_core::ids::TaskId = "task-20261111-193001-k3x9".parse().unwrap();
    let home = home_with_human_copy(&dir, &lead, 1, "accept finding 21 as a known limitation\n");
    let state = state_with_a_lead_answer_after_the_opening();
    let team = &state.teams()[0];
    let round = &team.rounds()[0];
    let copies = read_human_copies(&home, &answered_questions(team)).await;
    let pulls = pulls_without_github().await;
    let head = "0123456789abcdef0123456789abcdef01234567"
        .parse::<agent_core::state::CommitId>()
        .unwrap();
    let mut ledger = ledger_ending_with_a_blocker();
    let acceptances = human_acceptances(team, round, &ledger, &copies);

    let answer = fix_answer(
        &pulls,
        &mut ledger,
        "FINDING 21: ACCEPTED — questions-1: known limitation",
        1,
        Some(&head),
        Permission::Enabled,
        &acceptances,
    )
    .unwrap();

    assert!(matches!(answer, FixAnswer::Accepted(_)), "{answer:?}");
}

#[tokio::test]
async fn the_owner_reads_a_regular_copy_and_names_nothing_from_a_fifo_or_a_long_copy() {
    let dir = tempfile::tempdir().unwrap();
    let home = home_with_copy(&dir);
    let task: agent_core::ids::TaskId = "task-20261111-153002-k3x9".parse().unwrap();
    let number = |value: u32| std::num::NonZeroU32::new(value).unwrap();
    let regular = home.questions_file(&task, number(8));
    std::fs::write(&regular, "accept finding 21 as a known limitation\n").unwrap();
    let fifo = home.questions_file(&task, number(9));
    rustix::fs::mkfifoat(rustix::fs::CWD, &fifo, rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR).unwrap();
    let long = home.questions_file(&task, number(10));
    let mut text = "accept finding 21 as a known limitation\n".to_owned();
    text.push_str(&"x".repeat(HUMAN_COPY_LIMIT));
    std::fs::write(&long, text).unwrap();
    let questions = [
        (task.clone(), number(8)),
        (task.clone(), number(9)),
        (task.clone(), number(10)),
    ];

    // A FIFO copy that the read waited for would keep this read from ever returning.
    let copies = tokio::time::timeout(std::time::Duration::from_secs(10), read_human_copies(&home, &questions))
        .await
        .expect("the copies are read without waiting for a writer");

    assert!(copies[1].text.is_err(), "{:?}", copies[1].text);
    assert!(copies[2].text.is_err(), "{:?}", copies[2].text);
    let mut expected = agent_core::review_response::opinion::HumanAcceptances::new();
    expected.insert(number(8), number(21));
    assert_eq!(
        names_in_copies(copies.iter(), &ledger_ending_with_a_blocker()),
        expected
    );
}
