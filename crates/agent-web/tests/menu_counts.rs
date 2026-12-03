//! The live menu count badges on every dashboard page and at `/fragment/count/<page>`, over HTTP against a temporary
//! home.

use std::error::Error;
use std::net::SocketAddr;

use agent_core::config::AbsolutePath;
use agent_core::local_time::Zone;
use agent_core::state::State;
use agent_runtime::store::Home;
use reqwest::StatusCode;

/// Minimal configuration so `/models` and the other pages render cleanly.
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

[tiers]
normal = ["ann-claude-1", "ann-codex-1"]
"#;

/// One open team with two running tasks (coordinator and worker, two distinct agents), one stopped member, and one
/// open round; plus one closed team whose running reviewer must not be counted.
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

/// Expected markup for one badge.
fn expected_badge(page: &str, count: usize) -> String {
    if count == 0 {
        format!(
            "<span class=\"count-badge\" id=\"count-{page}\" data-count=\"0\" hidden hx-get=\"/fragment/count/{page}\" hx-trigger=\"load, sse:state\" hx-swap=\"outerHTML\"></span>"
        )
    } else {
        format!(
            "<span class=\"count-badge\" id=\"count-{page}\" data-count=\"{count}\" hx-get=\"/fragment/count/{page}\" hx-trigger=\"load, sse:state\" hx-swap=\"outerHTML\">{count}</span>"
        )
    }
}

#[tokio::test]
async fn every_page_shows_the_six_count_badges_and_keeps_the_questions_badge() -> Result<(), Box<dyn Error>> {
    let directory = home_with_state(FIXTURE_STATE)?;
    let (address, stop, task) = serve(directory.path()).await?;

    let expected = [
        expected_badge("teams", 1),
        expected_badge("tasks", 2),
        expected_badge("rounds", 1),
        expected_badge("models", 2),
        expected_badge("worktrees", 2),
        expected_badge("instances", 1),
    ];

    for path in [
        "/",
        "/teams",
        "/tasks",
        "/rounds",
        "/models",
        "/questions",
        "/worktrees",
        "/instances",
        "/demon-logs",
        "/bus-logs",
        "/info",
    ] {
        let response = reqwest::get(format!("http://{address}{path}")).await?;
        let status = response.status();
        let body = response.text().await?;
        assert!(
            status == StatusCode::OK || (path == "/demon-logs" && status == StatusCode::SERVICE_UNAVAILABLE),
            "unexpected status {status} on {path}"
        );
        for badge in &expected {
            assert!(body.contains(badge), "{path} missing {badge}\nbody: {body}");
        }
        assert!(
            body.contains("id=\"questions-badge\" data-count=\"0\" hidden hx-get=\"/fragment/questions-badge\""),
            "{path} altered questions-badge\nbody: {body}"
        );
    }

    stop.send(()).map_err(|()| "the server stopped early")?;
    task.await??;
    Ok(())
}

#[tokio::test]
async fn empty_state_hides_zero_count_badges_and_shows_instances_one() -> Result<(), Box<dyn Error>> {
    let directory = home_with_state(r#"{"schema_version":12,"teams":[]}"#)?;
    let (address, stop, task) = serve(directory.path()).await?;

    let response = reqwest::get(format!("http://{address}/")).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.text().await?;
    for page in ["teams", "tasks", "rounds", "models", "worktrees"] {
        let badge = expected_badge(page, 0);
        assert!(body.contains(&badge), "missing hidden zero badge {badge}\nbody: {body}");
    }
    let instances = expected_badge("instances", 1);
    assert!(
        body.contains(&instances),
        "missing instances badge {instances}\nbody: {body}"
    );

    stop.send(()).map_err(|()| "the server stopped early")?;
    task.await??;
    Ok(())
}

#[tokio::test]
async fn count_fragment_returns_one_badge_and_404_for_unknown_page() -> Result<(), Box<dyn Error>> {
    let directory = home_with_state(FIXTURE_STATE)?;
    let (address, stop, task) = serve(directory.path()).await?;

    for (page, count) in [
        ("teams", 1),
        ("tasks", 2),
        ("rounds", 1),
        ("models", 2),
        ("worktrees", 2),
        ("instances", 1),
    ] {
        let response = reqwest::get(format!("http://{address}/fragment/count/{page}")).await?;
        assert_eq!(response.status(), StatusCode::OK, "fragment {page}");
        let body = response.text().await?;
        assert_eq!(body, expected_badge(page, count));
        assert!(!body.contains("<html"));
    }

    for unknown in ["unknown", "questions", "info"] {
        let response = reqwest::get(format!("http://{address}/fragment/count/{unknown}")).await?;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "unknown fragment {unknown}");
    }

    stop.send(()).map_err(|()| "the server stopped early")?;
    task.await??;
    Ok(())
}

