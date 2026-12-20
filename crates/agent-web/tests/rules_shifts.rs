//! The dashboard's lead shifts read `[limits] lead_shift_minutes` from each team's repository rules.

use std::error::Error;
use std::net::SocketAddr;

use agent_core::config::AbsolutePath;
use agent_core::local_time::Zone;
use agent_core::state::State;
use agent_runtime::store::Home;
use reqwest::StatusCode;

const CONFIG: &str = r#"
[limits]
lead_shift_minutes = 240

[replacement]
agents = ["ann-claude-1", "ann-codex-1"]

[agents.ann-claude-1]
cli = "claude"
model = "sonnet"
capabilities = ["os:linux"]

[agents.ann-codex-1]
cli = "codex"
model = "gpt-5"
capabilities = ["os:linux"]

[tiers]
normal = ["ann-claude-1", "ann-codex-1"]

[repos.a]
base_branch = "main"
gate = ["true"]

[repos.b]
base_branch = "main"
gate = ["true"]
"#;

/// A solo team of `ann-claude-1` in repository `repo`, whose lead worked `worked_secs` on its task.
fn solo_lead(team: &str, repo: &str, task: &str, round: &str, worked_secs: u64, pr: u32) -> String {
    format!(
        r#"{{"id":"{team}","repo":"{repo}","created_at":"2026-12-02T10:00:00Z","merge":"autopilot",
"task_list":"1. First feature\n[ ] 1.2 The next item\n    Do it.\n","items":[{{"id":"1.2","phase":{{"phase":"done","completion":{{"how":"merged","at":"2026-12-02T10:02:00Z","pr":{{"number":{pr},"branch":"agents/ann-claude-1/item-1-2","opened_at":"2026-12-02T10:01:00Z"}}}}}}}}],
"rounds":[{{"id":"{round}","item":"1.2","opened_at":"2026-12-02T10:01:00Z","state":{{"status":"open"}}}}],
"reviewers":[],"crew":{{"kind":"solo","member":{{"task":"{task}","agent":{{"tier":"normal","name":"ann-claude-1"}},
"status":"waiting","lead_worked_secs":{worked_secs},"runs":[],"questions":[]}}}}}}"#
    )
}

fn home() -> Result<tempfile::TempDir, Box<dyn Error>> {
    let teams = [
        solo_lead(
            "team-20261202-100000-t1m1",
            "a",
            "task-20261202-100000-k3x9",
            "round-20261202-100100-r7q2",
            130 * 60,
            7,
        ),
        solo_lead(
            "team-20261202-100001-t2m2",
            "b",
            "task-20261202-100001-k3y8",
            "round-20261202-100101-r8q3",
            130 * 60,
            8,
        ),
    ];
    let text = format!(r#"{{"schema_version":12,"teams":[{}]}}"#, teams.join(","));
    let state = State::from_json(&text)?;
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("agents.toml"), CONFIG)?;
    std::fs::write(directory.path().join("state.json"), state.to_json()?)?;
    std::fs::create_dir_all(directory.path().join("rules"))?;
    std::fs::write(
        directory.path().join("rules/a.toml"),
        "[limits]\nlead_shift_minutes = 120\n",
    )?;
    Ok(directory)
}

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
                match stopped.await {
                    Ok(()) | Err(tokio::sync::oneshot::error::RecvError { .. }) => {}
                }
            })
            .await
    });
    Ok((address, stop, task))
}

async fn get_from(directory: &std::path::Path, path: &str) -> Result<(StatusCode, String), Box<dyn Error>> {
    let (address, stop, task) = serve(directory).await?;
    let response = reqwest::get(format!("http://{address}{path}")).await?;
    let status = response.status();
    let body = response.text().await?;
    stop.send(()).map_err(|()| "the server stopped early")?;
    task.await??;
    Ok((status, body))
}

#[tokio::test]
async fn current_shifts_fragment_uses_each_teams_repository_shift_limit() -> Result<(), Box<dyn Error>> {
    let directory = home()?;

    let (status, body) = get_from(directory.path(), "/fragment/current-shifts").await?;

    assert_eq!(status, StatusCode::OK);
    assert!(
        body.contains("<li data-shift=\"task-20261202-100000-k3x9\" data-planned=\"true\">"),
        "{body}"
    );
    assert!(body.contains("2h10m of 2h worked"), "{body}");
    assert!(
        body.contains("<li data-shift=\"task-20261202-100001-k3y8\">"),
        "{body}"
    );
    assert!(body.contains("2h10m of 4h worked"), "{body}");
    Ok(())
}

#[tokio::test]
async fn model_page_shows_each_works_repository_shift_limit() -> Result<(), Box<dyn Error>> {
    let directory = home()?;

    let (status, body) = get_from(directory.path(), "/model/ann-claude-1").await?;

    assert_eq!(status, StatusCode::OK);
    let start = body.find("id=\"model-shifts\"").ok_or("missing model-shifts")?;
    let end = body[start..].find("</section>").ok_or("unclosed model-shifts")? + start;
    let shifts = &body[start..end];
    assert!(shifts.contains("2h10m of 2h worked"), "{shifts}");
    assert!(shifts.contains("2h10m of 4h worked"), "{shifts}");
    Ok(())
}
