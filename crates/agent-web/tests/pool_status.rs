//! Pool request metadata, availability and history-backed live counts.
use agent_core::config::AbsolutePath;
use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RoundOpening, RoundSubject, RunStart, RunWhy};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_runtime::history::{HistoryDb, Store};
use agent_runtime::store::Home;
use axum::http::StatusCode;
use std::error::Error;
use std::path::Path;
/// Team owning the request.
const TEAM: &str = "team-20261111-193000-a1b2";
/// The member's round.
const ROUND: &str = "round-20261111-193900-p7w3";
/// The history-only worker task.
const TASK: &str = "task-20261111-193000-0001";

/// Configures a fake bus and one running worker outside the state roster.
fn fixture() -> Result<tempfile::TempDir, Box<dyn Error>> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("state.json"),
        include_str!("fixtures/state-teams.json"),
    )?;
    std::fs::write(home.path().join("release"), "")?;
    let bus = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pool-bus.sh");
    std::fs::write(
        home.path().join("agents.toml"),
        format!(
            r#"
[binaries]
agentbus = "{}"
[agents.claude-1]
cli = "claude"
[agents.codex-1]
cli = "codex"
[agents.pool-free]
cli = "codex"
[agents.pool-qwen]
cli = "codex"
[tiers]
normal = ["claude-1", "codex-1"]
workers = ["pool-free", "pool-qwen"]
"#,
            bus.display()
        ),
    )?;
    records(home.path(), "done", None, Some("1.1"))?;
    let mut db = HistoryDb::open(&home.path().join("history.db"), MaxTextBytes::default())?;
    db.write(&[
        Record::Round(Box::new(RoundOpening {
            round: ROUND.parse()?,
            team: TEAM.parse()?,
            at: "2026-11-11T18:00:00Z".parse()?,
            subject: RoundSubject::Brief("Pool work".into()),
        })),
        run(1)?,
    ])?;
    Ok(home)
}

/// Records the exact helper-list response consumed by the fake bus.
fn records(home: &Path, status: &str, verdict: Option<&str>, step: Option<&str>) -> Result<(), Box<dyn Error>> {
    std::fs::write(
        home.join("helpers.json"),
        serde_json::to_vec(&serde_json::json!([{
            "id": 7, "from": "codex-1", "from_task": "task-20261111-193002-k3x9", "repo": "example", "branch": "agents/member/work",
            "status": status, "worker": "pool-qwen", "helper_task": TASK, "step": step, "request": "Implement", "verdict": verdict
        }]))?,
    )?;
    Ok(())
}

/// A unique task and worker run at a fixed time, independent of the test clock.
fn run(index: u16) -> Result<Record, Box<dyn Error>> {
    Ok(Record::Run(Box::new(RunStart {
        run: format!("run-20261111-193000-{index:04}").parse()?,
        task: format!("task-20261111-193000-{index:04}").parse()?,
        team: TEAM.parse()?,
        at: "2026-11-11T19:00:00Z".parse()?,
        agent: AgentIdentity {
            name: "pool-qwen".into(),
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
    })))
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
async fn worker_pages_show_step_and_rating_and_read_bus_once() -> Result<(), Box<dyn Error>> {
    let home = fixture()?;
    for (verdict, expected) in [
        (None, "not rated yet"),
        (Some("used"), "used"),
        (Some("corrected"), "corrected"),
        (Some("discarded"), "discarded"),
    ] {
        records(home.path(), "done", verdict, Some("1.1"))?;
        for path in [
            "/fragment/teams-now".to_owned(),
            format!("/team/{TEAM}"),
            format!("/round/{ROUND}"),
            format!("/task/{TASK}"),
            "/tasks".to_owned(),
        ] {
            std::fs::write(home.path().join("bus-calls"), "")?;
            let (status, body) = get(home.path(), &path).await?;
            assert_eq!(status, StatusCode::OK, "{path}");
            let row = body
                .split("<tr data-role=\"worker\"")
                .skip(1)
                .find(|row| row.split("</tr>").next().is_some_and(|row| row.contains(TASK)))
                .ok_or("worker missing")?
                .split("</tr>")
                .next()
                .ok_or("row end")?;
            assert!(row.contains("step 1.1"), "{path}: {row}");
            assert!(row.contains(expected), "{path}: {row}");
            assert_eq!(
                std::fs::read_to_string(home.path().join("bus-calls"))?,
                "call\n",
                "{path}"
            );
        }
    }
    records(home.path(), "done", None, None)?;
    assert!(
        get(home.path(), &format!("/task/{TASK}"))
            .await?
            .1
            .contains("request #7")
    );
    Ok(())
}

#[tokio::test]
async fn main_page_lists_pool_in_configuration_order_with_free_and_serving_links() -> Result<(), Box<dyn Error>> {
    let home = fixture()?;
    records(home.path(), "running", None, Some("2.1"))?;
    let (status, body) = get(home.path(), "/").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<h2>Pool</h2>"), "Pool block missing");
    let pool = body.split("<h2>Pool</h2>").nth(1).ok_or("Pool block missing")?;
    assert!(pool.find("/model/pool-free") < pool.find("/model/pool-qwen"));
    assert!(pool.contains("free"));
    assert!(pool.contains(&format!("serving <a href=\"/team/{TEAM}\">{TEAM}</a> (step 2.1)")));
    assert_eq!(std::fs::read_to_string(home.path().join("bus-calls"))?, "call\n");
    Ok(())
}

#[tokio::test]
async fn bus_failure_keeps_worker_pages_and_adds_one_warning() -> Result<(), Box<dyn Error>> {
    let home = fixture()?;
    std::fs::write(home.path().join("fail-bus"), "")?;
    for path in [
        "/".to_owned(),
        "/fragment/teams-now".to_owned(),
        format!("/team/{TEAM}"),
        format!("/round/{ROUND}"),
        format!("/task/{TASK}"),
        "/model/pool-qwen".to_owned(),
    ] {
        let (status, body) = get(home.path(), &path).await?;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(body.contains(&format!("/task/{TASK}")), "{path}");
        assert_eq!(body.matches("pool: the bus cannot be read (").count(), 1, "{path}");
    }
    Ok(())
}

#[tokio::test]
async fn worker_model_lists_twenty_newest_tasks_with_team_step_and_rating() -> Result<(), Box<dyn Error>> {
    let home = fixture()?;
    let mut db = HistoryDb::open(&home.path().join("history.db"), MaxTextBytes::default())?;
    for index in 2..=21 {
        db.write(&[run(index)?])?;
    }
    let (status, body) = get(home.path(), "/model/pool-qwen").await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.matches("<tr data-role=\"worker\"").count(), 20);
    assert!(body.contains(&format!("/team/{TEAM}")));
    assert!(body.contains("step 1.1"));
    assert!(body.contains("not rated yet"));
    assert!(!body.contains("/task/task-20261111-193000-0021"));
    Ok(())
}

#[tokio::test]
async fn worker_run_increases_the_task_badge_and_gauge() -> Result<(), Box<dyn Error>> {
    let home = fixture()?;
    let (_, badge) = get(home.path(), "/fragment/count/tasks").await?;
    assert!(badge.contains(">3</span>"), "{badge}");
    let (_, body) = get(home.path(), "/").await?;
    let gauge = body
        .split("data-gauge=\"tasks\"")
        .nth(1)
        .ok_or("task gauge missing")?
        .split("</a>")
        .next()
        .ok_or("gauge end missing")?;
    assert!(gauge.contains(">3</text>"), "{gauge}");
    Ok(())
}
