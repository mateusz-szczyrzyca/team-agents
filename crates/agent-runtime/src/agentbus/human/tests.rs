use super::*;

/// A line of the log: a message from `from` to `to`, bound to the team of the tests.
fn line(id: u64, from: &str, to: &str, text: &str) -> String {
    format!(
        r#"{{"id":{id},"ts":"2026-12-01 10:00:00","from":"{from}","to":"{to}","team":"team-20261119-131420-8hbi","text":"{text}"}}"#
    )
}

/// Writes `lines` as the log of a bus directory, each followed by a line break, and returns the directory.
fn bus_with(lines: &[String]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join(LOG_FILE), lines.join("\n") + "\n").expect("write the log");
    dir
}

/// The length of the log of `dir` in bytes, which is also the cursor after all of it.
fn log_len(dir: &tempfile::TempDir) -> u64 {
    std::fs::metadata(dir.path().join(LOG_FILE)).expect("the log").len()
}

#[test]
fn two_messages_to_the_human_are_read_in_order_and_the_message_to_an_agent_is_not() {
    let dir = bus_with(&[
        line(1, "claude-1", "human", "first"),
        line(2, "claude-1", "claude-2", "for an agent"),
        line(3, "claude-2", "human", "second"),
    ]);

    let read = messages_to_human(dir.path(), 0).expect("the log reads");

    assert_eq!(
        read.messages,
        vec![
            HumanMessage {
                from: "claude-1".to_owned(),
                team: "team-20261119-131420-8hbi".to_owned(),
                text: "first".to_owned(),
                at: "2026-12-01 10:00:00".to_owned(),
            },
            HumanMessage {
                from: "claude-2".to_owned(),
                team: "team-20261119-131420-8hbi".to_owned(),
                text: "second".to_owned(),
                at: "2026-12-01 10:00:00".to_owned(),
            },
        ]
    );
    assert_eq!(read.cursor, log_len(&dir));
}

#[test]
fn a_cursor_in_the_middle_of_the_log_reads_only_the_later_messages() {
    let first = line(1, "claude-1", "human", "old");
    let dir = bus_with(&[first.clone(), line(2, "claude-1", "human", "new")]);
    let middle = u64::try_from(first.len() + 1).expect("a short line");

    let read = messages_to_human(dir.path(), middle).expect("the log reads");

    assert_eq!(read.messages.len(), 1);
    assert_eq!(read.messages[0].text, "new");
    assert_eq!(read.cursor, log_len(&dir));
}

#[test]
fn a_last_line_without_its_line_break_is_not_read_and_the_cursor_stays_before_it() {
    let complete = line(1, "claude-1", "human", "complete");
    let dir = tempfile::tempdir().expect("temp dir");
    let partial = line(2, "claude-1", "human", "partial");
    let half = partial.get(..partial.len() / 2).expect("a line to cut in half");
    std::fs::write(dir.path().join(LOG_FILE), format!("{complete}\n{half}")).expect("write the log");
    let before_half = u64::try_from(complete.len() + 1).expect("a short line");

    let read = messages_to_human(dir.path(), 0).expect("the log reads");

    assert_eq!(read.messages.len(), 1);
    assert_eq!(read.messages[0].text, "complete");
    assert_eq!(read.cursor, before_half);
}

#[test]
fn a_log_shorter_than_the_cursor_gives_no_messages_and_its_length_as_the_cursor() {
    let dir = bus_with(&[line(1, "claude-1", "human", "kept")]);
    let cursor = log_len(&dir) + 100;

    let read = messages_to_human(dir.path(), cursor).expect("the log reads");

    assert_eq!(read.messages, Vec::new());
    assert_eq!(read.cursor, log_len(&dir));
}

#[test]
fn a_line_that_is_not_a_message_is_skipped_and_the_messages_around_it_are_read() {
    let dir = bus_with(&[
        line(1, "claude-1", "human", "before"),
        "this is not JSON".to_owned(),
        line(3, "claude-1", "human", "after"),
    ]);

    let read = messages_to_human(dir.path(), 0).expect("the log reads");

    let texts: Vec<&str> = read.messages.iter().map(|message| message.text.as_str()).collect();
    assert_eq!(texts, vec!["before", "after"]);
    assert_eq!(read.cursor, log_len(&dir));
}

#[test]
fn a_bus_without_a_log_has_no_messages_and_keeps_the_cursor() {
    let dir = tempfile::tempdir().expect("temp dir");

    let read = messages_to_human(dir.path(), 7).expect("a missing log is not an error");

    assert_eq!(read.messages, Vec::new());
    assert_eq!(read.cursor, 7);
}

#[test]
fn the_end_of_the_log_is_its_length() {
    let dir = bus_with(&[
        line(1, "claude-1", "human", "first"),
        line(2, "claude-1", "claude-2", "other"),
    ]);

    assert_eq!(log_end(dir.path()).expect("the log is measured"), log_len(&dir));
}

#[test]
fn the_end_of_a_log_that_does_not_exist_is_zero() {
    let dir = tempfile::tempdir().expect("temp dir");

    assert_eq!(log_end(dir.path()).expect("a missing log is empty"), 0);
}

#[test]
fn each_message_carries_the_cursor_after_its_own_line() {
    let first = line(1, "claude-1", "human", "first");
    let second = line(2, "claude-1", "claude-2", "for an agent");
    let third = line(3, "claude-2", "human", "third");
    let dir = bus_with(&[first.clone(), second.clone(), third.clone()]);
    let after_first = u64::try_from(first.len() + 1).expect("a short line");
    let after_third = after_first + u64::try_from(second.len() + 1 + third.len() + 1).expect("short lines");

    let read = messages_to_human(dir.path(), 0).expect("the log reads");

    assert_eq!(read.ends, vec![after_first, after_third]);
}

#[test]
fn a_log_that_cannot_be_read_is_a_read_error_naming_the_log() {
    let dir = tempfile::tempdir().expect("temp dir");
    // A directory opens, and reading it fails: the log is there and cannot be read.
    std::fs::create_dir(dir.path().join(LOG_FILE)).expect("a directory in place of the log");

    let error = messages_to_human(dir.path(), 0).expect_err("a directory is not a log");

    let HumanMessagesError::Read { path, source } = error;
    assert_eq!(path, dir.path().join(LOG_FILE));
    assert_eq!(source.kind(), std::io::ErrorKind::IsADirectory);
}
