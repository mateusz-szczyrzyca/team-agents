//! Round and team pages state the worker time of an open round's coding runs.

use std::error::Error;
use std::path::Path;
use std::time::Duration;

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

/// The team with the open round of the fixture.
const TEAM: &str = "team-20261111-193000-a1b2";
/// The open round of the fixture.
const ROUND: &str = "round-20261111-193900-p7w3";
/// The worker-time line expected of the member + worker history: 40m member + 8m worker = 48m total.
const WORKER_TIME: &str = "Worker time: 8m of 48m (16%)";
/// Upper bound for one HTTP request so a stuck server fails the test instead of hanging it.
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// Creates state from the fixture and history with an opening of the round plus the given runs.
fn fixture(runs: &[Record]) -> Result<tempfile::TempDir, Box<dyn Error>> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("state.json"),
        include_str!("fixtures/state-teams.json"),
    )?;
    let mut db = HistoryDb::open(&home.path().join("history.db"), MaxTextBytes::default())?;
    let opening = Record::Round(Box::new(RoundOpening {
        round: ROUND.parse()?,
        team: TEAM.parse()?,
        at: "2026-11-11T18:00:00Z".parse()?,
        subject: RoundSubject::Brief("A team round".into()),
    }));
    let mut records = Vec::with_capacity(runs.len() + 1);
    records.push(opening);
    records.extend_from_slice(runs);
    db.write(&records)?;
    Ok(home)
}

/// A completed `RunStart` at `start` and its ended run at `end`, in the given rounds.
fn completed_run(
    run: &str,
    start: &str,
    end: &str,
    tier: Tier,
    role: Role,
    rounds: &[&str],
) -> Result<Vec<Record>, Box<dyn Error>> {
    let run: agent_core::ids::RunId = run.parse()?;
    let rounds = rounds.iter().map(|r| r.parse()).collect::<Result<Vec<_>, _>>()?;
    Ok(vec![
        Record::Run(Box::new(RunStart {
            run: run.clone(),
            task: "task-20261111-193000-0001".parse()?,
            team: TEAM.parse()?,
            at: start.parse()?,
            agent: AgentIdentity {
                name: "pool-worker".into(),
                tier,
                cli: CliKind::Codex,
                model: None,
            },
            role,
            rounds,
            why: RunWhy::FirstRun,
            prompt: String::new(),
            worktree: "/work/example".parse()?,
            branch: "agents/pool/request".parse()?,
            session: None,
        })),
        Record::RunEnd(Box::new(RunEndRecord {
            run,
            at: end.parse()?,
            end: RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
            final_message: None,
        })),
    ])
}

/// History of the open round: a completed 40-minute member run plus a completed 8-minute worker run.
fn member_and_worker() -> Result<Vec<Record>, Box<dyn Error>> {
    let mut records = completed_run(
        "run-20261111-200000-0001",
        "2026-11-11T18:00:00Z",
        "2026-11-11T18:40:00Z",
        Tier::Normal,
        Role::Member,
        &[ROUND],
    )?;
    records.extend(completed_run(
        "run-20261111-200000-0002",
        "2026-11-11T18:45:00Z",
        "2026-11-11T18:53:00Z",
        Tier::Worker,
        Role::Worker,
        &[ROUND],
    )?);
    Ok(records)
}

/// Requests one page with a bounded timeout and joins the server even when the HTTP operation fails.
async fn get(home: &Path, path: &str) -> Result<(StatusCode, String), Box<dyn Error>> {
    let root: AbsolutePath = home.to_str().ok_or("non-UTF-8 temporary path")?.parse()?;
    let router = agent_web::server::router_for(Home::new(&root), agent_core::local_time::Zone::Utc);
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
        let client = reqwest::Client::builder().timeout(HTTP_TIMEOUT).build()?;
        let response = client.get(format!("http://{address}{path}")).send().await?;
        Ok::<_, Box<dyn Error>>((response.status(), response.text().await?))
    }
    .await;
    stop.send(()).map_err(|()| "test server stopped early")?;
    server.await??;
    answer
}

#[tokio::test]
async fn round_page_shows_worker_time() -> Result<(), Box<dyn Error>> {
    let home = fixture(&member_and_worker()?)?;
    let (status, body) = get(home.path(), &format!("/round/{ROUND}")).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.matches(WORKER_TIME).count(), 1);
    let worker_time = body.find(WORKER_TIME).ok_or("missing worker time")?;
    let pool = body.find("<h2>Pool workers</h2>").ok_or("missing pool heading")?;
    assert!(worker_time < pool, "worker time after the pool heading");
    Ok(())
}

#[tokio::test]
async fn round_page_without_coding_runs_shows_no_worker_time() -> Result<(), Box<dyn Error>> {
    let home = fixture(&completed_run(
        "run-20261111-200000-0003",
        "2026-11-11T19:00:00Z",
        "2026-11-11T19:05:00Z",
        Tier::Investigator,
        Role::Reviewer,
        &[ROUND],
    )?)?;
    let (status, body) = get(home.path(), &format!("/round/{ROUND}")).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("Worker time:"));
    Ok(())
}

#[tokio::test]
async fn team_page_shows_worker_time_of_an_open_round() -> Result<(), Box<dyn Error>> {
    let home = fixture(&member_and_worker()?)?;
    let (status, body) = get(home.path(), &format!("/team/{TEAM}")).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.matches(WORKER_TIME).count(), 1);
    // Scope to the Rounds table: the Items table above it also links to the round,
    // so a raw split on the href would match that earlier row.
    let rounds_table = body
        .split("id=\"round-list\"")
        .nth(1)
        .ok_or("no rounds table on the team page")?;
    let row = rounds_table
        .split(&format!("href=\"/round/{ROUND}\""))
        .nth(1)
        .and_then(|rest| {
            let window = rest.char_indices().nth(2000).map_or(rest, |(i, _)| &rest[..i]);
            window.split("</tr>").next()
        })
        .ok_or("no content after the round link")?;
    assert!(row.contains(WORKER_TIME), "{WORKER_TIME} not in the round row");
    Ok(())
}

#[tokio::test]
async fn team_page_without_history_shows_no_worker_time() -> Result<(), Box<dyn Error>> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("state.json"),
        include_str!("fixtures/state-teams.json"),
    )?;
    let (status, body) = get(home.path(), &format!("/team/{TEAM}")).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("Worker time:"));
    Ok(())
}
