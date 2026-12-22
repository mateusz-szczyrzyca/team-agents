use std::num::NonZeroI32;
use std::path::Path;

use serde_json::json;

use super::*;
use crate::config::StageName;
use crate::review_findings::Report;
use crate::state::fixtures::assert_refused;
use std::num::NonZeroU32;

const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const LOG: &str = "/srv/agents/tasks/task-1/stage-1.log";
const FINISHED_AT: &str = "2026-11-19T09:30:00Z";

fn record_value(stage: &str, outcome: &str, exit_code: &serde_json::Value) -> serde_json::Value {
    json!({
        "stage": stage,
        "check": "spell",
        "commit": COMMIT,
        "outcome": outcome,
        "exit_code": exit_code,
        "log": LOG,
        "finished_at": FINISHED_AT,
    })
}

#[test]
fn stage_check_outcome_as_str_names_all_three_outcomes() {
    let cases = [
        (StageCheckOutcome::Passed, "passed"),
        (StageCheckOutcome::Failed, "failed"),
        (StageCheckOutcome::TimedOut, "timed_out"),
    ];

    for (outcome, text) in cases {
        assert_eq!(outcome.as_str(), text);
    }
}

#[test]
fn stage_check_results_report_their_outcome_and_exit_code() {
    let cases = [
        (StageCheckResult::Passed, StageCheckOutcome::Passed, Some(0)),
        (
            StageCheckResult::Failed {
                exit_code: NonZeroI32::new(3).unwrap(),
            },
            StageCheckOutcome::Failed,
            Some(3),
        ),
        (StageCheckResult::TimedOut, StageCheckOutcome::TimedOut, None),
    ];

    for (result, outcome, exit_code) in cases {
        assert_eq!(result.outcome(), outcome);
        assert_eq!(result.exit_code(), exit_code);
    }
}

#[test]
fn stage_check_records_keep_all_stages_and_outcomes_in_snake_case() {
    let cases = [
        (
            StageName::BeforePrPublished,
            "before_pr_published",
            StageCheckOutcome::Passed,
            "passed",
            json!(0),
            Some(0),
        ),
        (
            StageName::AfterPrPublished,
            "after_pr_published",
            StageCheckOutcome::Failed,
            "failed",
            json!(3),
            Some(3),
        ),
        (
            StageName::BeforePrMerged,
            "before_pr_merged",
            StageCheckOutcome::TimedOut,
            "timed_out",
            json!(null),
            None,
        ),
        (
            StageName::AfterPrMerged,
            "after_pr_merged",
            StageCheckOutcome::Passed,
            "passed",
            json!(0),
            Some(0),
        ),
    ];

    for (stage, stage_text, outcome, outcome_text, exit_code_json, exit_code) in cases {
        let value = record_value(stage_text, outcome_text, &exit_code_json);

        let record: StageCheckRecord = serde_json::from_value(value.clone()).unwrap();

        assert_eq!(record.stage, stage);
        assert_eq!(record.check.as_str(), "spell");
        assert_eq!(record.commit.as_str(), COMMIT);
        assert_eq!(record.outcome, outcome);
        assert_eq!(record.exit_code, exit_code);
        assert_eq!(record.log.as_path(), Path::new(LOG));
        assert_eq!(record.finished_at, FINISHED_AT.parse::<Timestamp>().unwrap());
        assert_eq!(serde_json::to_value(&record).unwrap(), value);
    }
}

#[test]
fn stage_check_record_rejects_unknown_fields_missing_fields_and_unknown_outcomes() {
    let valid = record_value("before_pr_published", "passed", &json!(0));

    let mut unknown_field = valid.clone();
    unknown_field["extra"] = json!(true);
    assert_refused::<StageCheckRecord>(&unknown_field);

    let mut missing_field = valid.clone();
    missing_field.as_object_mut().unwrap().remove("log");
    assert_refused::<StageCheckRecord>(&missing_field);

    let mut unknown_outcome = valid;
    unknown_outcome["outcome"] = json!("skipped");
    assert_refused::<StageCheckRecord>(&unknown_outcome);
}

#[test]
fn stage_check_record_refuses_mismatched_outcome_and_exit_code() {
    let cases = [
        ("passed", json!(3)),
        ("passed", json!(null)),
        ("failed", json!(0)),
        ("failed", json!(null)),
        ("timed_out", json!(0)),
    ];

    for (outcome, exit_code) in cases {
        let value = record_value("after_pr_merged", outcome, &exit_code);
        assert_refused::<StageCheckRecord>(&value);
    }
}

#[test]
fn stage_check_record_new_keeps_a_validated_result() {
    let record = StageCheckRecord::new(
        StageName::AfterPrMerged,
        "spell".parse().unwrap(),
        COMMIT.parse().unwrap(),
        StageCheckResult::Failed {
            exit_code: NonZeroI32::new(3).unwrap(),
        },
        LOG.parse().unwrap(),
        FINISHED_AT.parse().unwrap(),
    );

    assert_eq!(record.stage, StageName::AfterPrMerged);
    assert_eq!(record.outcome, StageCheckOutcome::Failed);
    assert_eq!(record.exit_code, Some(3));
    assert_eq!(serde_json::to_value(&record).unwrap()["outcome"], "failed");
}

/// A stage question with `state` and `applied`, as the daemon writes it, serialized to JSON.
fn question_value(state: StageQuestionState, applied: bool) -> serde_json::Value {
    let question = StageQuestion {
        number: NonZeroU32::MIN,
        tip: COMMIT.parse().unwrap(),
        pr: PrNumber::new(NonZeroU32::MIN),
        items: vec!["1.1".parse().unwrap()],
        report: Report::default(),
        state,
        applied,
    };
    serde_json::to_value(&question).unwrap()
}

#[test]
fn a_stage_question_is_applied_only_after_an_answer() {
    let cases = [
        (StageQuestionState::Waiting, false),
        (StageQuestionState::Allowed, false),
        (StageQuestionState::Allowed, true),
        (StageQuestionState::Refused, false),
        (StageQuestionState::Refused, true),
    ];

    for (state, applied) in cases {
        let value = question_value(state, applied);
        let loaded: StageQuestion = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(loaded.state, state);
        assert_eq!(loaded.applied, applied);
        assert_eq!(serde_json::to_value(&loaded).unwrap(), value);
    }
}

#[test]
fn a_waiting_stage_question_that_is_marked_applied_is_refused() {
    let value = question_value(StageQuestionState::Waiting, true);

    assert_refused::<StageQuestion>(&value);
}

#[test]
fn stage_records_of_four_stages_still_load() {
    let before = include_str!("../../../tests/fixtures/stages-before-task-stages.json");
    let records: Vec<StageCheckRecord> = serde_json::from_str(before).unwrap();

    assert_eq!(
        records.iter().map(|record| record.stage).collect::<Vec<_>>(),
        vec![
            StageName::BeforePrPublished,
            StageName::AfterPrPublished,
            StageName::BeforePrMerged,
            StageName::AfterPrMerged,
        ]
    );
    assert_eq!(
        records.iter().map(|record| record.outcome).collect::<Vec<_>>(),
        vec![
            StageCheckOutcome::Passed,
            StageCheckOutcome::Failed,
            StageCheckOutcome::Passed,
            StageCheckOutcome::TimedOut,
        ]
    );
    assert_eq!(serde_json::to_string_pretty(&records).unwrap(), before);
}
