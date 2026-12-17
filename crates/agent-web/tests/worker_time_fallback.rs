//! The worker-time line needs readable history and open-round coding runs: without either the round and team
//! pages answer 200 and omit it. Characterization and boundary tests for that fallback; the helpers are copies of
//! the ones in `worker_time.rs` (that file and the fixture stay untouched).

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

/// The team of the fixture, with an open and a closed round.
const TEAM: &str = "team-20261111-193000-a1b2";
/// The open round of the fixture team.
const ROUND: &str = "round-20261111-193900-p7w3";
/// The closed round (merged) of the fixture team.
const CLOSED_ROUND: &str = "round-20261111-193005-m4k2";
/// The line the pages must not show in these fallback cases.
const WORKER_TIME: &str = "Worker time:";
/// Upper bound for one HTTP request so a stuck server fails the test instead of hanging it.
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// Creates state from the fixture and history with an opening of `round` plus the given runs.
fn fixture(round: &str, runs: &[Record]) -> Result<tempfile::TempDir, Box<dyn Error>> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("state.json"),
        include_str!("fixtures/state-teams.json"),
    )?;
    let mut db = HistoryDb::open(&home.path().join("history.db"), MaxTextBytes::default())?;
    let opening = Record::Round(Box::new(RoundOpening {
        round: round.parse()?,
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

/// A completed `RunStart` at `start` and its ended run at `end`, of the given tier and role, in the given rounds.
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

/// The team page tolerates a `history.db` that is not a readable SQLite file: 200, no worker-time line.
#[tokio::test]
async fn team_page_with_unreadable_history_omits_worker_time() -> Result<(), Box<dyn Error>> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("state.json"),
        include_str!("fixtures/state-teams.json"),
    )?;
    // Bytes with no SQLite header: the file exists but the history cannot be read.
    std::fs::write(home.path().join("history.db"), b"not an SQLite database")?;
    let (status, body) = get(home.path(), &format!("/team/{TEAM}")).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains(WORKER_TIME), "worker time despite unreadable history");
    Ok(())
}

/// A round whose only run is a reviewer's 40 minutes of the round shows no worker-time line on its page.
#[tokio::test]
async fn round_page_with_only_reviewer_runs_omits_worker_time() -> Result<(), Box<dyn Error>> {
    let runs = completed_run(
        "run-20261111-200000-0004",
        "2026-11-11T18:00:00Z",
        "2026-11-11T18:40:00Z",
        Tier::Investigator,
        Role::Reviewer,
        &[ROUND],
    )?;
    let home = fixture(ROUND, &runs)?;
    let (status, body) = get(home.path(), &format!("/round/{ROUND}")).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains(WORKER_TIME), "worker time for reviewer-only history");
    Ok(())
}

/// Runs tied only to the closed round produce no worker-time line on the team page.
#[tokio::test]
async fn team_page_omits_worker_time_for_closed_round() -> Result<(), Box<dyn Error>> {
    let mut runs = completed_run(
        "run-20261111-200000-0005",
        "2026-11-11T18:00:00Z",
        "2026-11-11T18:40:00Z",
        Tier::Normal,
        Role::Member,
        &[CLOSED_ROUND],
    )?;
    runs.extend(completed_run(
        "run-20261111-200000-0006",
        "2026-11-11T18:45:00Z",
        "2026-11-11T18:53:00Z",
        Tier::Worker,
        Role::Worker,
        &[CLOSED_ROUND],
    )?);
    let home = fixture(CLOSED_ROUND, &runs)?;
    let (status, body) = get(home.path(), &format!("/team/{TEAM}")).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains(WORKER_TIME), "worker time for a closed round");
    Ok(())
}
