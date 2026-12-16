//! Pool-worker pages use the real temporary history without adding workers to state.

use std::error::Error;
use std::path::Path;

use agent_core::config::AbsolutePath;
use agent_core::history::{
    AgentIdentity, MaxTextBytes, Record, RoundOpening, RoundSubject, RunEndRecord, RunStart, RunWhy,
};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::state::RunEnd;
use agent_core::status::RunOutcome;
use agent_runtime::history::{HistoryDb, Store};
use agent_runtime::store::Home;
use axum::http::StatusCode;

/// The team with the requester's open round.
const TEAM: &str = "team-20261111-193000-a1b2";
/// The requester's round.
const ROUND: &str = "round-20261111-193900-p7w3";
/// A currently running worker task.
const RUNNING: &str = "task-20261111-193000-0001";
/// An older, completed worker task without a round association.
const OLD: &str = "task-20261111-193000-0002";
/// A task absent from both sources.
const UNKNOWN: &str = "task-20261111-193000-9999";

/// Creates state, optional worker history and an immediately released fake log process.
fn fixture(workers: bool) -> Result<tempfile::TempDir, Box<dyn Error>> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("state.json"),
        include_str!("fixtures/state-teams.json"),
    )?;
    std::fs::write(home.path().join("release"), "")?;
    if workers {
        let mut db = HistoryDb::open(&home.path().join("history.db"), MaxTextBytes::default())?;
        let opening = Record::Round(Box::new(RoundOpening {
            round: ROUND.parse()?,
            team: TEAM.parse()?,
            at: "2026-11-11T18:00:00Z".parse()?,
            subject: RoundSubject::Brief("A pool request".into()),
        }));
        let run = |task: &str, suffix: &str, at: &str, rounds: Vec<_>| -> Result<Record, Box<dyn Error>> {
            Ok(Record::Run(Box::new(RunStart {
                run: format!("run-20261111-193000-{suffix}").parse()?,
                task: task.parse()?,
                team: TEAM.parse()?,
                at: at.parse()?,
                agent: AgentIdentity {
                    name: "pool-qwen".into(),
                    tier: Tier::Worker,
                    cli: CliKind::Codex,
                    model: None,
                },
                role: Role::Worker,
                rounds,
                why: RunWhy::FirstRun,
                prompt: String::new(),
                worktree: "/work/example".parse()?,
                branch: "agents/pool/request".parse()?,
                session: None,
            })))
        };
        db.write(&[
            opening,
            run(OLD, "0002", "2026-11-11T18:00:00Z", Vec::new())?,
            Record::RunEnd(Box::new(RunEndRecord {
                run: "run-20261111-193000-0002".parse()?,
                at: "2026-11-11T18:10:00Z".parse()?,
                end: RunEnd::Reported {
                    outcome: RunOutcome::Done,
                },
                final_message: None,
            })),
            run(RUNNING, "0001", "2026-11-11T19:00:00Z", vec![ROUND.parse()?])?,
        ])?;
    }
    Ok(home)
}

/// Requests one page and joins the server even when the HTTP operation fails.
async fn get(home: &Path, path: &str) -> Result<(StatusCode, String), Box<dyn Error>> {
    let root: AbsolutePath = home.to_str().ok_or("non-UTF-8 temporary path")?.parse()?;
    let program = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agent-log-fake.sh");
    let router = agent_web::server::router_with_log_program(Home::new(&root), program);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async {
                if let Err(error) = stopped.await {
                    tracing::debug!(%error, "test shutdown sender closed");
                }
            })
            .await
    });
    let answer = async {
        let response = reqwest::get(format!("http://{address}{path}")).await?;
        Ok::<_, Box<dyn Error>>((response.status(), response.text().await?))
    }
    .await;
    stop.send(()).map_err(|()| "test server stopped early")?;
    server.await??;
    answer
}

#[tokio::test]
async fn teams_now_lists_a_running_worker_with_role_model_and_empty_doing() -> Result<(), Box<dyn Error>> {
    let home = fixture(true)?;
    let (status, body) = get(home.path(), "/fragment/teams-now").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(&format!("href=\"/task/{RUNNING}\"")));
    let row = body
        .split("<tr data-role=\"worker\"")
        .skip(1)
        .find(|row| row.split("</tr>").next().is_some_and(|row| row.contains(RUNNING)))
        .ok_or("no pool worker row")?
        .split("</tr>")
        .next()
        .ok_or("unclosed worker row")?;
    assert!(row.contains("worker (pool)"));
    assert!(row.contains("href=\"/model/pool-qwen\""));
    assert!(row.contains("running"));
    assert!(row.contains("<td class=\"doing\"></td>"));
    assert!(!body.contains(&format!("href=\"/task/{OLD}\"")));
    Ok(())
}

