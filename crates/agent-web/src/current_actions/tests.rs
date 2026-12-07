use super::*;
use std::error::Error;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::str::FromStr;

use agent_core::cli::ActivityEvent;
use agent_core::config::AbsolutePath;
use agent_core::history::AgentIdentity;
use agent_core::history::{MaxTextBytes, Record, RunEndRecord, RunWhy, Step};
use agent_core::ids::{AgentName, BranchName, RunId, TaskId};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::local_time::Zone;
use agent_core::state::RunEnd;
use agent_core::state::{Crew, Member, MergeMode, Participant, TaskListText, Team};
use agent_core::status::TaskStatus;
use agent_runtime::history::{HistoryDb, Store, ValueProblem};

const TEAM: &str = "team-20261111-193000-a1b2";

/// A run of the team that started at `at`, for a task of its own.
fn start(run: &str, at: &str) -> Result<RunStart, Box<dyn Error>> {
    Ok(RunStart {
        run: RunId::from_str(run)?,
        team: TeamId::from_str(TEAM)?,
        task: TaskId::from_str("task-20261111-193000-c3d4")?,
        at: at.parse()?,
        agent: AgentIdentity {
            name: "claude-1".to_owned(),
            tier: Tier::Normal,
            cli: CliKind::Claude,
            model: None,
        },
        role: Role::Coordinator,
        rounds: vec![agent_core::ids::RoundId::from_str("round-20261111-193000-e5f6")?],
        why: RunWhy::FirstRun,
        prompt: String::new(),
        worktree: AbsolutePath::from_str("/work/a")?,
        branch: BranchName::from_str("agents/claude-1/task")?,
        session: None,
    })
}

/// A step of `run` at `at`, numbered `number` from one.
fn step(run: &str, number: u32, at: &str, event: ActivityEvent) -> Result<Record, Box<dyn Error>> {
    Ok(Record::Step(Box::new(Step {
        run: RunId::from_str(run)?,
        number: NonZeroU32::new(number).ok_or("a step is numbered from one")?,
        at: at.parse()?,
        event,
    })))
}

/// The history of a home with the runs of the team: `ended` finished, `running` still going.
fn history(dir: &Path, records: &[Record]) -> Result<(), Box<dyn Error>> {
    let mut db = HistoryDb::open(&dir.join("history.db"), MaxTextBytes::default())?;
    db.write(records)?;
    Ok(())
}

fn team() -> Result<TeamId, Box<dyn Error>> {
    Ok(TeamId::from_str(TEAM)?)
}

#[test]
fn only_the_running_run_has_a_row() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let ended = "run-20261111-193000-0001";
    let running = "run-20261111-193000-0002";
    history(
        dir.path(),
        &[
            Record::Run(Box::new(start(ended, "2026-11-11T19:30:00Z")?)),
            Record::RunEnd(Box::new(RunEndRecord {
                run: RunId::from_str(ended)?,
                at: "2026-11-11T19:31:00Z".parse()?,
                end: RunEnd::TurnLimit,
                final_message: None,
            })),
            Record::Run(Box::new(start(running, "2026-11-11T19:32:00Z")?)),
        ],
    )?;
    let rows = read_rows(&dir.path().join("history.db"), &[team()?])?;
    let ids: Vec<&RunId> = rows.iter().map(|row| &row.start.run).collect();
    assert_eq!(ids, vec![&RunId::from_str(running)?]);
    Ok(())
}

#[test]
fn the_last_action_is_the_newest_tool_call_not_the_first() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let run = "run-20261111-193000-0003";
    history(
        dir.path(),
        &[
            Record::Run(Box::new(start(run, "2026-11-11T19:30:00Z")?)),
            step(
                run,
                1,
                "2026-11-11T19:30:10Z",
                ActivityEvent::Command("first".to_owned()),
            )?,
            step(
                run,
                2,
                "2026-11-11T19:30:20Z",
                ActivityEvent::Command("second".to_owned()),
            )?,
        ],
    )?;
    let rows = read_rows(&dir.path().join("history.db"), &[team()?])?;
    let last = rows
        .first()
        .and_then(|row| row.last.as_ref())
        .map(|last| last.text.as_str());
    assert_eq!(last, Some("command: second"));
    Ok(())
}

