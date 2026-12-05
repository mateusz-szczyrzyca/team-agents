use super::*;
use std::error::Error;
use std::num::NonZeroU32;
use std::str::FromStr;

use agent_core::config::{AbsolutePath, ModelName};
use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunEndRecord, RunWhy, Step};
use agent_core::ids::{BranchName, RunId, TaskId};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::state::RunEnd;
use agent_runtime::history::{HistoryDb, Store};

const TEAM: &str = "team-20261111-193000-a1b2";
const TASK: &str = "task-20261111-193000-c3d4";
const RUN: &str = "run-20261111-193000-0001";

/// A run of the team by `agent` on `model` (`None`: the CLI's default) that started at `at`.
fn start(run: &str, agent: &str, model: Option<&str>, at: &str) -> Result<RunStart, Box<dyn Error>> {
    Ok(RunStart {
        run: RunId::from_str(run)?,
        team: TeamId::from_str(TEAM)?,
        task: TaskId::from_str(TASK)?,
        at: at.parse()?,
        agent: AgentIdentity {
            name: agent.to_owned(),
            tier: Tier::Normal,
            cli: CliKind::Codex,
            model: model.map(ModelName::from_str).transpose()?,
        },
        role: Role::Member,
        rounds: vec![agent_core::ids::RoundId::from_str("round-20261111-193000-e5f6")?],
        why: RunWhy::FirstRun,
        prompt: String::new(),
        worktree: AbsolutePath::from_str("/work/a")?,
        branch: BranchName::from_str("agents/codex-1/task")?,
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

/// The rows read from a history holding `records`.
fn rows_of(records: &[Record]) -> Result<Vec<RunningRow>, Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("history.db");
    let mut db = HistoryDb::open(&path, MaxTextBytes::default())?;
    db.write(records)?;
    Ok(read_rows(&path, &[TeamId::from_str(TEAM)?])?)
}

/// The section of `rows`, times in UTC, with no clock.
fn html_of(rows: &[RunningRow]) -> String {
    render(rows, Zone::Utc, None).into_string()
}

#[test]
fn a_running_run_shows_its_agent_model_task_and_whole_command() -> Result<(), Box<dyn Error>> {
    let long = format!("cargo test -p agent-core {}\nsecond line of it", "x".repeat(200));
    let rows = rows_of(&[
        Record::Run(Box::new(start(
            RUN,
            "codex-1",
            Some("gpt-6.1-sol"),
            "2026-11-11T19:30:00Z",
        )?)),
        step(RUN, 1, "2026-11-11T19:31:00Z", ActivityEvent::Command(long.clone()))?,
    ])?;
    let html = html_of(&rows);
    assert!(html.contains("<a href=\"/model/codex-1\">codex-1</a>"), "{html}");
    assert!(html.contains("<span data-model>gpt-6.1-sol</span>"), "{html}");
    assert!(html.contains(&format!("<a href=\"/task/{TASK}\">{TASK}</a>")), "{html}");
    assert!(
        html.contains(&format!("<code class=\"command\">{long}</code>")),
        "{html}"
    );
    assert!(!html.contains('…'), "{html}");
    Ok(())
}

#[test]
fn the_newest_tool_call_is_shown_not_an_older_one() -> Result<(), Box<dyn Error>> {
    let rows = rows_of(&[
        Record::Run(Box::new(start(RUN, "codex-1", None, "2026-11-11T19:30:00Z")?)),
        step(
            RUN,
            1,
            "2026-11-11T19:31:00Z",
            ActivityEvent::Command("git status".to_owned()),
        )?,
        step(
            RUN,
            2,
            "2026-11-11T19:32:00Z",
            ActivityEvent::Command("make gate".to_owned()),
        )?,
    ])?;
    let html = html_of(&rows);
    assert!(html.contains("<code class=\"command\">make gate</code>"), "{html}");
    assert!(!html.contains("git status"), "{html}");
    Ok(())
}

#[test]
fn an_ended_run_has_no_row() -> Result<(), Box<dyn Error>> {
    let ended = "run-20261111-193000-0002";
    let rows = rows_of(&[
        Record::Run(Box::new(start(ended, "codex-2", None, "2026-11-11T19:29:00Z")?)),
        Record::RunEnd(Box::new(RunEndRecord {
            run: RunId::from_str(ended)?,
            at: "2026-11-11T19:30:00Z".parse()?,
            end: RunEnd::TurnLimit,
            final_message: None,
        })),
        Record::Run(Box::new(start(RUN, "codex-1", None, "2026-11-11T19:31:00Z")?)),
    ])?;
    let runs: Vec<String> = rows.iter().map(|row| row.start.run.to_string()).collect();
    assert_eq!(runs, vec![RUN.to_owned()]);
    Ok(())
}

#[test]
fn a_run_with_no_tool_call_yet_shows_starting() -> Result<(), Box<dyn Error>> {
    let rows = rows_of(&[Record::Run(Box::new(start(
        RUN,
        "codex-1",
        None,
        "2026-11-11T19:30:00Z",
    )?))])?;
    let html = html_of(&rows);
    assert!(html.contains("<span data-doing>starting</span>"), "{html}");
    assert!(!html.contains("class=\"command\""), "{html}");
    Ok(())
}

#[test]
fn a_model_left_to_the_cli_default_names_the_cli() -> Result<(), Box<dyn Error>> {
    let rows = rows_of(&[Record::Run(Box::new(start(
        RUN,
        "codex-1",
        None,
        "2026-11-11T19:30:00Z",
    )?))])?;
    let html = html_of(&rows);
    assert!(html.contains("<span data-model>codex, default model</span>"), "{html}");
    Ok(())
}

#[test]
fn a_file_edit_is_shown_whole_in_plain_text() -> Result<(), Box<dyn Error>> {
    let path = format!("crates/{}/src/lib.rs", "deep/".repeat(40));
    let rows = rows_of(&[
        Record::Run(Box::new(start(RUN, "codex-1", None, "2026-11-11T19:30:00Z")?)),
        step(
            RUN,
            1,
            "2026-11-11T19:31:00Z",
            ActivityEvent::FileEdit { path: path.clone() },
        )?,
    ])?;
    let html = html_of(&rows);
    assert!(
        html.contains(&format!("<span data-doing>file edit: {path}</span>")),
        "{html}"
    );
    assert!(!html.contains("class=\"command\""), "{html}");
    Ok(())
}

#[test]
fn the_rows_are_ordered_by_agent_name() -> Result<(), Box<dyn Error>> {
    let other = "run-20261111-193000-0002";
    let rows = rows_of(&[
        Record::Run(Box::new(start(RUN, "zeta-1", None, "2026-11-11T19:30:00Z")?)),
        Record::Run(Box::new(start(other, "alpha-1", None, "2026-11-11T19:31:00Z")?)),
    ])?;
    let html = html_of(&rows);
    let alpha = html.find("/model/alpha-1").ok_or("no alpha row")?;
    let zeta = html.find("/model/zeta-1").ok_or("no zeta row")?;
    assert!(alpha < zeta, "{html}");
    Ok(())
}

#[test]
fn no_running_run_shows_one_line_and_no_list() {
    let html = html_of(&[]);
    assert!(html.contains("<p>No model is running.</p>"), "{html}");
    assert!(!html.contains("<li"), "{html}");
    assert!(html.ends_with("</section>"), "{html}");
}
