//! The "Teams now" section on `/` and its fragment: one block per open team with its three tables.

use std::num::NonZeroU32;
use std::str::FromStr;

use agent_core::cli::ActivityEvent;
use agent_core::config::AbsolutePath;
use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunStart, RunWhy, Step};
use agent_core::ids::{BranchName, RunId, TaskId, TeamId};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::state::{Crew, ItemPhase, Member, MergeMode, Participant, State, TaskListText, Team, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::history::Store;
use agent_runtime::store::Home;
use agent_web::server::router_with_home;

/// The same HTTP request path is used by the page and htmx.
async fn body(home: &Home, path: &str) -> Result<(reqwest::StatusCode, String), Box<dyn std::error::Error>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let stop = std::sync::Arc::new(tokio::sync::Notify::new());
    let stopped = std::sync::Arc::clone(&stop);
    let router = router_with_home(home.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move { stopped.notified().await })
            .await
    });
    let response = reqwest::get(format!("http://{address}{path}")).await?;
    let status = response.status();
    let text = response.text().await?;
    stop.notify_one();
    server.await??;
    Ok((status, text))
}

/// One open team with an open round on item 1.1, in progress, and a running member; the history is empty.
fn fixture() -> Result<(tempfile::TempDir, Home), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let home = Home::new(
        &directory
            .path()
            .to_str()
            .ok_or("non-UTF-8 temp path")?
            .parse::<AbsolutePath>()?,
    );
    std::fs::write(home.root().join("agents.toml"), "[web]\nlisten = \"127.0.0.1:8787\"\n")?;
    agent_runtime::history::HistoryDb::open(&home.history_file(), agent_core::history::MaxTextBytes::default())?;
    let at: Timestamp = "2026-11-30T12:00:00Z".parse()?;
    let task = "task-20261130-120000-aaaa".parse()?;
    let mut member = Member::new(task, Participant::Normal("codex-1".parse()?));
    member.transition(TaskStatus::Running)?;
    let mut team = Team::new(
        "team-20261130-120000-aaaa".parse()?,
        "example".parse()?,
        at,
        MergeMode::Autopilot,
        TaskListText::new("Short desc: Work <日本語>\n\nBuild.\n\n1. Stage\n[ ] 1.1 Work\n".into())?,
        Crew::solo(member)?,
    );
    team.open_round("round-20261130-120000-aaaa".parse()?, Some("1.1".parse()?), at)?;
    team.item_mut("1.1".parse()?)
        .ok_or("missing item")?
        .advance(ItemPhase::InProgress {
            assignee: "codex-1".parse()?,
            branch: "feature".parse()?,
        })?;
    let mut state = State::new();
    state.insert_team(team)?;
    std::fs::write(home.state_file(), state.to_json()?)?;
    Ok((directory, home))
}

#[tokio::test]
async fn dashboard_and_fragment_show_the_teams_as_three_tables() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = fixture()?;
    for path in ["/", "/fragment/teams-now"] {
        let (status, html) = body(&home, path).await?;
        assert_eq!(status, reqwest::StatusCode::OK, "{path}");
        assert!(html.contains("id=\"teams-now\""), "{path}");
        assert!(html.contains("data-team=\"team-20261130-120000-aaaa\""), "{path}");
        assert!(html.contains("<td>ON</td>"), "{path}");
        assert!(html.contains("href=\"/round/round-20261130-120000-aaaa\""), "{path}");
        assert!(html.contains("<td>item 1.1</td>"), "{path}");
        assert!(html.contains("<td>only local</td>"), "{path}");
        assert!(html.contains("href=\"/task/task-20261130-120000-aaaa\""), "{path}");
        assert!(html.contains("<td class=\"doing\"></td>"), "{path}");
    }
    Ok(())
}

#[tokio::test]
async fn the_teams_section_follows_the_gauges_on_the_main_page() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = fixture()?;
    let (_, html) = body(&home, "/").await?;
    let gauges = html.find("id=\"gauges\"").ok_or("missing gauges")?;
    let teams = html.find("id=\"teams-now\"").ok_or("missing teams-now")?;
    let running = html.find("id=\"running-now\"").ok_or("missing running-now")?;
    assert!(gauges < teams, "the teams come after the gauges");
    assert!(teams < running, "the teams come before the running-now section");
    Ok(())
}

/// The run of the fixture member started at `at`, with the history records that hold its tool calls.
fn running_history(commands: &[&str]) -> Result<Vec<Record>, Box<dyn std::error::Error>> {
    let start = RunStart {
        run: RunId::from_str("run-20261130-120000-0001")?,
        team: TeamId::from_str("team-20261130-120000-aaaa")?,
        task: TaskId::from_str("task-20261130-120000-aaaa")?,
        at: "2026-11-30T12:01:00Z".parse()?,
        agent: AgentIdentity {
            name: "codex-1".to_owned(),
            tier: Tier::Normal,
            cli: CliKind::Codex,
            model: None,
        },
        role: Role::Solo,
        rounds: vec![],
        why: RunWhy::FirstRun,
        prompt: String::new(),
        worktree: AbsolutePath::from_str("/work/a")?,
        branch: BranchName::from_str("agents/codex-1/task")?,
        session: None,
    };
    let mut records = vec![Record::Run(Box::new(start))];
    for (index, command) in commands.iter().enumerate() {
        records.push(Record::Step(Box::new(Step {
            run: RunId::from_str("run-20261130-120000-0001")?,
            number: NonZeroU32::new(u32::try_from(index + 1)?).ok_or("a step is numbered from one")?,
            at: format!("2026-11-30T12:0{}:00Z", index + 2).parse()?,
            event: ActivityEvent::Command((*command).to_owned()),
        })));
    }
    Ok(records)
}

#[tokio::test]
async fn the_newest_call_of_a_running_task_is_shown_on_both_routes() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = fixture()?;
    let mut database = agent_runtime::history::HistoryDb::open(&home.history_file(), MaxTextBytes::default())?;
    database.write(&running_history(&["make gate", "make test"])?)?;
    for path in ["/", "/fragment/teams-now"] {
        let (_, html) = body(&home, path).await?;
        assert!(html.contains("<code class=\"command\">make test</code>"), "{path}");
        assert!(!html.contains("make gate"), "{path}");
    }
    Ok(())
}
