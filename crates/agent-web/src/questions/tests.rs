//! The questions page and badge against the fixture state of the teams and rows built by hand.

use std::num::NonZeroU32;
use std::str::FromStr;

use agent_core::ids::{TaskId, TeamId};
use agent_core::local_time::Zone;
use agent_core::state::{State, Timestamp};

use super::{Row, badge_markup, candidates, ordered, page_markup, row, unanswered};
use crate::closed::is_closed;

/// The state of the team pages: two questions files, one answered and one open, asked on 2026-11-11.
const FIXTURE: &str = include_str!("../../tests/fixtures/state-teams.json");

/// The answered question of the fixture: task `193002`, number 1.
const ANSWERED_TASK: &str = "task-20261111-193002-k3x9";
/// The open question of the fixture: task `193011`, number 1.
const OPEN_TASK: &str = "task-20261111-193011-k3x9";

/// The fixture state, read as the daemon wrote it.
fn fixture() -> State {
    State::from_json(FIXTURE).expect("fixture is a valid state")
}

/// A moment of the fixture's clock.
fn at(text: &str) -> Timestamp {
    Timestamp::from_str(text).expect("test moment is a timestamp")
}

/// A row of a task's question number 1, asked at `asked`.
fn test_row(task: &str, asked: &str, answered: bool, text: Option<&str>) -> Row {
    Row {
        team: TeamId::try_from(String::from("team-20261110-100000-t001")).expect("test team ID is valid"),
        task: TaskId::try_from(task.to_owned()).expect("test task ID is valid"),
        number: NonZeroU32::MIN,
        asked_at: at(asked),
        answered,
        text: text.map(str::to_owned),
    }
}

/// The task and number of each row, in order.
fn order_of(rows: &[Row]) -> Vec<(String, u32)> {
    rows.iter()
        .map(|row| (row.task.to_string(), row.number.get()))
        .collect()
}

#[test]
fn the_fixture_lists_both_questions_within_the_week_after_they_were_asked() {
    let state = fixture();

    let listed = candidates(&state, Some(at("2026-11-12T00:00:00Z")));

    let tasks: Vec<&str> = listed.iter().map(|candidate| candidate.task.as_str()).collect();
    assert_eq!(tasks.len(), 2);
    assert!(tasks.contains(&ANSWERED_TASK));
    assert!(tasks.contains(&OPEN_TASK));
}

#[test]
fn a_closed_team_is_not_listed_once_its_question_is_a_week_old() {
    let state = fixture();
    let early = candidates(&state, Some(at("2026-11-12T00:00:00Z")));
    assert_eq!(early.len(), 2);

    let late = candidates(&state, Some(at("2026-12-01T00:00:00Z")));

    assert!(late.iter().all(|candidate| !is_closed(candidate.team)));
    assert_eq!(
        late.len(),
        early.iter().filter(|candidate| !is_closed(candidate.team)).count()
    );
}

#[test]
fn without_a_clock_only_the_teams_that_are_not_closed_are_listed() {
    let state = fixture();

    let listed = candidates(&state, None);

    let early = candidates(&state, Some(at("2026-11-12T00:00:00Z")));
    assert_eq!(early.len(), 2);
    assert_eq!(
        listed.len(),
        early.iter().filter(|candidate| !is_closed(candidate.team)).count()
    );
    assert!(listed.iter().all(|candidate| !is_closed(candidate.team)));
}

#[test]
fn unanswered_files_come_first_and_each_group_has_its_newest_first() {
    let mut rows = vec![
        test_row("task-20261110-100001-a001", "2026-11-10T10:00:00Z", true, None),
        test_row("task-20261110-100002-b002", "2026-11-10T09:00:00Z", false, None),
        test_row("task-20261110-100003-c003", "2026-11-10T11:00:00Z", true, None),
        test_row("task-20261110-100004-d004", "2026-11-10T12:00:00Z", false, None),
    ];

    ordered(&mut rows);

    assert_eq!(
        order_of(&rows),
        vec![
            (String::from("task-20261110-100004-d004"), 1),
            (String::from("task-20261110-100002-b002"), 1),
            (String::from("task-20261110-100003-c003"), 1),
            (String::from("task-20261110-100001-a001"), 1),
        ]
    );
}

