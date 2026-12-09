//! The task pages through the router of a home: the list of the tasks of the open teams, one task with its facts, its
//! plan, its questions and its run records, newest first and paged by 100.

use std::error::Error;
use std::path::Path;
use std::str::FromStr;
use std::time::{Duration, UNIX_EPOCH};

use agent_core::config::AbsolutePath;
use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunStart, RunWhy};
use agent_core::ids::{BranchName, ItemId, RunId, TaskId, TeamId};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_runtime::history::{HistoryDb, Store};
use agent_runtime::store::Home;
use axum::http::StatusCode;

/// The state of the team pages: an open team with a coordinator, a running member, a queued worker and reviewers.
const FIXTURE: &str = include_str!("fixtures/state-teams.json");

const TEAM: &str = "team-20261111-193000-a1b2";
const COORDINATOR: &str = "task-20261111-193001-k3x9";
const RUNNING: &str = "task-20261111-193002-k3x9";
const QUEUED: &str = "task-20261111-193003-k3x9";
const ROUND: &str = "round-20261111-193900-p7w3";

/// A new home in a temporary directory, with the state file `state`.
fn home_with(state: &str) -> Result<tempfile::TempDir, Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("state.json"), state)?;
    Ok(directory)
}

/// Serves the router of the home in `directory`, requests `path` from it and returns the status and the body of the
/// answer.
async fn get_in(directory: &Path, path: &str) -> Result<(StatusCode, String), Box<dyn Error>> {
    let root = AbsolutePath::from_str(directory.to_str().ok_or("temporary path is not UTF-8")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, agent_web::server::router_with_home(Home::new(&root)))
            .with_graceful_shutdown(async {
                // The test sends the shutdown; a dropped sender ends the server too.
                stopped.await.unwrap_or(());
            })
            .await
    });
    let answer = async {
        let response = reqwest::get(format!("http://{address}{path}")).await?;
        let status = response.status();
        let body = response.text().await?;
        Ok::<_, Box<dyn Error>>((status, body))
    }
    .await;
    stop.send(()).map_err(|()| "the server stopped before the test ended")?;
    server.await??;
    answer
}

/// The values of `attribute` on the elements of a page, in the order of the page.
fn values<'a>(body: &'a str, attribute: &str) -> Vec<&'a str> {
    let marker = format!("{attribute}=\"");
    body.split(marker.as_str())
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .collect()
}

/// Writes one run of `task` in the team of the fixture into the history in `directory`. The run starts `index` seconds
/// after 19:00:00 on 2026-11-11, so a larger index is a newer run.
fn write_run(db: &mut HistoryDb, index: u32, task: &str, prompt: &str) -> Result<(), Box<dyn Error>> {
    let minutes = index / 60;
    let seconds = index % 60;
    let run = RunId::from_str(&format!("run-20261111-19{minutes:02}{seconds:02}-{index:04}"))?;
    db.write(&[Record::Run(Box::new(RunStart {
        run,
        team: TeamId::from_str(TEAM)?,
        task: TaskId::from_str(task)?,
        at: format!("2026-11-11T19:{minutes:02}:{seconds:02}Z").parse()?,
        agent: AgentIdentity {
            name: "codex-1".to_owned(),
            tier: Tier::Normal,
            cli: CliKind::Codex,
            model: None,
        },
        role: Role::Member,
        rounds: vec![agent_core::ids::RoundId::from_str(ROUND)?],
        why: RunWhy::Item {
            item: ItemId::from_str("1.2")?,
        },
        prompt: prompt.to_owned(),
        worktree: AbsolutePath::from_str("/home/dev/agents-test/worktrees/codex-1")?,
        branch: BranchName::from_str("agents/codex-1/item-1-2")?,
        session: None,
    }))])?;
    Ok(())
}

/// Opens the history of `directory` for writing.
fn history(directory: &Path) -> Result<HistoryDb, Box<dyn Error>> {
    Ok(HistoryDb::open(&directory.join("history.db"), MaxTextBytes::default())?)
}

