//! The pauses of the start page over HTTP, against a temporary home with a configuration and a state written by the test.

use std::error::Error;
use std::net::SocketAddr;

use agent_core::config::AbsolutePath;
use agent_core::decide::limit::Limit;
use agent_core::local_time::Zone;
use agent_core::state::{AccountPause, InvalidTimestamp, State, Timestamp};
use agent_runtime::store::Home;
use reqwest::StatusCode;

/// The configuration of the home: an account `work` with a hold at 90%, an agent `ann-claude-1` of that account, and
/// an agent `codex-1` of no account.
const CONFIG: &str = r#"
[accounts.work]
owner = "ann"
max_runs = 2
hold_at = 0.9

[agents.ann-claude-1]
cli = "claude"
model = "sonnet"
account = "work"
capabilities = ["os:linux"]

[agents.codex-1]
cli = "codex"
model = "gpt-5"

[tiers]
normal = ["ann-claude-1", "codex-1"]
"#;

fn at(text: &str) -> Result<Timestamp, InvalidTimestamp> {
    text.parse()
}

/// A solo team of one task `n` of `agent`, paused, with no run yet: the state of a task the human paused.
fn paused_solo(n: u32, agent: &str) -> String {
    format!(
        r#"{{"id":"team-20261130-1000{n:02}-t1m1","repo":"toy","created_at":"2026-11-30T10:00:00Z","merge":"autopilot",
"task_list":"Do it.\n","items":[],"rounds":[],"reviewers":[],"crew":{{"kind":"solo","member":{{
"task":"task-20261130-1000{n:02}-k3x9","agent":{{"tier":"normal","name":"{agent}"}},"status":"paused",
"lead_worked_secs":0,"runs":[],"questions":[]}}}}}}"#
    )
}

/// A solo team of one task `n` of `agent`, paused, whose one run started at `started`.
fn paused_solo_since(n: u32, agent: &str, started: &str) -> String {
    format!(
        r#"{{"id":"team-20261130-1000{n:02}-t1m1","repo":"toy","created_at":"2026-11-30T10:00:00Z","merge":"autopilot",
"task_list":"Do it.\n","items":[],"rounds":[],"reviewers":[],"crew":{{"kind":"solo","member":{{
"task":"task-20261130-1000{n:02}-k3x9","agent":{{"tier":"normal","name":"{agent}"}},"status":"paused",
"lead_worked_secs":0,"runs":[{{"id":"run-20261130-1000{n:02}-r7q2","started_at":"{started}","state":{{"status":"ended","at":"{started}","end":{{"kind":"reported","outcome":"DONE"}}}}}}],"questions":[]}}}}}}"#
    )
}