#[tokio::test]
async fn team_lists_all_pool_tasks_newest_first_below_people_and_omits_empty_table() -> Result<(), Box<dyn Error>> {
    let home = fixture(true)?;
    let (status, body) = get(home.path(), &format!("/team/{TEAM}")).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<h2>Pool workers</h2>"));
    let heading = body.find("<h2>Pool workers</h2>").ok_or("missing pool table")?;
    assert!(body.find("<h2>People</h2>").ok_or("missing people")? < heading);
    assert!(heading < body.find("<h2>Items</h2>").ok_or("missing items")?);
    let first = body.find(&format!("href=\"/task/{RUNNING}\"")).ok_or("running link")?;
    let second = body.find(&format!("href=\"/task/{OLD}\"")).ok_or("old link")?;
    assert!(first < second);
    assert!(body.contains("href=\"/model/pool-qwen\""));
    assert!(body.contains("done"));
    let empty = fixture(false)?;
    assert!(
        !get(empty.path(), &format!("/team/{TEAM}"))
            .await?
            .1
            .contains("<h2>Pool workers</h2>")
    );
    Ok(())
}

#[tokio::test]
async fn history_worker_has_task_and_log_pages_but_an_unknown_task_has_neither() -> Result<(), Box<dyn Error>> {
    let home = fixture(true)?;
    let (status, body) = get(home.path(), &format!("/task/{OLD}")).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(&format!("href=\"/team/{TEAM}\"")));
    assert!(body.contains("href=\"/model/pool-qwen\""));
    assert!(body.contains("worker (pool)"));
    assert!(body.contains("done"));
    assert!(body.contains(&format!("data-log=\"/task/{OLD}/log\"")));
    let (status, log) = get(home.path(), &format!("/task/{OLD}/log")).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(log.contains("line 4"));
    assert_eq!(
        get(home.path(), &format!("/task/{UNKNOWN}")).await?.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        get(home.path(), &format!("/task/{UNKNOWN}/log")).await?.0,
        StatusCode::NOT_FOUND
    );
    Ok(())
}

#[tokio::test]
async fn round_links_only_workers_recorded_with_that_round() -> Result<(), Box<dyn Error>> {
    let home = fixture(true)?;
    let (status, body) = get(home.path(), &format!("/round/{ROUND}")).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<h2>Pool workers</h2>"));
    assert!(body.contains(&format!("href=\"/task/{RUNNING}\"")));
    assert!(!body.contains(&format!("href=\"/task/{OLD}\"")));
    assert!(body.contains("pool-qwen"));
    Ok(())
}

#[tokio::test]
async fn task_list_includes_pool_workers_with_their_team_and_role() -> Result<(), Box<dyn Error>> {
    let home = fixture(true)?;
    let (status, body) = get(home.path(), "/tasks").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(&format!("href=\"/task/{RUNNING}\"")));
    assert!(body.contains(&format!("href=\"/team/{TEAM}\"")));
    assert!(body.contains("worker (pool)"));
    Ok(())
}

#[tokio::test]
async fn crawl_follows_every_pool_task_link_without_a_404() -> Result<(), Box<dyn Error>> {
    let home = fixture(true)?;
    let (_, body) = get(home.path(), &format!("/team/{TEAM}")).await?;
    let links: Vec<_> = body
        .split("href=\"/task/")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .filter(|id| *id == RUNNING || *id == OLD)
        .collect();
    assert_eq!(links.len(), 2);
    for id in links {
        assert_eq!(get(home.path(), &format!("/task/{id}")).await?.0, StatusCode::OK);
    }
    Ok(())
}

#[tokio::test]
async fn optional_pool_history_errors_keep_pages_and_show_one_path_free_warning() -> Result<(), Box<dyn Error>> {
    let home = fixture(false)?;
    std::fs::write(home.path().join("history.db"), "not SQLite")?;
    for path in [
        "/fragment/teams-now".to_owned(),
        format!("/team/{TEAM}"),
        "/tasks".to_owned(),
    ] {
        let (status, body) = get(home.path(), &path).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.matches("pool workers: the history cannot be read (").count(), 1);
        assert!(!body.contains(home.path().to_str().ok_or("non-UTF-8 path")?));
    }
    Ok(())
}

#[tokio::test]
async fn round_story_history_errors_still_return_503_without_a_local_path() -> Result<(), Box<dyn Error>> {
    let home = fixture(false)?;
    std::fs::write(home.path().join("history.db"), "not SQLite")?;
    let (status, body) = get(home.path(), &format!("/round/{ROUND}")).await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(!body.contains(home.path().to_str().ok_or("non-UTF-8 path")?));
    Ok(())
}

/// Adds a worker history row with independently selected identity and round.
fn extra_worker(home: &Path, task: &str, agent: &str) -> Result<(), Box<dyn Error>> {
    let mut db = HistoryDb::open(&home.join("history.db"), MaxTextBytes::default())?;
    db.write(&[Record::Run(Box::new(RunStart {
        run: "run-20261111-193000-0003".parse()?,
        task: task.parse()?,
        team: TEAM.parse()?,
        at: "2026-11-11T19:01:00Z".parse()?,
        agent: AgentIdentity {
            name: agent.into(),
            tier: Tier::Worker,
            cli: CliKind::Codex,
            model: None,
        },
        role: Role::Worker,
        rounds: vec![ROUND.parse()?],
        why: RunWhy::FirstRun,
        prompt: String::new(),
        worktree: "/work/example".parse()?,
        branch: "agents/pool/request".parse()?,
        session: None,
    }))])?;
    Ok(())
}