#[test]
fn the_badge_counts_the_unanswered_files_and_shows_the_count() {
    let rows = vec![
        test_row("task-20261110-100001-a001", "2026-11-10T10:00:00Z", false, None),
        test_row("task-20261110-100002-b002", "2026-11-10T11:00:00Z", false, None),
        test_row("task-20261110-100003-c003", "2026-11-10T12:00:00Z", true, None),
    ];

    assert_eq!(unanswered(&rows), 2);
    let badge = badge_markup(&rows);
    assert!(badge.as_str().contains("id=\"questions-badge\""));
    assert!(badge.as_str().contains("data-count=\"2\""));
    assert!(badge.as_str().contains(">2</span>"));
}

#[test]
fn the_badge_is_hidden_when_no_file_is_unanswered() {
    let rows = vec![test_row(
        "task-20261110-100003-c003",
        "2026-11-10T12:00:00Z",
        true,
        None,
    )];

    let badge = badge_markup(&rows);

    assert!(badge.as_str().contains("data-count=\"0\""));
    assert!(badge.as_str().contains(" hidden"));
    assert!(badge.as_str().contains("></span>"));
}

#[test]
fn an_answered_file_is_answered_by_its_marker_not_by_the_state() {
    let state = fixture();
    let listed = candidates(&state, Some(at("2026-11-12T00:00:00Z")));
    let open = listed
        .iter()
        .find(|candidate| candidate.task.as_str() == OPEN_TASK)
        .copied()
        .expect("the open question is listed");

    let marked = row(open, Some("# Questions\n\n## 1. Split?\n\n**ANSWERED**\n"));
    let unmarked = row(open, Some("# Questions\n\n## 1. Split?\n"));
    let unreadable = row(open, None);

    assert!(marked.answered);
    assert!(!unmarked.answered);
    assert!(!unreadable.answered);
    assert!(unreadable.text.is_none());
}

#[test]
fn an_unreadable_file_takes_its_answer_state_from_the_state() {
    let state = fixture();
    let listed = candidates(&state, Some(at("2026-11-12T00:00:00Z")));
    let answered = listed
        .iter()
        .find(|candidate| candidate.task.as_str() == ANSWERED_TASK)
        .copied()
        .expect("the answered question is listed");

    assert!(row(answered, None).answered);
}

#[test]
fn the_page_opens_only_the_unanswered_files() {
    let rows = vec![
        test_row(
            "task-20261110-100001-a001",
            "2026-11-10T10:00:00Z",
            false,
            Some("open text"),
        ),
        test_row(
            "task-20261110-100002-b002",
            "2026-11-10T11:00:00Z",
            true,
            Some("done text"),
        ),
    ];

    let page = page_markup(&rows, Zone::Utc, None);

    assert_eq!(page.as_str().matches("<details open>").count(), 1);
    assert_eq!(page.as_str().matches("<details>").count(), 1);
    assert!(page.as_str().contains("<pre>open text</pre>"));
}

#[test]
fn the_text_of_a_file_is_escaped_on_the_page() {
    let rows = vec![test_row(
        "task-20261110-100001-a001",
        "2026-11-10T10:00:00Z",
        false,
        Some("<script>alert(\"x\")</script> & more"),
    )];

    let page = page_markup(&rows, Zone::Utc, None);

    assert!(!page.as_str().contains("<script>alert"));
    assert!(
        page.as_str()
            .contains("&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt; &amp; more")
    );
}

#[test]
fn an_unreadable_file_says_so_on_the_page() {
    let rows = vec![test_row(
        "task-20261110-100001-a001",
        "2026-11-10T10:00:00Z",
        false,
        None,
    )];

    let page = page_markup(&rows, Zone::Utc, None);

    assert!(page.as_str().contains("cannot be read"));
}