#[tokio::test]
async fn the_list_shows_the_tasks_of_open_teams_with_the_running_one_first() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    let (status, body) = get_in(directory.path(), "/tasks").await?;
    assert_eq!(status, StatusCode::OK);
    let listed = values(&body, "data-task");
    let position = |task: &str| listed.iter().position(|found| *found == task);
    assert!(position(RUNNING).is_some(), "the running task is listed");
    assert!(position(COORDINATOR).is_some(), "the coordinator is listed");
    assert!(position(QUEUED).is_some(), "the queued worker is listed");
    assert!(position(RUNNING) < position(COORDINATOR));
    assert!(position(COORDINATOR) < position(QUEUED));
    Ok(())
}

#[tokio::test]
async fn a_task_page_has_its_facts_its_questions_and_its_plan_step() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    let store = Home::new(&AbsolutePath::from_str(directory.path().to_str().ok_or("temp path")?)?);
    let state = agent_core::state::State::from_json(FIXTURE)?;
    let team = state.team(&TeamId::from_str(TEAM)?).ok_or("fixture team missing")?;
    let plan = store
        .worktree_dir(team.repo(), &TaskId::from_str(RUNNING)?)
        .join(agent_core::plan::PLAN_FILE);
    std::fs::create_dir_all(plan.parent().ok_or("plan parent missing")?)?;
    std::fs::write(plan, "1. Draft\n[x] 1.1 Outline\n[ ] 1.2 Write the first chapter\n")?;

    let (status, body) = get_in(directory.path(), &format!("/task/{RUNNING}")).await?;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("id=\"task-facts\""), "the facts block is there");
    assert!(
        body.contains("href=\"/model/codex-1\""),
        "the agent links to its model page"
    );
    assert!(
        body.contains(&format!("href=\"/team/{TEAM}\"")),
        "the team links to its page"
    );
    assert!(
        body.contains(&format!("href=\"/round/{ROUND}\"")),
        "the round links to its page"
    );
    assert!(body.contains("ses_3c1f9a2b0ffe"), "the session of the task is shown");
    assert!(body.contains("data-question=\"1\""), "the questions file is listed");
    assert!(
        body.contains("Write the first chapter"),
        "the first unfinished plan step is shown"
    );
    assert!(
        body.contains("Outline"),
        "the whole plan is shown, the finished step too"
    );
    Ok(())
}

#[tokio::test]
async fn an_unknown_task_is_404() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    let (known, _) = get_in(directory.path(), &format!("/task/{RUNNING}")).await?;
    assert_eq!(known, StatusCode::OK, "a task of the state has a page");
    let (status, _) = get_in(directory.path(), "/task/task-20261111-000000-zzzz").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn the_actions_are_the_runs_of_the_task_newest_first() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    {
        let mut db = history(directory.path())?;
        write_run(&mut db, 1, RUNNING, "first")?;
        write_run(&mut db, 2, COORDINATOR, "someone else")?;
        write_run(&mut db, 3, RUNNING, "second")?;
        write_run(&mut db, 4, RUNNING, "third")?;
    }

    let (status, body) = get_in(directory.path(), &format!("/task/{RUNNING}")).await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        values(&body, "data-run"),
        [
            "run-20261111-190004-0004",
            "run-20261111-190003-0003",
            "run-20261111-190001-0001"
        ],
        "the runs of the task only, the newest first"
    );
    Ok(())
}

#[tokio::test]
async fn the_actions_come_100_a_page_and_the_older_ones_follow_before_their_sequence() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    {
        let mut db = history(directory.path())?;
        // 101 runs, indices 0 to 100: the first page shows 100 of them, the oldest one is left for the next page.
        for index in 0..=100 {
            write_run(&mut db, index, RUNNING, "a prompt")?;
        }
    }

    let (status, first) = get_in(directory.path(), &format!("/task/{RUNNING}")).await?;

    assert_eq!(status, StatusCode::OK);
    let shown = values(&first, "data-run");
    assert_eq!(shown.len(), 100, "one page holds 100 runs");
    assert_eq!(
        shown.first().copied(),
        Some("run-20261111-190140-0100"),
        "the newest run is first"
    );
    assert_eq!(
        shown.last().copied(),
        Some("run-20261111-190001-0001"),
        "the page ends with index 1"
    );
    let next = first
        .split("before=")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .ok_or("the page has no link to the older runs")?;

    let (status, second) = get_in(directory.path(), &format!("/task/{RUNNING}?before={next}")).await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        values(&second, "data-run"),
        ["run-20261111-190000-0000"],
        "the next page has the oldest run"
    );
    Ok(())
}

