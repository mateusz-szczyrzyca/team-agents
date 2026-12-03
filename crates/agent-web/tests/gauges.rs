//! The five gauges at the top of the start page and at `/fragment/gauges`, over HTTP against a temporary home.

use std::error::Error;
use std::net::SocketAddr;

use agent_core::config::AbsolutePath;
use agent_core::local_time::Zone;
use agent_core::state::State;
use agent_runtime::store::Home;
use reqwest::StatusCode;

/// Two agents and one investigator: the scale of the models gauge is 3.
const CONFIG: &str = r#"
[accounts.work]
owner = "ann"
max_runs = 2

[agents.ann-claude-1]
cli = "claude"
model = "sonnet"
account = "work"

[agents.ann-codex-1]
cli = "codex"
model = "gpt-5"
account = "work"

[investigators.ann-inv-opus]
cli = "claude"
model = "opus"

[tiers]
normal = ["ann-claude-1", "ann-codex-1"]
"#;

/// Item 8.1's handler fixture (`tests/menu_counts.rs`): one open team with two running tasks (coordinator and worker,
/// two distinct agents), one stopped member and one open round; plus one closed team whose running reviewer and open
/// round count in no gauge.
const FIXTURE_STATE: &str = r#"{
    "schema_version": 12,
    "teams": [
        {
            "id": "team-20261202-100000-open",
            "repo": "toy",
            "created_at": "2026-12-02T10:00:00Z",
            "merge": "autopilot",
            "task_list": "1. Work\n[ ] 1.1 Item\n    Do it.\n",
            "items": [
                {"id": "1.1", "phase": {"phase": "in_progress", "assignee": "ann-claude-1", "branch": "agents/ann-claude-1/item-1-1"}}
            ],
            "rounds": [
                {"id": "round-20261202-100100-r001", "item": "1.1", "opened_at": "2026-12-02T10:01:00Z", "state": {"status": "open"}}
            ],
            "reviewers": [],
            "crew": {
                "kind": "team",
                "coordinator": {
                    "task": "task-20261202-100001-c001",
                    "agent": {"tier": "normal", "name": "ann-claude-1"},
                    "status": "running",
                    "lead_worked_secs": 0,
                    "runs": [],
                    "questions": []
                },
                "members": [
                    {
                        "task": "task-20261202-100002-m001",
                        "agent": {"tier": "normal", "name": "ann-stopped-1"},
                        "status": "stopped",
                        "lead_worked_secs": 0,
                        "runs": [],
                        "questions": []
                    }
                ],
                "workers": [
                    {
                        "task": "task-20261202-100003-w001",
                        "agent": {"tier": "worker", "name": "ann-codex-1"},
                        "status": "running",
                        "lead_worked_secs": 0,
                        "runs": [],
                        "questions": []
                    }
                ]
            }
        },
        {
            "id": "team-20261202-090000-clos",
            "repo": "toy",
            "created_at": "2026-12-02T09:00:00Z",
            "merge": "autopilot",
            "task_list": "1. Old\n[ ] 1.1 Done\n    Done.\n",
            "items": [
                {"id": "1.1", "phase": {"phase": "done", "completion": {"how": "merged", "at": "2026-12-02T09:30:00Z", "pr": {"number": 5, "branch": "agents/ann/done", "opened_at": "2026-12-02T09:10:00Z"}}}}
            ],
            "rounds": [
                {"id": "round-20261202-090100-r002", "item": "1.1", "opened_at": "2026-12-02T09:01:00Z", "state": {"status": "open"}}
            ],
            "reviewers": [
                {
                    "task": "task-20261202-090009-rev1",
                    "agent": {"tier": "investigator", "name": "rev-agent-1"},
                    "status": "running",
                    "lead_worked_secs": 0,
                    "runs": [],
                    "questions": []
                }
            ],
            "crew": {
                "kind": "solo",
                "member": {
                    "task": "task-20261202-090001-s001",
                    "agent": {"tier": "normal", "name": "ann-old-1"},
                    "status": "done",
                    "lead_worked_secs": 0,
                    "runs": [],
                    "questions": []
                }
            }
        }
    ]
}"#;
/// Creates a temporary home with `CONFIG` and `state_json` (validated via `State::from_json`).
fn home_with_state(state_json: &str) -> Result<tempfile::TempDir, Box<dyn Error>> {
    let state = State::from_json(state_json)?;
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("agents.toml"), CONFIG)?;
    std::fs::write(directory.path().join("state.json"), state.to_json()?)?;
    Ok(directory)
}

/// Serves the dashboard of `directory` on a loopback port until the returned sender fires.
async fn serve(
    directory: &std::path::Path,
) -> Result<
    (
        SocketAddr,
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<std::io::Result<()>>,
    ),
    Box<dyn Error>,
> {
    let root: AbsolutePath = directory.to_str().ok_or("home is not UTF-8")?.parse()?;
    let router = agent_web::server::router_for(Home::new(&root), Zone::Utc);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async {
                // The test sends the shutdown, or drops its sender when it fails: either ends the server.
                match stopped.await {
                    Ok(()) | Err(tokio::sync::oneshot::error::RecvError { .. }) => {}
                }
            })
            .await
    });
    Ok((address, stop, task))
}