#[test]
fn a_long_command_is_cut_to_120_characters() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let run = "run-20261111-193000-0004";
    let long = "x".repeat(200);
    history(
        dir.path(),
        &[
            Record::Run(Box::new(start(run, "2026-11-11T19:30:00Z")?)),
            step(run, 1, "2026-11-11T19:30:10Z", ActivityEvent::Command(long))?,
        ],
    )?;
    let rows = read_rows(&dir.path().join("history.db"), &[team()?])?;
    let last = rows
        .first()
        .and_then(|row| row.last.as_ref())
        .map(|last| last.text.clone());
    assert_eq!(last, Some(format!("command: {}…", "x".repeat(120))));
    Ok(())
}

#[test]
fn a_run_with_no_tool_call_yet_shows_starting() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let run = "run-20261111-193000-0005";
    history(
        dir.path(),
        &[Record::Run(Box::new(start(run, "2026-11-11T19:30:00Z")?))],
    )?;
    let rows = read_rows(&dir.path().join("history.db"), &[team()?])?;
    let page = render(&rows, Zone::Utc, None);
    assert!(rows.first().is_some_and(|row| row.last.is_none()));
    assert!(page.as_str().contains("data-last>starting</span>"));
    Ok(())
}

#[test]
fn the_rows_are_sorted_newest_first() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let older = "run-20261111-193000-0006";
    let newer = "run-20261111-193000-0007";
    history(
        dir.path(),
        &[
            Record::Run(Box::new(start(older, "2026-11-11T19:30:00Z")?)),
            Record::Run(Box::new(start(newer, "2026-11-11T19:40:00Z")?)),
        ],
    )?;
    let rows = read_rows(&dir.path().join("history.db"), &[team()?])?;
    let page = render(&rows, Zone::Utc, None);
    let newer_at = page.as_str().find(&format!("data-run=\"{newer}\""));
    let older_at = page.as_str().find(&format!("data-run=\"{older}\""));
    assert!(matches!((newer_at, older_at), (Some(new), Some(old)) if new < old));
    Ok(())
}

/// A team of one open item, so that the block reads the history of its runs.
fn open_team() -> Result<Team, Box<dyn Error>> {
    let member = Member::new(
        TaskId::from_str("task-20261111-193000-c3d4")?,
        Participant::Normal("claude-1".parse()?),
    );
    let list = TaskListText::new("Short desc: Work\n\nWork.\n\n1. Work\n[ ] 1.1 Finish\n".to_owned())?;
    Ok(Team::new(
        team()?,
        "example".parse()?,
        "2026-11-11T19:00:00Z".parse()?,
        MergeMode::NoMerge,
        list,
        Crew::solo(member)?,
    ))
}

#[tokio::test]
async fn an_unreadable_history_closes_the_list_and_shows_the_line() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let root = dir
        .path()
        .to_str()
        .ok_or("non-UTF-8 temp path")?
        .parse::<AbsolutePath>()?;
    let home = Home::new(&root);
    std::fs::write(home.history_file(), "this is not a SQLite database")?;
    let mut state = State::new();
    state.insert_team(open_team()?)?;
    let html = block(&home, &state).await.into_string();
    let line = html.find("</ul><p>history unavailable</p>");
    assert!(line.is_some(), "the list is closed before the line: {html}");
    assert_eq!(html.matches("<ul>").count(), 1);
    assert_eq!(html.matches("</ul>").count(), 1);
    assert!(html.contains("<p data-reason>"));
    assert!(html.ends_with("</section>"));
    Ok(())
}

/// The id of a team that is over: its one item is done and its one member is done.
const CLOSED_TEAM: &str = "team-20261111-193000-c105";