#[tokio::test]
async fn each_prompt_is_folded_in_a_details_element_and_escaped() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    {
        let mut db = history(directory.path())?;
        write_run(&mut db, 1, RUNNING, "Do the <item> & more")?;
    }

    let (status, body) = get_in(directory.path(), &format!("/task/{RUNNING}")).await?;

    assert_eq!(status, StatusCode::OK);
    let (_, after_open) = body
        .split_once("<details><summary>Prompt</summary>")
        .ok_or("no details element with the prompt")?;
    let (folded, _) = after_open
        .split_once("</details>")
        .ok_or("the details element is not closed")?;
    assert!(
        folded.contains("Do the &lt;item&gt; &amp; more"),
        "the prompt is inside the details, escaped"
    );
    Ok(())
}

/// Writes the plan `text` into the worktree of the running task of the fixture.
fn write_running_plan(directory: &Path, text: &str) -> Result<(), Box<dyn Error>> {
    let state = agent_core::state::State::from_json(FIXTURE)?;
    let team = state.team(&TeamId::from_str(TEAM)?).ok_or("fixture team missing")?;
    let root = AbsolutePath::from_str(directory.to_str().ok_or("temporary path is not UTF-8")?)?;
    let plan = Home::new(&root)
        .worktree_dir(team.repo(), &TaskId::from_str(RUNNING)?)
        .join(agent_core::plan::PLAN_FILE);
    std::fs::create_dir_all(plan.parent().ok_or("plan parent missing")?)?;
    std::fs::write(plan, text)?;
    Ok(())
}

#[tokio::test]
async fn the_task_page_has_every_plan_step_with_its_state_and_marks_the_current_one() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    write_running_plan(
        directory.path(),
        "1. Draft\n[x] 1.1 Outline\n[ ] 1.2 Write the first chapter\n[ ] 1.3 Check the examples\n",
    )?;

    let (status, body) = get_in(directory.path(), &format!("/task/{RUNNING}")).await?;

    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains("<li data-step=\"1.1\" data-state=\"done\">"),
        "the finished step is shown as done, without the current mark"
    );
    assert!(
        body.contains("<li data-step=\"1.2\" data-state=\"todo\" aria-current=\"step\">"),
        "the first unfinished step is the current one"
    );
    assert!(
        body.contains("<li data-step=\"1.3\" data-state=\"todo\">"),
        "a later unfinished step is shown after the current one"
    );
    assert_eq!(
        values(&body, "aria-current"),
        vec!["step"],
        "only one step is the current one"
    );
    Ok(())
}

#[tokio::test]
async fn a_malformed_before_cursor_is_400_and_a_valid_one_is_200() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    for query in ["before=abc", "before=", "before=-1", "before=1.5"] {
        let (status, _) = get_in(directory.path(), &format!("/task/{RUNNING}?{query}")).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query} is not a sequence");
    }
    let (status, _) = get_in(directory.path(), &format!("/task/{RUNNING}?before=5")).await?;
    assert_eq!(status, StatusCode::OK, "a sequence is a valid cursor");
    Ok(())
}

/// The fixture's teams with the reviewer of the open team that is an investigator by its explicit role.
const INVESTIGATOR_FIXTURE: &str = include_str!("fixtures/state-investigator.json");

/// The state of the closed-team rule: a waiting team, which is open, and a team whose items are all done, which is
/// closed.
const CLOSED_FIXTURE: &str = include_str!("../src/closed/fixture.json");

/// The team of [`CLOSED_FIXTURE`] that is waiting for a message, so it is open.
const WAITING_TEAM: &str = "team-20261120-100000-w001";

/// The team of [`CLOSED_FIXTURE`] whose items are all done and whose members are at rest, so it is closed.
const CLOSED_TEAM: &str = "team-20261120-100100-d002";

/// The reviewer of the open team that is running, with no explicit role.
const RUNNING_REVIEWER: &str = "task-20261111-193008-k3x9";

/// The reviewer of the open team with the explicit role investigator in [`INVESTIGATOR_FIXTURE`].
const INVESTIGATOR_REVIEWER: &str = "task-20261111-193007-k3x9";

