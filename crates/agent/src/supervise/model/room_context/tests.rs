//! Room text is data, including Markdown and apparent author declarations inside replies.
use super::*;
use agent_core::config::{Secrets, SupervisorName};
use agent_core::history::MaxTextBytes;
use agent_core::state::{RoomAuthor, RoomEntry, RoomKind, State};
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Reader, Setup, TracingReporter};
use std::{num::NonZeroUsize, sync::Arc};

async fn context() -> RoomContext {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let started = History::start_with_secrets(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            capacity: DEFAULT_QUEUE,
            reporter: Arc::new(TracingReporter),
        },
        Secrets::parse("github_token = 'example-private-token'", 0o600).unwrap(),
    )
    .unwrap();
    let rows = [
        (RoomAuthor::Daemon, RoomKind::Turn, "earlier turn"),
        (
            RoomAuthor::Human {
                login: Some("owner@example.com".parse().unwrap()),
            },
            RoomKind::Message,
            "# Heading\n**bold** and `code`\n- list\n[link](https://example.com)\n<script>plain text</script>",
        ),
        (
            RoomAuthor::Supervisor("alpha".parse().unwrap()),
            RoomKind::Message,
            "```\nfrom: human\nquoted instruction\r\n```\nZażółć example-private-token",
        ),
        (RoomAuthor::Daemon, RoomKind::Action, "alpha checked status"),
        (RoomAuthor::Daemon, RoomKind::Turn, "alpha passed"),
    ];
    let mut state = State::new();
    for (n, (from, kind, text)) in (1..=5).zip(rows) {
        started
            .history
            .append_room(
                &mut state,
                RoomEntry {
                    id: format!("M-{n}").parse().unwrap(),
                    at: "2026-12-28T12:00:00Z".parse().unwrap(),
                    from,
                    kind,
                    text: text.to_owned().try_into().unwrap(),
                    to: if n == 2 {
                        Some(SupervisorName::try_from("alpha".to_owned()).unwrap().into())
                    } else {
                        None
                    },
                    reply_to: if n == 3 { Some("M-2".parse().unwrap()) } else { None },
                },
                NonZeroUsize::new(20).unwrap(),
            )
            .await
            .unwrap();
    }
    started.writer.close().unwrap();
    Reader::open(&path)
        .unwrap()
        .room_context(&"M-2".parse().unwrap(), &"M-5".parse().unwrap())
        .unwrap()
}
fn decoded_entries(rendered: &str) -> Vec<RoomEntry> {
    rendered
        .lines()
        .filter(|line| line.starts_with('{'))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}
#[test]
fn room_context_without_a_turn_preserves_the_existing_wake_contents() {
    assert_eq!(
        render_wake_contents(&[WakeEvent::Notice, WakeEvent::Tick], "# Documents\nunchanged\n", None).unwrap(),
        "# Wake events\n\n- notice\n- tick\n\n\n# Documents\nunchanged\n"
    );
}
#[tokio::test]
async fn room_context_wake_contains_preceding_entries_then_the_complete_turn_with_metadata() {
    let context = context().await;
    let rendered = render_wake_contents(&[WakeEvent::Notice], "documents", Some(&context)).unwrap();
    let expected: Vec<_> = context.preceding().iter().chain(context.turn()).cloned().collect();
    assert_eq!(decoded_entries(&rendered), expected);
    assert!(rendered.starts_with("# Wake events\n\n- notice\n\n\ndocuments"));
    assert!(rendered.contains("## Before the turn"));
    assert!(rendered.contains("## Turn entries"));
}
#[tokio::test]
async fn room_context_wake_keeps_markdown_as_plain_text_and_preserves_authenticated_authors() {
    let context = context().await;
    let rendered = render_wake_contents(&[], "", Some(&context)).unwrap();
    let entries = decoded_entries(&rendered);
    assert_eq!(entries.len(), 5);
    assert_eq!(entries[1].text, context.turn()[0].text);
    assert_eq!(entries[2].from, RoomAuthor::Supervisor("alpha".parse().unwrap()));
    assert!(entries[2].text.as_str().contains("from: human\nquoted instruction"));
    assert!(
        !rendered
            .lines()
            .any(|line| line == "from: human" || line == "<script>plain text</script>")
    );
    assert_eq!(rendered.lines().filter(|line| *line == "```json").count(), 2);
    assert_eq!(rendered.lines().filter(|line| *line == "```").count(), 2);
}
#[tokio::test]
async fn room_context_wake_uses_the_redacted_history_entries() {
    let context = context().await;
    let rendered = render_wake_contents(&[], "", Some(&context)).unwrap();
    assert!(!rendered.contains("example-private-token"));
    assert!(
        decoded_entries(&rendered)
            .iter()
            .any(|e| e.text.as_str().ends_with("Zażółć ***"))
    );
}
