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
    let row = row_of(&body, "task-20261130-100001-k3x9")?;
    assert!(row.contains("<a href=\"/task/task-20261130-100001-k3x9\">"), "{row}");
    assert!(row.contains("(ann-claude-1, team "), "{row}");
    assert!(row.contains("<a href=\"/team/team-20261130-100001-t1m1\">"), "{row}");
    assert!(row.contains("paused, account work paused until 2099-01-01"), "{row}");
    assert!(!row.contains("paused by the human"), "{row}");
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

    let (status, body) = get_from(directory.path(), "/activity").await?;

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

/// The configuration of [`CONFIG`] with an investigator `ann-inv-opus` of the account `work`.
const CONFIG_WITH_INVESTIGATOR: &str = r#"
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

[investigators.ann-inv-opus]
cli = "claude"
model = "opus"
account = "work"

[tiers]
normal = ["ann-claude-1", "codex-1"]
"#;

/// A home whose `agents.toml` holds `config` (none when `None`), with the teams of `teams` and the state pauses given.
fn home_with(
    config: Option<&str>,
    teams: &[String],
    pause: Option<AccountPause>,
    hold: Option<Timestamp>,
) -> Result<tempfile::TempDir, Box<dyn Error>> {
    let directory = home(false, teams, pause, hold)?;
    if let Some(config) = config {
        std::fs::write(directory.path().join("agents.toml"), config)?;
    }
    Ok(directory)
}

/// A solo team `n` whose lead of `codex-1` has the status `lead_status` after a run that reported `DONE`, and whose
/// one reviewer task of the investigator `reviewer` is paused.
fn team_with_paused_reviewer(n: u32, lead_status: &str, reviewer: &str) -> String {
    let started = "2026-11-30T09:00:00Z";
    format!(
        r#"{{"id":"team-20261130-1100{n:02}-t1m1","repo":"toy","created_at":"2026-11-30T10:00:00Z","merge":"autopilot",
"task_list":"Do it.\n","items":[],"rounds":[],
"reviewers":[{{"task":"task-20261130-1100{n:02}-r3v1","agent":{{"tier":"investigator","name":"{reviewer}"}},
"status":"paused","lead_worked_secs":0,"runs":[],"questions":[]}}],
"crew":{{"kind":"solo","member":{{
"task":"task-20261130-1100{n:02}-k3x9","agent":{{"tier":"normal","name":"codex-1"}},"status":"{lead_status}",
"lead_worked_secs":0,"runs":[{{"id":"run-20261130-1100{n:02}-r7q2","started_at":"{started}","state":{{"status":"ended","at":"{started}","end":{{"kind":"reported","outcome":"DONE"}}}}}}],"questions":[]}}}}}}"#
    )
}

/// The `<li>` of the row named `name` in `body`, from its opening tag to its `</li>`.
fn row_of<'a>(body: &'a str, name: &str) -> Result<&'a str, Box<dyn Error>> {
    let start = body
        .find(&format!("data-name=\"{name}\""))
        .ok_or_else(|| format!("no row {name}: {body}"))?;
    let rest = body.get(start..).ok_or("row start out of the body")?;
    let end = rest
        .find("</li>")
        .ok_or_else(|| format!("row {name} is not closed: {body}"))?;
    Ok(rest.get(..end).ok_or("row end out of the body")?)
}

#[tokio::test]
async fn a_quota_pause_is_listed_with_quota_as_its_reason() -> Result<(), Box<dyn Error>> {
    let pause = Some(AccountPause {
        until: at("2099-01-01T12:00:00Z")?,
        reason: Limit::Quota { reset_in: None },
    });
    let directory = home(true, &[], pause, None)?;

    let body = fragment(directory.path()).await?;

    let row = row_of(&body, "work")?;
    assert!(
        row.contains("account work paused until 2099-01-01T12:00:00Z (quota)"),
        "{row}"
    );
    Ok(())
}

#[tokio::test]
async fn a_hold_that_has_ended_is_not_listed() -> Result<(), Box<dyn Error>> {
    let directory = home(true, &[], None, Some(at("2000-01-01T06:00:00Z")?))?;

    let body = fragment(directory.path()).await?;

    assert!(body.contains("<p>Nothing is paused.</p>"), "{body}");
    assert!(!body.contains("data-pause"), "{body}");
    Ok(())
}