/// 2026-11-20T12:00:00Z in seconds since the Unix epoch; noon keeps its day in every zone within 12 hours.
const NOV_20_NOON: u64 = 1_795_176_000;

/// 2026-11-21T12:00:00Z in seconds since the Unix epoch.
const NOV_21_NOON: u64 = 1_795_262_400;

/// Writes an output file of a run of `task` in `root` and sets its modification time to `seconds` after the epoch:
/// the output is what the last activity of a task is read from.
fn write_output(root: &Path, task: &str, seconds: u64) -> Result<(), Box<dyn Error>> {
    let home = Home::new(&AbsolutePath::from_str(
        root.to_str().ok_or("temporary path is not UTF-8")?,
    )?);
    let run = home.runs_dir(&TaskId::from_str(task)?).join("run-20261111-193001-r7q2");
    std::fs::create_dir_all(&run)?;
    let output = run.join("out.jsonl");
    std::fs::write(&output, "{}\n")?;
    std::fs::File::options()
        .write(true)
        .open(&output)?
        .set_modified(UNIX_EPOCH + Duration::from_secs(seconds))?;
    Ok(())
}

/// The row of `task` in the list: from its `data-task` attribute to the end of its row; empty when the list has no row
/// for it.
fn row_of<'a>(body: &'a str, task: &str) -> &'a str {
    let Some(start) = body.find(&format!("data-task=\"{task}\"")) else {
        return "";
    };
    let rest = body.get(start..).unwrap_or_default();
    let end = rest.find("</tr>").unwrap_or(rest.len());
    rest.get(..end).unwrap_or_default()
}

#[tokio::test]
async fn a_task_row_shows_when_its_output_last_changed_not_when_its_run_started() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    write_output(directory.path(), RUNNING, NOV_20_NOON)?;

    let (status, body) = get_in(directory.path(), "/tasks").await?;

    assert_eq!(status, StatusCode::OK);
    let row = row_of(&body, RUNNING);
    assert!(
        row.contains("2026-11-20"),
        "the last activity is the last output change: {row}"
    );
    assert!(
        !row.contains("2026-11-11"),
        "the start of the run is not the last activity: {row}"
    );
    Ok(())
}

#[tokio::test]
async fn the_running_tasks_are_sorted_by_their_last_output_newest_first() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    write_output(directory.path(), RUNNING, NOV_20_NOON)?;
    write_output(directory.path(), RUNNING_REVIEWER, NOV_21_NOON)?;

    let (_, body) = get_in(directory.path(), "/tasks").await?;

    let listed = values(&body, "data-task");
    let position = |task: &str| listed.iter().position(|found| *found == task);
    assert!(
        position(RUNNING_REVIEWER) < position(RUNNING),
        "the newer output comes first in its group"
    );
    Ok(())
}

#[tokio::test]
async fn an_output_that_cannot_be_read_shows_unknown_and_no_path() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    let home = Home::new(&AbsolutePath::from_str(
        directory.path().to_str().ok_or("temporary path is not UTF-8")?,
    )?);
    // The directory of the runs of the coordinator's task is a file: its output cannot be listed.
    let runs = home.runs_dir(&TaskId::from_str(COORDINATOR)?);
    std::fs::create_dir_all(runs.parent().ok_or("task directory missing")?)?;
    std::fs::write(&runs, "not a directory")?;

    let (status, body) = get_in(directory.path(), "/tasks").await?;

    assert_eq!(status, StatusCode::OK, "an unreadable output does not fail the page");
    let row = row_of(&body, COORDINATOR);
    assert!(row.contains(">unknown</td>"), "the last activity is unknown: {row}");
    let root = directory.path().to_str().ok_or("temporary path is not UTF-8")?;
    assert!(!body.contains(root), "the page does not name the path of the home");
    Ok(())
}

#[tokio::test]
async fn a_reviewer_keeps_its_explicit_role_and_a_plain_one_is_a_reviewer() -> Result<(), Box<dyn Error>> {
    let directory = home_with(INVESTIGATOR_FIXTURE)?;

    let (_, body) = get_in(directory.path(), "/tasks").await?;

    assert!(
        row_of(&body, INVESTIGATOR_REVIEWER).contains("data-label=\"Role\">investigator</td>"),
        "a reviewer whose role is investigator is labelled investigator"
    );
    assert!(
        row_of(&body, RUNNING_REVIEWER).contains("data-label=\"Role\">reviewer</td>"),
        "a reviewer without an explicit role is labelled reviewer"
    );
    Ok(())
}

