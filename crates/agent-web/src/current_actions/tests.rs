use super::*;
use std::error::Error;
use std::num::NonZeroU32;
use std::str::FromStr;

use agent_core::cli::ActivityEvent;
use agent_core::config::AbsolutePath;
use agent_core::history::AgentIdentity;
use agent_core::history::{MaxTextBytes, Record, RunEndRecord, RunWhy, Step};
use agent_core::ids::{BranchName, RunId, TaskId};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::local_time::Zone;
use agent_core::state::RunEnd;
use agent_core::state::{Crew, Member, MergeMode, Participant, TaskListText, Team};
use agent_runtime::history::{HistoryDb, Store};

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