#[tokio::test]
async fn every_detail_page_shows_the_six_count_badges_of_the_state() -> Result<(), Box<dyn Error>> {
    let directory = home_with_state(FIXTURE_STATE)?;
    let (address, stop, task) = serve(directory.path()).await?;

    let expected = [
        expected_badge("teams", 1),
        expected_badge("tasks", 2),
        expected_badge("rounds", 1),
        expected_badge("models", 2),
        expected_badge("worktrees", 2),
        expected_badge("instances", 1),
    ];

    for path in [
        "/team/team-20261202-100000-open",
        "/task/task-20261202-100001-c001",
        "/round/round-20261202-100100-r001",
        "/model/ann-claude-1",
    ] {
        let response = reqwest::get(format!("http://{address}{path}")).await?;
        let status = response.status();
        let body = response.text().await?;
        assert_eq!(status, StatusCode::OK, "unexpected status on {path}\nbody: {body}");
        for badge in &expected {
            assert!(body.contains(badge), "{path} missing {badge}\nbody: {body}");
        }
    }

    stop.send(()).map_err(|()| "the server stopped early")?;
    task.await??;
    Ok(())
}

/// Expected markup for the badge of a count that cannot be known because the state cannot be read.
fn unknown_badge(page: &str) -> String {
    format!(
        "<span class=\"count-badge\" id=\"count-{page}\" data-count=\"unknown\" title=\"the state cannot be read\" hx-get=\"/fragment/count/{page}\" hx-trigger=\"load, sse:state\" hx-swap=\"outerHTML\">?</span>"
    )
}

#[tokio::test]
async fn an_unreadable_state_shows_unknown_state_counts_and_still_counts_the_instances() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("agents.toml"), CONFIG)?;
    std::fs::write(directory.path().join("state.json"), "{ this is not a state")?;
    let (address, stop, task) = serve(directory.path()).await?;

    let response = reqwest::get(format!("http://{address}/instances")).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.text().await?;
    for page in ["teams", "tasks", "rounds", "models", "worktrees"] {
        let badge = unknown_badge(page);
        assert!(body.contains(&badge), "missing unknown badge {badge}\nbody: {body}");
        assert!(
            !body.contains(&expected_badge(page, 0)),
            "{page} shown as zero although the state cannot be read\nbody: {body}"
        );
    }
    let instances = expected_badge("instances", 1);
    assert!(
        body.contains(&instances),
        "missing instances badge {instances}\nbody: {body}"
    );

    for page in ["teams", "tasks", "rounds", "models", "worktrees"] {
        let response = reqwest::get(format!("http://{address}/fragment/count/{page}")).await?;
        assert_eq!(response.status(), StatusCode::OK, "fragment {page}");
        assert_eq!(response.text().await?, unknown_badge(page));
    }
    let response = reqwest::get(format!("http://{address}/fragment/count/instances")).await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.text().await?, expected_badge("instances", 1));

    stop.send(()).map_err(|()| "the server stopped early")?;
    task.await??;
    Ok(())
}