#[tokio::test]
async fn the_tasks_of_a_closed_team_are_not_listed() -> Result<(), Box<dyn Error>> {
    let directory = home_with(CLOSED_FIXTURE)?;
    let state = agent_core::state::State::from_json(CLOSED_FIXTURE)?;
    let waiting = state
        .team(&TeamId::from_str(WAITING_TEAM)?)
        .ok_or("waiting team missing")?;
    let closed = state
        .team(&TeamId::from_str(CLOSED_TEAM)?)
        .ok_or("closed team missing")?;
    let open_task = waiting
        .crew()
        .roster()
        .first()
        .map(|(_, member)| member.task().clone())
        .ok_or("no open task")?;
    let closed_tasks: Vec<TaskId> = closed
        .crew()
        .roster()
        .into_iter()
        .map(|(_, member)| member.task().clone())
        .chain(closed.reviewers().iter().map(|member| member.task().clone()))
        .collect();
    assert!(!closed_tasks.is_empty(), "the closed team has tasks to check");

    let (status, body) = get_in(directory.path(), "/tasks").await?;

    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(open_task.as_str()), "a task of an open team is listed");
    for closed_task in &closed_tasks {
        assert!(
            !body.contains(closed_task.as_str()),
            "every task of a closed team is not listed: {closed_task}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn the_facts_of_a_task_show_the_worktree_of_its_newest_run() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    {
        let mut db = history(directory.path())?;
        write_run(&mut db, 60, RUNNING, "the first run")?;
        write_run(&mut db, 120, RUNNING, "the newest run")?;
    }

    let (status, body) = get_in(directory.path(), &format!("/task/{RUNNING}")).await?;

    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains("<dt>Worktree</dt><dd>/home/dev/agents-test/worktrees/codex-1</dd>"),
        "the worktree of the task is shown as a fact"
    );
    Ok(())
}

/// Writes one run of `task` like [`write_run`], on the worktree `worktree` and the branch `branch`.
fn write_run_on(
    db: &mut HistoryDb,
    index: u32,
    task: &str,
    worktree: &str,
    branch: &str,
) -> Result<(), Box<dyn Error>> {
    let minutes = index / 60;
    let seconds = index % 60;
    db.write(&[Record::Run(Box::new(RunStart {
        run: RunId::from_str(&format!("run-20261111-19{minutes:02}{seconds:02}-{index:04}"))?,
        team: TeamId::from_str(TEAM)?,
        task: TaskId::from_str(task)?,
        at: format!("2026-11-11T19:{minutes:02}:{seconds:02}Z").parse()?,
        agent: AgentIdentity {
            name: "codex-1".to_owned(),
            tier: Tier::Normal,
            cli: CliKind::Codex,
            model: None,
        },
        role: Role::Member,
        rounds: vec![agent_core::ids::RoundId::from_str(ROUND)?],
        why: RunWhy::Item {
            item: ItemId::from_str("1.2")?,
        },
        prompt: "a prompt".to_owned(),
        worktree: AbsolutePath::from_str(worktree)?,
        branch: BranchName::from_str(branch)?,
        session: None,
    }))])?;
    Ok(())
}

/// The text of the fact `name` of a task page, between its `<dt>` and the end of its `<dd>`.
fn fact<'a>(body: &'a str, name: &str) -> Option<&'a str> {
    let (_, after) = body.split_once(&format!("<dt>{name}</dt><dd>"))?;
    after.split_once("</dd>").map(|(text, _)| text)
}