/// A home with the configuration (unless `configured` is false), the teams of `teams`, and the state pauses given.
fn home(
    configured: bool,
    teams: &[String],
    pause: Option<AccountPause>,
    hold: Option<Timestamp>,
) -> Result<tempfile::TempDir, Box<dyn Error>> {
    let text = format!(r#"{{"schema_version":12,"teams":[{}]}}"#, teams.join(","));
    let mut state = State::from_json(&text)?;
    state.record_account_pause("work".parse()?, pause);
    state.record_account_hold("work".parse()?, hold);
    let directory = tempfile::tempdir()?;
    if configured {
        std::fs::write(directory.path().join("agents.toml"), CONFIG)?;
    }
    std::fs::write(directory.path().join("state.json"), state.to_json()?)?;
    Ok(directory)
}

/// A rate-limit pause of `work` that ends at `until`.
fn pause_until(until: &str) -> Result<Option<AccountPause>, Box<dyn Error>> {
    Ok(Some(AccountPause {
        until: at(until)?,
        reason: Limit::RateLimit,
    }))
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

/// The status and body of `path` on the dashboard of `directory`.
async fn get_from(directory: &std::path::Path, path: &str) -> Result<(StatusCode, String), Box<dyn Error>> {
    let (address, stop, task) = serve(directory).await?;
    let response = reqwest::get(format!("http://{address}{path}")).await?;
    let status = response.status();
    let body = response.text().await?;
    stop.send(()).map_err(|()| "the server stopped early")?;
    task.await??;
    Ok((status, body))
}

/// The block of the pauses, as htmx asks for it after an `sse:state` event.
async fn fragment(directory: &std::path::Path) -> Result<String, Box<dyn Error>> {
    let (status, body) = get_from(directory, "/fragment/current-pauses").await?;
    assert_eq!(status, StatusCode::OK);
    Ok(body)
}

#[tokio::test]
async fn an_account_pause_in_the_future_is_listed_with_its_reason_and_agents() -> Result<(), Box<dyn Error>> {
    let directory = home(true, &[], pause_until("2099-01-01T12:00:00Z")?, None)?;

    let body = fragment(directory.path()).await?;

    assert!(
        body.contains("<li data-pause=\"account\" data-name=\"work\">"),
        "{body}"
    );
    assert!(body.contains("account work paused until 2099-01-01"), "{body}");
    assert!(body.contains("(rate limit)"), "{body}");
    assert!(
        body.contains("<a href=\"/model/ann-claude-1\">ann-claude-1</a>"),
        "{body}"
    );
    assert!(!body.contains("codex-1"), "{body}");
    Ok(())
}

#[tokio::test]
async fn an_account_pause_in_the_past_is_not_listed() -> Result<(), Box<dyn Error>> {
    let directory = home(true, &[], pause_until("2000-01-01T12:00:00Z")?, None)?;

    let body = fragment(directory.path()).await?;

    assert!(body.contains("<p>Nothing is paused.</p>"), "{body}");
    assert!(!body.contains("data-pause"), "{body}");
    Ok(())
}

#[tokio::test]
async fn a_held_account_is_listed_with_its_hold_at() -> Result<(), Box<dyn Error>> {
    let directory = home(true, &[], None, Some(at("2099-01-01T06:00:00Z")?))?;

    let body = fragment(directory.path()).await?;

    assert!(body.contains("<li data-pause=\"hold\" data-name=\"work\">"), "{body}");
    assert!(body.contains("account work held until 2099-01-01"), "{body}");
    assert!(body.contains("(hold_at 90%)"), "{body}");
    Ok(())
}

#[tokio::test]
async fn a_paused_task_of_a_paused_account_names_the_account() -> Result<(), Box<dyn Error>> {
    let teams = [paused_solo(1, "ann-claude-1")];
    let directory = home(true, &teams, pause_until("2099-01-01T12:00:00Z")?, None)?;

    let body = fragment(directory.path()).await?;

    assert!(
        body.contains("<li data-pause=\"task\" data-name=\"task-20261130-100001-k3x9\">"),
        "{body}"
    );
    assert!(body.contains("(ann-claude-1, team"), "{body}");
    assert!(body.contains("account work paused until 2099-01-01"), "{body}");
    Ok(())
}

#[tokio::test]
async fn a_paused_task_otherwise_says_paused_by_the_human() -> Result<(), Box<dyn Error>> {
    let teams = [paused_solo(2, "codex-1")];
    let directory = home(true, &teams, None, None)?;

    let body = fragment(directory.path()).await?;

    assert!(
        body.contains("<li data-pause=\"task\" data-name=\"task-20261130-100002-k3x9\">"),
        "{body}"
    );
    assert!(body.contains("paused by the human"), "{body}");
    Ok(())
}

#[tokio::test]
async fn a_paused_account_without_a_configuration_is_listed_without_agent_links() -> Result<(), Box<dyn Error>> {
    let directory = home(false, &[], pause_until("2099-01-01T12:00:00Z")?, None)?;

    let body = fragment(directory.path()).await?;

    assert!(body.contains("account work paused until 2099-01-01"), "{body}");
    assert!(!body.contains("/model/"), "{body}");
    Ok(())
}

#[tokio::test]
async fn the_fragment_answers_the_section_alone_with_its_refresh_attributes() -> Result<(), Box<dyn Error>> {
    let directory = home(true, &[], None, None)?;

    let body = fragment(directory.path()).await?;

    assert!(
        body.starts_with(
            "<section id=\"current-pauses\" hx-get=\"/fragment/current-pauses\" hx-trigger=\"sse:state\" hx-swap=\"outerHTML\"><h2>Current pauses</h2>"
        ),
        "{body}"
    );
    assert!(!body.contains("<html"), "{body}");
    assert!(body.contains("<p>Nothing is paused.</p>"), "{body}");
    Ok(())
}

#[tokio::test]
async fn the_start_page_lists_the_pauses_between_the_teams_and_the_actions() -> Result<(), Box<dyn Error>> {
    let directory = home(true, &[], pause_until("2099-01-01T12:00:00Z")?, None)?;

    let (status, body) = get_from(directory.path(), "/").await?;

    assert_eq!(status, StatusCode::OK);
    let teams = body.find("id=\"current-teams\"").ok_or("no current teams")?;
    let pauses = body.find("id=\"current-pauses\"").ok_or("no current pauses")?;
    let actions = body.find("id=\"current-actions\"").ok_or("no current actions")?;
    assert!(teams < pauses && pauses < actions, "{teams} {pauses} {actions}");
    assert!(body.contains("account work paused until 2099-01-01"), "{body}");
    Ok(())
}

#[tokio::test]
async fn paused_tasks_are_listed_newest_first_by_the_start_of_their_last_run() -> Result<(), Box<dyn Error>> {
    let older = paused_solo_since(3, "codex-1", "2026-11-30T09:00:00Z");
    let newer = paused_solo_since(4, "codex-1", "2026-11-30T11:00:00Z");
    let directory = home(true, &[older, newer], None, None)?;

    let body = fragment(directory.path()).await?;

    let newest = body
        .find("data-name=\"task-20261130-100004-k3x9\"")
        .ok_or("the newer task is not listed")?;
    let oldest = body
        .find("data-name=\"task-20261130-100003-k3x9\"")
        .ok_or("the older task is not listed")?;
    assert!(newest < oldest, "{body}");
    Ok(())
}