#[tokio::test]
async fn a_hold_is_listed_without_a_configuration() -> Result<(), Box<dyn Error>> {
    let directory = home(false, &[], None, Some(at("2099-01-01T06:00:00Z")?))?;

    let body = fragment(directory.path()).await?;

    assert!(body.contains("<li data-pause=\"hold\" data-name=\"work\">"), "{body}");
    assert!(body.contains("account work held until 2099-01-01T06:00:00Z"), "{body}");
    Ok(())
}

#[tokio::test]
async fn a_paused_task_of_a_held_account_says_its_account_is_paused_until_the_end_of_the_hold()
-> Result<(), Box<dyn Error>> {
    let teams = [paused_solo(5, "ann-claude-1")];
    let directory = home(true, &teams, None, Some(at("2099-01-01T06:00:00Z")?))?;

    let body = fragment(directory.path()).await?;

    let row = row_of(&body, "task-20261130-100005-k3x9")?;
    assert!(
        row.contains("paused, account work paused until 2099-01-01T06:00:00Z"),
        "{row}"
    );
    assert!(!row.contains("paused by the human"), "{row}");
    Ok(())
}

#[tokio::test]
async fn a_paused_task_without_a_configuration_says_its_account_is_not_known() -> Result<(), Box<dyn Error>> {
    let teams = [paused_solo(6, "ann-claude-1")];
    let directory = home(false, &teams, None, None)?;

    let body = fragment(directory.path()).await?;

    let row = row_of(&body, "task-20261130-100006-k3x9")?;
    assert!(row.contains("its account is not known"), "{row}");
    assert!(!row.contains("paused by the human"), "{row}");
    Ok(())
}

#[tokio::test]
async fn an_unreadable_configuration_is_said_without_the_path_of_the_home() -> Result<(), Box<dyn Error>> {
    let directory = home_with(
        Some("[accounts.work\n"),
        &[],
        pause_until("2099-01-01T12:00:00Z")?,
        None,
    )?;

    let body = fragment(directory.path()).await?;

    assert!(body.contains("<p data-reason>"), "{body}");
    let path = directory.path().to_str().ok_or("home is not UTF-8")?;
    assert!(!body.contains(path), "{body}");
    assert!(!body.contains("agents.toml\""), "{body}");
    assert!(body.contains("account work paused until 2099-01-01"), "{body}");
    Ok(())
}

#[tokio::test]
async fn a_paused_reviewer_of_an_open_team_is_listed_with_the_account_of_its_investigator() -> Result<(), Box<dyn Error>>
{
    let teams = [team_with_paused_reviewer(1, "waiting", "ann-inv-opus")];
    let directory = home_with(
        Some(CONFIG_WITH_INVESTIGATOR),
        &teams,
        pause_until("2099-01-01T12:00:00Z")?,
        None,
    )?;

    let body = fragment(directory.path()).await?;

    let row = row_of(&body, "task-20261130-110001-r3v1")?;
    assert!(row.starts_with("data-name=\"task-20261130-110001-r3v1\">"), "{row}");
    assert!(row.contains("<a href=\"/task/task-20261130-110001-r3v1\">"), "{row}");
    assert!(row.contains("(ann-inv-opus, team "), "{row}");
    assert!(row.contains("<a href=\"/team/team-20261130-110001-t1m1\">"), "{row}");
    assert!(
        row.contains("paused, account work paused until 2099-01-01T12:00:00Z"),
        "{row}"
    );
    Ok(())
}

#[tokio::test]
async fn a_paused_reviewer_of_a_closed_team_is_not_listed() -> Result<(), Box<dyn Error>> {
    let teams = [team_with_paused_reviewer(2, "done", "ann-inv-opus")];
    let directory = home_with(Some(CONFIG_WITH_INVESTIGATOR), &teams, None, None)?;

    let body = fragment(directory.path()).await?;

    assert!(!body.contains("task-20261130-110002-r3v1"), "{body}");
    assert!(body.contains("<p>Nothing is paused.</p>"), "{body}");
    Ok(())
}