#[tokio::test]
async fn the_facts_of_a_task_show_its_branch_its_account_and_its_shift() -> Result<(), Box<dyn Error>> {
    let mut state = agent_core::state::State::from_json(FIXTURE)?;
    state.record_session_account(&TaskId::from_str(RUNNING)?, Some("comp-claude".parse()?));
    let directory = home_with(&state.to_json()?)?;
    {
        let mut db = history(directory.path())?;
        write_run(&mut db, 1, RUNNING, "a prompt")?;
    }

    let (status, body) = get_in(directory.path(), &format!("/task/{RUNNING}")).await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(fact(&body, "Branch"), Some("agents/codex-1/item-1-2"));
    assert_eq!(fact(&body, "Account"), Some("comp-claude"));
    // The member's run began on 2026-11-11 and is still running, so its shift is some whole days long on any clock.
    let shift = fact(&body, "Shift").ok_or("the page has no shift fact")?;
    let hours: u64 = shift
        .split_once("h ")
        .ok_or("the shift is not written as hours and minutes")?
        .0
        .parse()?;
    assert!(
        hours >= 24,
        "the shift of a run that began on 2026-11-11 is at least a day: {shift}"
    );
    Ok(())
}

#[tokio::test]
async fn an_older_page_shows_the_facts_of_the_newest_run_not_of_its_own_records() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    {
        let mut db = history(directory.path())?;
        // 101 runs: the first page holds the newest 100, so the one run left for the older page is index 0.
        for index in 0..=100 {
            if index == 100 {
                write_run_on(
                    &mut db,
                    index,
                    RUNNING,
                    "/home/dev/agents-test/worktrees/newest",
                    "agents/codex-1/newest",
                )?;
            } else {
                write_run_on(
                    &mut db,
                    index,
                    RUNNING,
                    "/home/dev/agents-test/worktrees/older",
                    "agents/codex-1/older",
                )?;
            }
        }
    }
    let (_, first) = get_in(directory.path(), &format!("/task/{RUNNING}")).await?;
    let next = first
        .split("before=")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .ok_or("the page has no link to the older runs")?;

    let (status, second) = get_in(directory.path(), &format!("/task/{RUNNING}?before={next}")).await?;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(values(&second, "data-run"), ["run-20261111-190000-0000"]);
    assert_eq!(fact(&first, "Branch"), Some("agents/codex-1/newest"));
    assert_eq!(fact(&second, "Branch"), Some("agents/codex-1/newest"));
    assert_eq!(
        fact(&second, "Worktree"),
        Some("/home/dev/agents-test/worktrees/newest")
    );
    Ok(())
}

/// The state of the fixture with the text before the first feature of the task list of its first team replaced by
/// `before_features`; the features stay, because the progress of the team's items must match them.
fn fixture_with_task_list(before_features: &str) -> Result<String, Box<dyn Error>> {
    let mut state: serde_json::Value = serde_json::from_str(FIXTURE)?;
    let slot = state
        .pointer_mut("/teams/0/task_list")
        .ok_or("the fixture's first team has no task list")?;
    let old = slot.as_str().ok_or("the task list is not a string")?;
    let (_, features) = old
        .split_once("1. First feature")
        .ok_or("the fixture's list has no first feature")?;
    *slot = serde_json::Value::String(format!("{before_features}1. First feature{features}"));
    Ok(serde_json::to_string(&state)?)
}

/// The block of the page that tells what the task is.
fn about(body: &str) -> Result<&str, Box<dyn Error>> {
    let (_, after) = body
        .split_once("<section id=\"about\">")
        .ok_or("the page has no about section")?;
    let (inside, _) = after
        .split_once("</section>")
        .ok_or("the about section is not closed")?;
    Ok(inside)
}

#[tokio::test]
async fn the_about_section_has_the_brief_up_to_its_first_heading_in_two_paragraphs() -> Result<(), Box<dyn Error>> {
    let list = "Implementation task.\n\nBaseline: main.\n\n## Facts\n- a\n\n";
    let directory = home_with(&fixture_with_task_list(list)?)?;

    let (status, body) = get_in(directory.path(), &format!("/task/{RUNNING}")).await?;

    assert_eq!(status, StatusCode::OK);
    let section = about(&body)?;
    assert_eq!(
        section.matches("<p>").count(),
        2,
        "two paragraphs of the intro: {section}"
    );
    assert!(section.contains("<p>Implementation task.</p>"));
    assert!(section.contains("<p>Baseline: main.</p>"));
    let intro_part = section.split("<details>").next().ok_or("no intro part")?;
    assert!(
        !intro_part.contains("Facts"),
        "the heading and what follows are not in the intro"
    );
    Ok(())
}