/// The opening tag of the gauges section.
const SECTION: &str =
    "<section id=\"gauges\" hx-get=\"/fragment/gauges\" hx-trigger=\"sse:state\" hx-swap=\"outerHTML\">";

/// The opening tag of the gauge of `page` with `value` and `max`.
fn gauge_head(page: &str, value: usize, max: &str) -> String {
    format!("<a class=\"gauge\" href=\"/{page}\" data-gauge=\"{page}\" data-value=\"{value}\" data-max=\"{max}\"")
}

/// The positions of `needles` in `body`, in the order given; `None` for one that is missing.
fn positions(body: &str, needles: &[String]) -> Vec<Option<usize>> {
    needles.iter().map(|needle| body.find(needle.as_str())).collect()
}

#[tokio::test]
async fn the_start_page_shows_five_gauges_above_current_teams() -> Result<(), Box<dyn Error>> {
    let directory = home_with_state(FIXTURE_STATE)?;
    let (address, stop, task) = serve(directory.path()).await?;

    let response = reqwest::get(format!("http://{address}/")).await?;
    let status = response.status();
    let body = response.text().await?;

    assert_eq!(status, StatusCode::OK);
    let main = body.split("<main id=\"dashboard\">").nth(1).ok_or("no main")?;
    let order = positions(
        main,
        &[
            SECTION.to_owned(),
            gauge_head("rounds", 1, "1"),
            gauge_head("teams", 1, "1"),
            gauge_head("tasks", 2, "3"),
            gauge_head("models", 2, "3"),
            gauge_head("worktrees", 2, "3"),
            "</section>".to_owned(),
            "<section id=\"current-teams\"".to_owned(),
        ],
    );
    assert!(order.iter().all(Option::is_some), "{order:?}\nbody: {main}");
    assert!(order.is_sorted(), "{order:?}\nbody: {main}");
    assert_eq!(main.matches("<a class=\"gauge\"").count(), 5, "{main}");
    assert_eq!(main.matches("<svg class=\"gauge-dial\"").count(), 5, "{main}");

    stop.send(()).map_err(|()| "the server stopped early")?;
    task.await??;
    Ok(())
}

#[tokio::test]
async fn no_page_has_a_gauge_in_its_menu() -> Result<(), Box<dyn Error>> {
    let directory = home_with_state(FIXTURE_STATE)?;
    let (address, stop, task) = serve(directory.path()).await?;

    for path in [
        "/",
        "/teams",
        "/tasks",
        "/rounds",
        "/models",
        "/questions",
        "/worktrees",
        "/instances",
        "/bus-logs",
        "/info",
    ] {
        let body = reqwest::get(format!("http://{address}{path}")).await?.text().await?;
        let menu = body
            .split("<nav id=\"menu\"")
            .nth(1)
            .and_then(|rest| rest.split("</nav>").next())
            .ok_or("no menu")?;
        assert!(!menu.contains("gauge"), "{path}: a gauge in the menu: {menu}");
        if path != "/" {
            assert!(!body.contains("id=\"gauges\""), "{path} has the gauges");
        }
    }

    stop.send(()).map_err(|()| "the server stopped early")?;
    task.await??;
    Ok(())
}

#[tokio::test]
async fn the_fragment_answers_the_section_alone() -> Result<(), Box<dyn Error>> {
    let directory = home_with_state(FIXTURE_STATE)?;
    let (address, stop, task) = serve(directory.path()).await?;

    let response = reqwest::get(format!("http://{address}/fragment/gauges")).await?;
    let status = response.status();
    let body = response.text().await?;

    assert_eq!(status, StatusCode::OK);
    assert!(body.starts_with(SECTION), "{body}");
    assert!(body.ends_with("</section>"), "{body}");
    assert_eq!(body.matches("<section").count(), 1, "{body}");
    assert!(body.contains(&gauge_head("worktrees", 2, "3")), "{body}");

    stop.send(()).map_err(|()| "the server stopped early")?;
    task.await??;
    Ok(())
}

#[tokio::test]
async fn without_a_configuration_the_models_scale_is_unknown() -> Result<(), Box<dyn Error>> {
    let directory = home_with_state(FIXTURE_STATE)?;
    std::fs::remove_file(directory.path().join("agents.toml"))?;
    let (address, stop, task) = serve(directory.path()).await?;

    let body = reqwest::get(format!("http://{address}/fragment/gauges"))
        .await?
        .text()
        .await?;

    let expected = format!(
        "{} title=\"the scale is not known: there is no agents.toml\">",
        gauge_head("models", 2, "unknown")
    );
    assert!(body.contains(&expected), "missing {expected}\nbody: {body}");
    assert!(body.contains(&gauge_head("tasks", 2, "3")), "{body}");

    stop.send(()).map_err(|()| "the server stopped early")?;
    task.await??;
    Ok(())
}
