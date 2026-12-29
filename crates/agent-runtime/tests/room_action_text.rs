//! Action summaries redact complete input before shortening a bounded room excerpt.
use agent_core::{config::Secrets, history::MaxTextBytes};
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Setup, TracingReporter};
use std::sync::Arc;

#[test]
fn action_excerpts_redact_before_truncation_and_fit_the_room() {
    let dir = tempfile::tempdir().unwrap();
    let started = History::start_with_secrets(
        HistoryDb::open(&dir.path().join("history.db"), MaxTextBytes::default()).unwrap(),
        Setup {
            capacity: DEFAULT_QUEUE,
            reporter: Arc::new(TracingReporter),
        },
        Secrets::parse("github_token = 'credential-at-the-cut'", 0o600).unwrap(),
    )
    .unwrap();
    let runtime = agent_runtime::control_tokens::RuntimeSecrets::default();
    runtime.register(&agent_core::protocol::ControlToken::new(
        "runtime-test-credential".to_owned(),
    ));
    started.history.use_runtime_secrets(runtime);
    let ordinary = started.history.bounded_room_text("alpha stop: accepted").unwrap();
    assert_eq!(ordinary.as_str(), "alpha stop: accepted");
    let masked = started
        .history
        .bounded_room_text("alpha credential-at-the-cut runtime-test-credential")
        .unwrap();
    assert_eq!(masked.as_str(), "alpha *** ***");
    // The full credential crosses the excerpt boundary; no prefix of it may leak.
    let long = format!("{}credential-at-the-cut{}", "🦀".repeat(3995), "é".repeat(20_000));
    let excerpt = started.history.bounded_room_text(&long).unwrap();
    assert!(excerpt.as_str().len() <= 16 * 1024);
    assert!(excerpt.as_str().contains("***"));
    assert!(!excerpt.as_str().contains("credential"));
    assert!(excerpt.as_str().ends_with("[truncated]"));
    started.writer.close().unwrap();
}