#[tokio::test]
async fn the_about_section_comes_right_after_the_title_and_before_the_facts() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;

    let (_, body) = get_in(directory.path(), &format!("/task/{RUNNING}")).await?;

    let title = body.find("<h1>Task ").ok_or("no title")?;
    let about_at = body.find("<section id=\"about\">").ok_or("no about section")?;
    let first_fact = body.find("<dt>").ok_or("no facts")?;
    assert!(title < about_at && about_at < first_fact);
    Ok(())
}

#[tokio::test]
async fn the_short_desc_line_is_written_in_bold_before_the_facts() -> Result<(), Box<dyn Error>> {
    let list = "Short desc: Task page wishes\n\nBuild the thing.\n\n";
    let directory = home_with(&fixture_with_task_list(list)?)?;

    let (_, body) = get_in(directory.path(), &format!("/task/{RUNNING}")).await?;

    let wanted = "<p class=\"short-desc\"><strong>Task page wishes</strong></p>";
    let at = body.find(wanted).ok_or("the short description is not on the page")?;
    assert!(at < body.find("<dt>").ok_or("no facts")?);
    assert!(about(&body)?.contains("<p>Build the thing.</p>"));
    Ok(())
}

#[tokio::test]
async fn a_list_without_a_short_desc_line_shows_the_derived_description() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;
    let state = agent_core::state::State::from_json(FIXTURE)?;
    let team = state.team(&TeamId::from_str(TEAM)?).ok_or("fixture team missing")?;
    let derived = team.task_list().list().display_short_desc();

    let (_, body) = get_in(directory.path(), &format!("/task/{RUNNING}")).await?;

    assert!(body.contains(&format!("<p class=\"short-desc\"><strong>{derived}</strong></p>")));
    Ok(())
}

#[tokio::test]
async fn the_intro_is_escaped_and_backticks_make_code() -> Result<(), Box<dyn Error>> {
    let list = "Run <b>x</b> with `make gate` now.\n\n";
    let directory = home_with(&fixture_with_task_list(list)?)?;

    let (_, body) = get_in(directory.path(), &format!("/task/{RUNNING}")).await?;

    let section = about(&body)?;
    assert!(section.contains("&lt;b&gt;x&lt;/b&gt;"), "{section}");
    assert!(section.contains("<code>make gate</code>"), "{section}");
    assert!(!section.contains("<b>x</b>"));
    Ok(())
}

#[tokio::test]
async fn the_whole_task_list_is_folded_after_the_intro() -> Result<(), Box<dyn Error>> {
    let list = "Allow: some_permission\nShort desc: Task page wishes\n\nBuild.\n\n## Steps\n\n";
    let directory = home_with(&fixture_with_task_list(list)?)?;

    let (_, body) = get_in(directory.path(), &format!("/task/{RUNNING}")).await?;

    let section = about(&body)?;
    let (_, fold) = section
        .split_once("<details><summary>Whole task list</summary><pre>")
        .ok_or("no fold of the whole task list")?;
    assert!(fold.contains("Allow: some_permission"), "{fold}");
    assert!(fold.contains("Short desc: Task page wishes"), "{fold}");
    assert!(fold.contains("## Steps"), "{fold}");
    Ok(())
}

#[tokio::test]
async fn a_solo_task_has_the_about_section_with_its_task() -> Result<(), Box<dyn Error>> {
    let directory = home_with(FIXTURE)?;

    let (status, body) = get_in(directory.path(), "/task/task-20261111-193031-k3x9").await?;

    assert_eq!(status, StatusCode::OK);
    let section = about(&body)?;
    assert!(section.contains("<p>Tidy the notes directory.</p>"), "{section}");
    Ok(())
}

#[tokio::test]
async fn each_row_carries_its_role_in_data_role() -> Result<(), Box<dyn Error>> {
    let directory = home_with(INVESTIGATOR_FIXTURE)?;

    let (_, body) = get_in(directory.path(), "/tasks").await?;

    assert!(
        row_of(&body, INVESTIGATOR_REVIEWER).contains("data-role=\"investigator\""),
        "the row of an investigator carries data-role=\"investigator\""
    );
    assert!(
        row_of(&body, RUNNING_REVIEWER).contains("data-role=\"reviewer\""),
        "the row of a reviewer carries data-role=\"reviewer\""
    );
    Ok(())
}
