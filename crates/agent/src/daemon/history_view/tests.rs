//! The budget, the zones and the not-found answer of `history_view`.

use agent_core::history::MaxTextBytes;
use agent_core::protocol::{FailureKind, HistoryView, HistoryViewRequest, ViewFormat, ViewZone};
use agent_core::state::Timestamp;
use agent_core::story::{PromptView, StepView};
use agent_runtime::history::HistoryDb;

use super::view_failure;
use super::{HistoryWork, answer, fit, zone_of};
use crate::commands::log::LogError;

/// The moment the zone tests show.
fn at() -> Timestamp {
    "2026-11-21T12:50:00Z".parse().expect("a literal time is valid")
}

#[test]
fn a_text_over_the_budget_is_refused_naming_narrower_forms() {
    let eight = b"12345678".to_vec();
    assert_eq!(fit(eight, 8).expect("eight bytes fit eight"), "12345678");

    let error = fit(b"123456789".to_vec(), 8).expect_err("nine bytes do not fit eight");

    assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
    assert!(
        error.message.contains("--round") && error.message.contains("--no-steps"),
        "the refusal names narrower forms: {error:?}"
    );
}

#[test]
fn an_invalid_argument_of_a_view_is_refused_as_invalid() {
    let error = view_failure(&LogError::ModelsRange);

    assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
}

#[test]
fn the_zones_map_to_the_printed_forms() {
    assert_eq!(
        zone_of(ViewZone::Utc).expect("utc maps").stamp(at()),
        "2026-11-21T12:50:00Z"
    );
    assert_eq!(
        zone_of(ViewZone::Offset { seconds: 3600 })
            .expect("an offset maps")
            .stamp(at()),
        "2026-11-21 13:50:00"
    );
    assert_eq!(
        zone_of(ViewZone::Unknown).expect("unknown maps").stamp(at()),
        "2026-11-21 12:50:00 UTC"
    );

    let error = zone_of(ViewZone::Offset { seconds: 999_999 }).expect_err("the offset is out of range");

    assert_eq!(error.kind, FailureKind::Invalid, "{error:?}");
}

#[tokio::test]
async fn an_unknown_round_is_not_found() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens"));
    let request = HistoryViewRequest {
        view: HistoryView::Story {
            round: Some("round-20261121-132909-zzzz".parse().expect("a literal id is valid")),
            team: None,
            format: ViewFormat::Text {
                prompts: PromptView::Preview,
                steps: StepView::Listed,
            },
        },
        zone: ViewZone::Utc,
    };

    let error = answer(&HistoryWork::shared(), Some(&path), request)
        .await
        .expect_err("the history has no such round");

    assert_eq!(error.kind, FailureKind::NotFound, "{error:?}");
}

#[tokio::test]
async fn an_unknown_team_is_not_found() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let path = dir.path().join("history.db");
    drop(HistoryDb::open(&path, MaxTextBytes::default()).expect("the history opens"));
    let request = HistoryViewRequest {
        view: HistoryView::Story {
            round: None,
            team: Some("team-20261121-132909-zzzz".parse().expect("a literal id is valid")),
            format: ViewFormat::Text {
                prompts: PromptView::Preview,
                steps: StepView::Listed,
            },
        },
        zone: ViewZone::Utc,
    };

    let error = answer(&HistoryWork::shared(), Some(&path), request)
        .await
        .expect_err("the history has no such team");

    assert_eq!(error.kind, FailureKind::NotFound, "{error:?}");
}