/// A closed team, which the block must not show.
fn closed_team() -> Result<Team, Box<dyn Error>> {
    let mut member = Member::new(
        TaskId::from_str("task-20261111-193000-c4d4")?,
        Participant::Normal("claude-2".parse()?),
    );
    member.transition(TaskStatus::Running)?;
    member.transition(TaskStatus::Done)?;
    let list = TaskListText::new("Short desc: Over\n\nDone.\n\n1. Work\n[x] 1.1 Finish\n".to_owned())?;
    Ok(Team::new(
        TeamId::from_str(CLOSED_TEAM)?,
        "example".parse()?,
        "2026-11-11T18:00:00Z".parse()?,
        MergeMode::NoMerge,
        list,
        Crew::solo(member)?,
    ))
}

#[test]
fn an_error_right_after_the_last_call_is_its_result_cut_to_120_characters() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let run = "run-20261111-193000-000a";
    history(
        dir.path(),
        &[
            Record::Run(Box::new(start(run, "2026-11-11T19:30:00Z")?)),
            step(
                run,
                1,
                "2026-11-11T19:30:10Z",
                ActivityEvent::Command("cargo test".to_owned()),
            )?,
            step(run, 2, "2026-11-11T19:30:20Z", ActivityEvent::Error("e".repeat(200)))?,
        ],
    )?;
    let rows = read_rows(&dir.path().join("history.db"), &[team()?])?;
    let result = rows
        .first()
        .and_then(|row| row.last.as_ref())
        .map(|last| last.result.clone());
    assert_eq!(result, Some(format!("error: {}…", "e".repeat(120))));
    Ok(())
}

#[test]
fn a_step_after_the_last_call_that_is_not_an_error_is_no_error() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let run = "run-20261111-193000-000c";
    history(
        dir.path(),
        &[
            Record::Run(Box::new(start(run, "2026-11-11T19:30:00Z")?)),
            step(
                run,
                1,
                "2026-11-11T19:30:10Z",
                ActivityEvent::Command("cargo test".to_owned()),
            )?,
            step(run, 2, "2026-11-11T19:30:20Z", ActivityEvent::Text("done".to_owned()))?,
        ],
    )?;
    let rows = read_rows(&dir.path().join("history.db"), &[team()?])?;
    let result = rows
        .first()
        .and_then(|row| row.last.as_ref())
        .map(|last| last.result.clone());
    assert_eq!(result, Some("no error".to_owned()));
    Ok(())
}

#[test]
fn a_last_call_with_nothing_after_it_is_pending() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let run = "run-20261111-193000-000d";
    history(
        dir.path(),
        &[
            Record::Run(Box::new(start(run, "2026-11-11T19:30:00Z")?)),
            step(
                run,
                1,
                "2026-11-11T19:30:10Z",
                ActivityEvent::Command("cargo test".to_owned()),
            )?,
        ],
    )?;
    let rows = read_rows(&dir.path().join("history.db"), &[team()?])?;
    let result = rows
        .first()
        .and_then(|row| row.last.as_ref())
        .map(|last| last.result.clone());
    assert_eq!(result, Some("pending".to_owned()));
    Ok(())
}

#[test]
fn a_row_links_its_team_round_agent_and_task_and_shows_role_and_item() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let run = "run-20261111-193000-000b";
    history(
        dir.path(),
        &[
            Record::Run(Box::new(start(run, "2026-11-11T19:30:00Z")?)),
            step(run, 1, "2026-11-11T19:30:10Z", ActivityEvent::Command("ls".to_owned()))?,
        ],
    )?;
    let mut rows = read_rows(&dir.path().join("history.db"), &[team()?])?;
    for row in &mut rows {
        row.item = Some("1.1".to_owned());
    }
    let page = render(&rows, Zone::Utc, None);
    let html = page.as_str();
    assert!(html.contains("<a href=\"/team/team-20261111-193000-a1b2\">team-20261111-193000-a1b2</a>"));
    assert!(html.contains("<a href=\"/round/round-20261111-193000-e5f6\">round-20261111-193000-e5f6</a>"));
    assert!(html.contains(", item 1.1, <a href=\"/model/claude-1\">claude-1</a>, coordinator, "));
    let at: Timestamp = "2026-11-11T19:30:10Z".parse()?;
    let time = Zone::Utc.stamp(at);
    assert!(html.contains(&format!(
        "<a href=\"/task/task-20261111-193000-c3d4#actions\">{time}</a>"
    )));
    assert!(html.contains(
        "<span data-last>command: <code class=\"command\">ls</code></span>, <span data-result>pending</span>"
    ));
    Ok(())
}