#[tokio::test]
async fn round_keeps_its_story_when_only_pool_identity_is_invalid() -> Result<(), Box<dyn Error>> {
    let home = fixture(true)?;
    extra_worker(home.path(), UNKNOWN, "invalid agent name")?;
    let (status, body) = get(home.path(), &format!("/round/{ROUND}")).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.matches("pool workers: the history cannot be read (").count(), 1);
    let story = body
        .split("<pre id=\"story\">")
        .nth(1)
        .ok_or("missing story")?
        .split("</pre>")
        .next()
        .ok_or("missing story end")?;
    assert!(story.contains("pool-qwen"));
    Ok(())
}

#[tokio::test]
async fn pool_tables_label_every_cell_and_color_the_result() -> Result<(), Box<dyn Error>> {
    let home = fixture(true)?;
    for path in [
        format!("/team/{TEAM}"),
        "/tasks".into(),
        format!("/round/{ROUND}"),
        format!("/task/{OLD}"),
    ] {
        let (status, body) = get(home.path(), &path).await?;
        assert_eq!(status, StatusCode::OK);
        let table = body
            .split("<section class=\"pool-workers\">")
            .nth(1)
            .ok_or("missing pool table")?
            .split("</section>")
            .next()
            .ok_or("missing section end")?;
        for label in ["Task", "Role", "Agent", "Started", "Ended", "Result", "Team"] {
            assert!(
                table.contains(&format!("<td data-label=\"{label}\">")),
                "{path}: {label}"
            );
        }
        assert!(table.contains("data-state-word="), "{path}");
    }
    Ok(())
}

#[tokio::test]
async fn teams_now_places_a_pool_worker_only_in_its_own_team() -> Result<(), Box<dyn Error>> {
    let home = fixture(true)?;
    let (status, body) = get(home.path(), "/fragment/teams-now").await?;
    assert_eq!(status, StatusCode::OK);
    let mut teams = 0;
    for block in body.split("<div class=\"team-now\" data-team=\"").skip(1) {
        let (team, content) = block.split_once('"').ok_or("missing team attribute end")?;
        assert_eq!(content.contains(RUNNING), team == TEAM, "{team}");
        teams += 1;
    }
    assert!(teams > 1);
    Ok(())
}

#[tokio::test]
async fn roster_workers_are_not_repeated_as_pool_workers() -> Result<(), Box<dyn Error>> {
    let home = fixture(true)?;
    let roster = "task-20261111-193003-k3x9";
    extra_worker(home.path(), roster, "worker-1")?;
    for path in [
        "/fragment/teams-now".to_owned(),
        format!("/team/{TEAM}"),
        "/tasks".into(),
    ] {
        let (status, body) = get(home.path(), &path).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.matches(&format!("href=\"/task/{roster}\"")).count(), 1, "{path}");
    }
    Ok(())
}

#[tokio::test]
async fn every_same_origin_link_reachable_from_home_avoids_404() -> Result<(), Box<dyn Error>> {
    let home = fixture(true)?;
    std::fs::write(
        home.path().join("agents.toml"),
        "[agents.claude-1]\ncli = \"claude\"\n[agents.codex-1]\ncli = \"codex\"\n[agents.worker-1]\ncli = \"codex\"\n[agents.pool-qwen]\ncli = \"codex\"\n[investigators.inv-opus]\ncli = \"claude\"\n[investigators.inv-codex]\ncli = \"codex\"\n[investigators.inv-gemini]\ncli = \"gemini\"\n[tiers]\nnormal = [\"claude-1\", \"codex-1\"]\nworkers = [\"worker-1\", \"pool-qwen\"]\n",
    )?;
    let mut pending = std::collections::VecDeque::from(["/".to_owned()]);
    let mut visited = std::collections::BTreeSet::new();
    while let Some(path) = pending.pop_front() {
        if !visited.insert(path.clone()) {
            continue;
        }
        assert!(visited.len() <= 1000, "crawl did not terminate");
        let (status, body) = get(home.path(), &path).await?;
        assert_ne!(status, StatusCode::NOT_FOUND, "{path}");
        for attribute in body.split("href=\"").skip(1) {
            let target = attribute.split('"').next().ok_or("unclosed href")?;
            if target.starts_with('/') && !target.starts_with("//") {
                pending.push_back(target.replace("&amp;", "&"));
            }
        }
    }
    assert!(visited.contains(&format!("/task/{RUNNING}")));
    assert!(visited.contains(&format!("/task/{OLD}")));
    assert!(visited.contains(&format!("/round/{ROUND}")));
    assert!(visited.contains("/tasks"));
    Ok(())
}
