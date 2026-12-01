//! Unit tests of the daemon log view: order, filters, paging, the query string, escaping and the live refresh.

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use agent_core::log::{LogEntry, LogEntryParts, LogEvent};

use super::{MinLevel, PAGE_SIZE, View, block, page_of, select};
use crate::clock::machine_zone;

/// A stored record with `id`, the event `event` and the message `message`, at a fixed time.
fn entry(id: i64, event: LogEvent, message: &str) -> LogEntry {
    let at = "2026-12-01T10:00:00Z".parse().expect("a literal time is valid");
    LogEntry::try_new(LogEntryParts {
        id,
        first_at: at,
        at,
        level: event.level(),
        module: "agent::daemon".to_owned(),
        event,
        team: None,
        rounds: Vec::new(),
        task: None,
        run: None,
        message: message.to_owned(),
        fields: BTreeMap::new(),
        count: NonZeroU64::MIN,
        cut: String::new(),
    })
    .expect("a literal entry is valid")
}

/// The view of the query string `query`.
fn view(query: &str) -> View {
    View::from_query(Some(query))
}

/// The IDs of `entries`, in their order.
fn ids(entries: &[&LogEntry]) -> Vec<i64> {
    entries.iter().map(|entry| entry.id()).collect()
}

/// One record of each level, IDs 1 (debug) to 4 (error).
fn one_of_each_level() -> Vec<LogEntry> {
    vec![
        entry(1, LogEvent::DecisionTaken, "debug record"),
        entry(2, LogEvent::RunStarted, "info record"),
        entry(3, LogEvent::RunHung, "warn record"),
        entry(4, LogEvent::StateSaveFailed, "error record"),
    ]
}

#[test]
fn select_lists_the_newest_record_first() {
    let entries = vec![
        entry(1, LogEvent::RunStarted, "first"),
        entry(2, LogEvent::RunStarted, "second"),
        entry(3, LogEvent::RunStarted, "third"),
    ];

    assert_eq!(ids(&select(&entries, &view(""))), vec![3, 2, 1]);
}

#[test]
fn level_filter_keeps_the_records_of_the_level_and_up() {
    let entries = one_of_each_level();

    assert_eq!(ids(&select(&entries, &view("level=all"))), vec![4, 3, 2, 1]);
    assert_eq!(ids(&select(&entries, &view("level=info"))), vec![4, 3, 2]);
    assert_eq!(ids(&select(&entries, &view("level=warn"))), vec![4, 3]);
    assert_eq!(ids(&select(&entries, &view(""))), vec![4, 3, 2, 1]);
}

#[test]
fn text_filter_matches_message_and_event_name_ignoring_case() {
    let entries = vec![
        entry(1, LogEvent::RunStarted, "Round Opened for the team"),
        entry(2, LogEvent::RunHung, "watchdog stopped the run"),
        entry(3, LogEvent::RunStarted, "nothing to see"),
    ];

    assert_eq!(ids(&select(&entries, &view("q=ROUND"))), vec![1]);
    assert_eq!(ids(&select(&entries, &view("q=run_hung"))), vec![2]);
    assert_eq!(ids(&select(&entries, &view("q=absent"))), Vec::<i64>::new());
}

#[test]
fn paging_gives_200_records_a_page_newest_first() {
    let entries: Vec<LogEntry> = (1..=450).map(|id| entry(id, LogEvent::RunStarted, "record")).collect();
    let matching = select(&entries, &view(""));

    let first = page_of(&matching, 1);
    assert_eq!(first.len(), PAGE_SIZE);
    assert_eq!(first.first().map(|entry| entry.id()), Some(450));
    assert_eq!(first.last().map(|entry| entry.id()), Some(251));
    assert_eq!(page_of(&matching, 2).len(), PAGE_SIZE);
    assert_eq!(page_of(&matching, 2).last().map(|entry| entry.id()), Some(51));
    assert_eq!(ids(&page_of(&matching, 3)), (1..=50).rev().collect::<Vec<i64>>());
    assert_eq!(ids(&page_of(&matching, 4)), Vec::<i64>::new());
}

#[test]
fn query_reads_the_defaults_and_plus_as_a_space() {
    assert_eq!(
        view("level=bogus&q=a+b&page=2"),
        View {
            level: MinLevel::All,
            text: "a b".to_owned(),
            page: 2,
        }
    );
    assert_eq!(View::from_query(None).page, 1);
    assert_eq!(view("page=0").page, 1);
}

#[test]
fn query_round_trips_the_filters_and_the_page() {
    let original = View {
        level: MinLevel::Warn,
        text: "a b&c=d %é".to_owned(),
        page: 3,
    };
    let query = original.query(3);

    assert_eq!(View::from_query(Some(&query)), original);
}

#[test]
fn block_escapes_the_message_text() {
    let entries = vec![entry(1, LogEvent::RunStarted, "<script>alert(1)</script>")];

    let html = block(&entries, &view(""), machine_zone(), None);

    assert!(html.as_str().contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(!html.as_str().contains("<script>"));
}

#[test]
fn block_marks_each_row_with_its_level_colour() {
    let html = block(&one_of_each_level(), &view(""), machine_zone(), None);

    assert!(
        html.as_str()
            .contains("data-log=\"3\" data-level=\"warn\" class=\"level level-warn\"")
    );
    assert!(
        html.as_str()
            .contains("data-log=\"4\" data-level=\"error\" class=\"level level-error\"")
    );
    assert!(
        html.as_str()
            .contains("data-log=\"2\" data-level=\"info\" class=\"level level-info\"")
    );
    assert!(
        html.as_str()
            .contains("data-log=\"1\" data-level=\"debug\" class=\"level level-debug\"")
    );
}

#[test]
fn block_refreshes_on_ticks_only_when_it_shows_the_newest_page() {
    let entries: Vec<LogEntry> = (1..=250).map(|id| entry(id, LogEvent::RunStarted, "record")).collect();

    let first = block(&entries, &view("page=1"), machine_zone(), None);
    let second = block(&entries, &view("page=2"), machine_zone(), None);

    assert!(first.as_str().contains("hx-trigger=\"sse:tick\""));
    assert!(first.as_str().contains("hx-get=\"/fragment/daemon-logs?"));
    assert!(!second.as_str().contains("hx-trigger"));
}