#[test]
fn the_rows_follow_the_time_of_their_last_call() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let older = "run-20261111-193000-000e";
    let newer = "run-20261111-193000-000f";
    history(
        dir.path(),
        &[
            Record::Run(Box::new(start(older, "2026-11-11T19:30:00Z")?)),
            step(
                older,
                1,
                "2026-11-11T19:50:00Z",
                ActivityEvent::Command("late".to_owned()),
            )?,
            Record::Run(Box::new(start(newer, "2026-11-11T19:40:00Z")?)),
        ],
    )?;
    let rows = read_rows(&dir.path().join("history.db"), &[team()?])?;
    let page = render(&rows, Zone::Utc, None);
    let older_at = page.as_str().find(&format!("data-run=\"{older}\""));
    let newer_at = page.as_str().find(&format!("data-run=\"{newer}\""));
    assert!(matches!((older_at, newer_at), (Some(old), Some(new)) if old < new));
    Ok(())
}

#[tokio::test]
async fn a_closed_team_has_no_rows() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let root = dir
        .path()
        .to_str()
        .ok_or("non-UTF-8 temp path")?
        .parse::<AbsolutePath>()?;
    let home = Home::new(&root);
    let open_run = "run-20261111-193000-0010";
    let closed_run = "run-20261111-193000-0011";
    let mut closed = start(closed_run, "2026-11-11T19:30:00Z")?;
    closed.team = TeamId::from_str(CLOSED_TEAM)?;
    // The round of the helper belongs to the other team, which the history does not accept.
    closed.rounds.clear();
    history(
        dir.path(),
        &[
            Record::Run(Box::new(start(open_run, "2026-11-11T19:30:00Z")?)),
            Record::Run(Box::new(closed)),
        ],
    )?;
    let mut state = State::new();
    state.insert_team(open_team()?)?;
    state.insert_team(closed_team()?)?;
    let html = block(&home, &state).await.into_string();
    assert!(html.contains(&format!("data-run=\"{open_run}\"")));
    assert!(!html.contains(&format!("data-run=\"{closed_run}\"")));
    Ok(())
}

/// The reason of a history that holds no run yet names no path.
#[test]
fn a_history_with_no_run_yet_gives_a_reason_without_its_path() {
    let error = ReadError::Empty {
        path: PathBuf::from("/srv/agents/history.db"),
    };
    assert_eq!(read_reason(&error), "the history file holds no run yet");
}

/// The reason of a history written by a newer build names no path.
#[test]
fn a_history_of_a_newer_version_gives_a_reason_without_its_path() {
    let error = ReadError::Newer {
        path: PathBuf::from("/srv/agents/history.db"),
        found: 9,
        supported: 4,
    };
    assert_eq!(read_reason(&error), "the history file was written by a newer version");
}

/// The reason of a stored value that is not valid names the table and column, not the value's file.
#[test]
fn a_stored_value_that_is_not_valid_gives_a_reason_without_its_path() -> Result<(), Box<dyn Error>> {
    let Err(source) = "".parse::<AgentName>() else {
        return Err("the empty name was accepted".into());
    };
    let error = ReadError::Value {
        table: "runs",
        column: "agent",
        key: String::from("run-1"),
        source: ValueProblem::from(source),
    };
    assert_eq!(read_reason(&error), "a stored value of the history file is not valid");
    Ok(())
}