#[test]
fn a_file_the_parser_refuses_takes_the_answer_state_from_the_state() {
    let state = fixture();
    let listed = candidates(&state, Some(at("2026-11-12T00:00:00Z")));
    let open = listed
        .iter()
        .find(|candidate| candidate.task.as_str() == OPEN_TASK)
        .copied()
        .expect("the open question is listed");
    let too_large = format!(
        "{}\n**ANSWERED**\n",
        "x".repeat(agent_core::questions::MAX_QUESTIONS_BYTES + 1)
    );

    assert!(!row(open, Some(&too_large)).answered);
}

#[tokio::test]
async fn load_reads_the_files_the_state_names_and_puts_the_unanswered_first() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = tempfile::tempdir()?;
    let state_text = FIXTURE.replace("/home/dev/agents-test", &directory.path().display().to_string());
    let state = State::from_json(&state_text)?;
    let answered_dir = directory.path().join("tasks").join(ANSWERED_TASK);
    let open_dir = directory.path().join("tasks").join(OPEN_TASK);
    std::fs::create_dir_all(&answered_dir)?;
    std::fs::create_dir_all(&open_dir)?;
    std::fs::write(
        answered_dir.join("questions-1.md"),
        "# Questions\n\n## 1. Split?\n\n**ANSWERED**\n",
    )?;
    std::fs::write(open_dir.join("questions-1.md"), "# Questions\n\n## 1. Split?\n")?;

    let rows = super::load(&state, Some(at("2026-11-12T00:00:00Z"))).await;

    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].task.as_str(), OPEN_TASK);
    assert!(!rows[0].answered);
    assert_eq!(rows[1].task.as_str(), ANSWERED_TASK);
    assert!(rows[1].answered);
    assert!(
        rows[0]
            .text
            .as_deref()
            .is_some_and(|text| text.contains("## 1. Split?"))
    );
    Ok(())
}

/// A state with one closed solo team: its lead said `DONE`, and it asked a question on each of the two given days.
fn closed_team_asked_on(recent: &str, old: &str) -> State {
    let json = format!(
        r#"{{"schema_version": 12, "teams": [{{
            "id": "team-20261101-100000-c1d2", "repo": "toy-repo", "created_at": "2026-11-01T10:00:00Z",
            "merge": "autopilot", "task_list": "Tidy the notes directory.\n", "items": [], "rounds": [],
            "crew": {{"kind": "solo", "member": {{
                "task": "task-20261101-100001-k3x9", "agent": {{"tier": "normal", "name": "codex-1"}},
                "status": "done",
                "runs": [{{"id": "run-20261101-100001-r7q2", "started_at": "2026-11-01T10:00:05Z", "rounds": [],
                    "state": {{"status": "ended", "at": "2026-11-20T11:00:00Z",
                        "end": {{"kind": "reported", "outcome": "DONE"}}}}}}],
                "questions": [
                    {{"number": 1, "file": "/tmp/questions-1.md", "asked_at": "{old}",
                        "state": {{"status": "answered", "at": "{old}", "via": "saved_file"}}}},
                    {{"number": 2, "file": "/tmp/questions-2.md", "asked_at": "{recent}", "state": {{"status": "open"}}}}
                ]}}}},
            "reviewers": []}}]}}"#
    );
    State::from_json(&json).expect("the closed team is a valid state")
}

#[test]
fn a_closed_team_lists_only_the_questions_of_the_last_week() {
    let state = closed_team_asked_on("2026-11-20T10:00:00Z", "2026-11-05T10:00:00Z");
    assert!(
        state.teams().iter().all(is_closed),
        "the fixture's only team must be closed"
    );

    let listed = candidates(&state, Some(at("2026-11-22T00:00:00Z")));

    let numbers: Vec<u32> = listed
        .iter()
        .map(|candidate| candidate.question.number().get())
        .collect();
    assert_eq!(numbers, vec![2]);
}

#[test]
fn a_question_of_a_closed_team_asked_exactly_a_week_ago_is_still_listed() {
    let state = closed_team_asked_on("2026-11-15T00:00:00Z", "2026-11-05T10:00:00Z");

    let listed = candidates(&state, Some(at("2026-11-22T00:00:00Z")));

    let numbers: Vec<u32> = listed
        .iter()
        .map(|candidate| candidate.question.number().get())
        .collect();
    assert_eq!(numbers, vec![2]);
}