#[test]
fn a_command_step_shows_code_with_class_command() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let run = "run-20261111-193000-0012";
    history(
        dir.path(),
        &[
            Record::Run(Box::new(start(run, "2026-11-11T19:30:00Z")?)),
            step(
                run,
                1,
                "2026-11-11T19:30:10Z",
                ActivityEvent::Command("ls -la <x>".to_owned()),
            )?,
        ],
    )?;
    let rows = read_rows(&dir.path().join("history.db"), &[team()?])?;
    let page = render(&rows, Zone::Utc, None);
    assert!(
        page.as_str()
            .contains("<span data-last>command: <code class=\"command\">ls -la &lt;x&gt;</code></span>"),
        "{}",
        page.as_str()
    );
    Ok(())
}

#[test]
fn a_file_edit_step_has_no_command_class() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let run = "run-20261111-193000-0013";
    history(
        dir.path(),
        &[
            Record::Run(Box::new(start(run, "2026-11-11T19:30:00Z")?)),
            step(
                run,
                1,
                "2026-11-11T19:30:10Z",
                ActivityEvent::FileEdit {
                    path: "src/main.rs".to_owned(),
                },
            )?,
        ],
    )?;
    let rows = read_rows(&dir.path().join("history.db"), &[team()?])?;
    let page = render(&rows, Zone::Utc, None);
    assert!(!page.as_str().contains("class=\"command\""), "{}", page.as_str());
    Ok(())
}

/// A history that cannot be opened shows the line and its reason, and the page does not name the file.
#[tokio::test]
async fn an_unreadable_history_shows_its_reason_without_the_path_of_the_file() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let root = dir
        .path()
        .to_str()
        .ok_or("non-UTF-8 temp path")?
        .parse::<AbsolutePath>()?;
    let home = Home::new(&root);
    std::fs::create_dir(home.history_file())?;
    let mut state = State::new();
    state.insert_team(open_team()?)?;
    let html = block(&home, &state).await.into_string();
    let path = home.history_file().display().to_string();
    assert!(!html.contains(&path), "the page names the history file: {html}");
    assert!(
        html.contains("<p data-reason>the history file cannot be opened</p>"),
        "the line has another reason: {html}"
    );
    Ok(())
}

#[test]
fn a_result_right_after_the_last_call_tells_whether_the_call_failed() -> Result<(), Box<dyn Error>> {
    use agent_core::cli::{CallOutcome, CallResult};

    let cases = [
        (CallOutcome::Ok, None, "no error"),
        (CallOutcome::Failed, Some("denied"), "error: denied"),
        (CallOutcome::Failed, None, "error: failed"),
    ];
    for (outcome, failure, expected) in cases {
        let dir = tempfile::tempdir()?;
        let run = "run-20261111-193000-000c";
        let ended = ActivityEvent::Ended {
            call: NonZeroU32::MIN,
            label: "tool call: Read /w/a.rs".to_owned(),
            result: CallResult {
                outcome,
                exit_code: None,
                duration: None,
                failure: failure.map(str::to_owned),
            },
        };
        history(
            dir.path(),
            &[
                Record::Run(Box::new(start(run, "2026-11-11T19:30:00Z")?)),
                step(
                    run,
                    1,
                    "2026-11-11T19:30:10Z",
                    ActivityEvent::ToolCall {
                        name: "Read".to_owned(),
                        summary: "/w/a.rs".to_owned(),
                    },
                )?,
                step(run, 2, "2026-11-11T19:30:20Z", ended)?,
            ],
        )?;

        let rows = read_rows(&dir.path().join("history.db"), &[team()?])?;

        let result = rows
            .first()
            .and_then(|row| row.last.as_ref())
            .map(|last| last.result.clone());
        assert_eq!(result, Some(expected.to_owned()));
    }
    Ok(())
}
