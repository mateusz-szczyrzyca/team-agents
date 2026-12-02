//! The lead shifts of the start page over HTTP, against a temporary home with a configuration and a state written by the
//! test.

use std::error::Error;
use std::net::SocketAddr;

use agent_core::config::AbsolutePath;
use agent_core::decide::limit::Limit;
use agent_core::local_time::Zone;
use agent_core::state::{AccountPause, State, Timestamp};
use agent_runtime::clock::SystemClock;
use agent_runtime::store::Home;
use reqwest::StatusCode;

/// The configuration of the home: shifts of 120 minutes, the replacements `ann-claude-1` and `ann-codex-1`, both agents of
/// the account `work`.
const CONFIG: &str = r#"
[limits]
lead_shift_minutes = 120

[replacement]
agents = ["ann-claude-1", "ann-codex-1"]

[accounts.work]
owner = "ann"
max_runs = 2
hold_at = 0.9

[agents.ann-claude-1]
cli = "claude"
model = "sonnet"
account = "work"
capabilities = ["os:linux"]

[agents.ann-codex-1]
cli = "codex"
model = "gpt-5"
account = "work"
capabilities = ["os:linux"]

[tiers]
normal = ["ann-claude-1", "ann-codex-1"]
"#;

/// The task of the lead in the fixtures below.
const LEAD: &str = "task-20261202-100000-k3x9";

/// The time `seconds` before now, as the state writes it.
fn ago(seconds: i64) -> Result<String, Box<dyn Error>> {
    let now = Timestamp::now(&SystemClock)?;
    Ok(Timestamp::from_utc(now.as_utc() - time::Duration::seconds(seconds))?.to_string())
}

/// A solo team of `ann-claude-1` whose task has worked `lead_worked_secs` before its run, and whose run has been going
/// for `running_secs`, with an open pull request, so that a shift is due for it.
fn solo_lead(lead_worked_secs: u64, running_secs: i64) -> Result<String, Box<dyn Error>> {
    let started = ago(running_secs)?;
    Ok(format!(
        r#"{{"id":"team-20261202-100000-t1m1","repo":"toy","created_at":"2026-12-02T10:00:00Z","merge":"autopilot",
"task_list":"1. First feature\n[ ] 1.2 The next item\n    Do it.\n","items":[{{"id":"1.2","phase":{{"phase":"done","completion":{{"how":"merged","at":"2026-12-02T10:02:00Z","pr":{{"number":7,"branch":"agents/ann-claude-1/item-1-2","opened_at":"2026-12-02T10:01:00Z"}}}}}}}}],
"rounds":[{{"id":"round-20261202-100100-r7q2","item":"1.2","opened_at":"2026-12-02T10:01:00Z","state":{{"status":"open"}}}}],
"reviewers":[],"crew":{{"kind":"solo","member":{{"task":"{LEAD}","agent":{{"tier":"normal","name":"ann-claude-1"}},
"status":"running","lead_worked_secs":{lead_worked_secs},"runs":[{{"id":"run-20261202-100000-r7q2","started_at":"{started}",
"rounds":["round-20261202-100100-r7q2"],"state":{{"status":"running"}}}}],"questions":[]}}}}}}"#
    ))
}

/// A team of `ann-claude-1` as coordinator, with `ann-codex-1` as a member that has worked `worked_secs`.
fn team_with_member(worked_secs: u64) -> String {
    format!(
        r#"{{"id":"team-20261202-110000-t1m1","repo":"toy","created_at":"2026-12-02T11:00:00Z","merge":"autopilot",
"task_list":"1. First feature\n[ ] 1.3 The item after it\n    Do it.\n","items":[{{"id":"1.3","phase":{{"phase":"done","completion":{{"how":"merged","at":"2026-12-02T11:02:00Z","pr":{{"number":8,"branch":"agents/ann-claude-1/item-1-3","opened_at":"2026-12-02T11:01:00Z"}}}}}}}}],
"rounds":[{{"id":"round-20261202-110100-r7q2","item":"1.3","opened_at":"2026-12-02T11:01:00Z","state":{{"status":"open"}}}}],
"reviewers":[],"crew":{{"kind":"team","coordinator":{{"task":"task-20261202-110000-c1ab","agent":{{"tier":"normal","name":"ann-claude-1"}},
"status":"waiting","lead_worked_secs":0,"runs":[],"questions":[]}},"members":[{{"task":"task-20261202-110000-m2cd",
"agent":{{"tier":"normal","name":"ann-codex-1"}},"status":"waiting","lead_worked_secs":{worked_secs},"runs":[],"questions":[]}}],"workers":[]}}}}"#
    )
}

/// A home with the configuration `config`, the teams of `teams`, and the account `work` paused when `work_paused`.
fn home(config: &str, teams: &[String], work_paused: bool) -> Result<tempfile::TempDir, Box<dyn Error>> {
    let text = format!(r#"{{"schema_version":12,"teams":[{}]}}"#, teams.join(","));
    let mut state = State::from_json(&text)?;
    if work_paused {
        state.record_account_pause(
            "work".parse()?,
            Some(AccountPause {
                until: "2099-01-01T12:00:00Z".parse()?,
                reason: Limit::RateLimit,
            }),
        );
    }
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("agents.toml"), config)?;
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

/// The block of the shifts, as htmx asks for it after an `sse:tick` event.
async fn fragment(directory: &std::path::Path) -> Result<String, Box<dyn Error>> {
    let (status, body) = get_from(directory, "/fragment/current-shifts").await?;
    assert_eq!(status, StatusCode::OK);
    Ok(body)
}

#[tokio::test]
async fn a_lead_thirty_minutes_into_its_shift_has_a_row_without_a_plan() -> Result<(), Box<dyn Error>> {
    let directory = home(CONFIG, &[solo_lead(0, 30 * 60)?], false)?;

    let body = fragment(directory.path()).await?;

    assert!(body.contains(&format!("<li data-shift=\"{LEAD}\">")), "{body}");
    assert!(
        body.contains("<a href=\"/model/ann-claude-1\">ann-claude-1</a> leads"),
        "{body}"
    );
    assert!(body.contains("30m of 2h worked"), "{body}");
    assert!(!body.contains("planned"), "{body}");
    assert!(!body.contains("data-planned"), "{body}");
    Ok(())
}

#[tokio::test]
async fn a_lead_due_within_ten_minutes_names_the_hand_over_and_its_target() -> Result<(), Box<dyn Error>> {
    let directory = home(CONFIG, &[solo_lead(0, 115 * 60)?], false)?;

    let body = fragment(directory.path()).await?;

    assert!(
        body.contains(&format!("<li data-shift=\"{LEAD}\" data-planned=\"true\">")),
        "{body}"
    );
    assert!(body.contains("1h55m of 2h worked"), "{body}");
    assert!(body.contains("planned: hands over at "), "{body}");
    assert!(
        body.contains("to <a href=\"/model/ann-codex-1\">ann-codex-1</a>"),
        "{body}"
    );
    Ok(())
}

#[tokio::test]
async fn a_lead_due_within_ten_minutes_with_every_other_agent_busy_says_no_free_agent() -> Result<(), Box<dyn Error>> {
    let directory = home(CONFIG, &[solo_lead(0, 115 * 60)?], true)?;

    let body = fragment(directory.path()).await?;

    assert!(
        body.contains(&format!("<li data-shift=\"{LEAD}\" data-planned=\"true\">")),
        "{body}"
    );
    assert!(body.contains("planned: no free agent"), "{body}");
    assert!(!body.contains("hands over at"), "{body}");
    Ok(())
}

#[tokio::test]
async fn a_zero_shift_limit_says_that_shifts_are_off() -> Result<(), Box<dyn Error>> {
    let config = CONFIG.replace("lead_shift_minutes = 120", "lead_shift_minutes = 0");
    let directory = home(&config, &[solo_lead(0, 115 * 60)?], false)?;

    let body = fragment(directory.path()).await?;

    assert!(body.contains("Shifts are off (lead_shift_minutes = 0)."), "{body}");
    assert!(!body.contains("data-shift"), "{body}");
    Ok(())
}

#[tokio::test]
async fn a_member_of_a_team_has_no_row() -> Result<(), Box<dyn Error>> {
    let directory = home(CONFIG, &[team_with_member(115 * 60)], false)?;

    let body = fragment(directory.path()).await?;

    assert!(!body.contains("task-20261202-110000-m2cd"), "{body}");
    assert!(body.contains("<li data-shift=\"task-20261202-110000-c1ab\">"), "{body}");
    Ok(())
}

#[tokio::test]
async fn no_lead_at_all_says_no_lead_is_working() -> Result<(), Box<dyn Error>> {
    let directory = home(CONFIG, &[], false)?;

    let body = fragment(directory.path()).await?;

    assert!(body.contains("<p>No lead is working.</p>"), "{body}");
    Ok(())
}

#[tokio::test]
async fn the_fragment_answers_the_section_alone_with_its_refresh_attributes() -> Result<(), Box<dyn Error>> {
    let directory = home(CONFIG, &[solo_lead(0, 30 * 60)?], false)?;

    let body = fragment(directory.path()).await?;

    assert!(
        body.starts_with(
            "<section id=\"current-shifts\" hx-get=\"/fragment/current-shifts\" hx-trigger=\"sse:tick\" hx-swap=\"outerHTML\"><h2>Current shifts</h2>"
        ),
        "{body}"
    );
    assert!(body.contains(&format!("<li data-shift=\"{LEAD}\">")), "{body}");
    assert!(!body.contains("<html"), "{body}");
    Ok(())
}

#[tokio::test]
async fn the_start_page_places_current_shifts_between_pauses_and_actions() -> Result<(), Box<dyn Error>> {
    let directory = home(CONFIG, &[solo_lead(0, 30 * 60)?], false)?;

    let (status, body) = get_from(directory.path(), "/").await?;

    assert_eq!(status, StatusCode::OK);
    let pauses = body.find("id=\"current-pauses\"").ok_or("missing current-pauses")?;
    let shifts = body.find("id=\"current-shifts\"").ok_or("missing current-shifts")?;
    let actions = body.find("id=\"current-actions\"").ok_or("missing current-actions")?;
    assert!(pauses < shifts, "expected current-pauses before current-shifts: {body}");
    assert!(
        shifts < actions,
        "expected current-shifts before current-actions: {body}"
    );
    Ok(())
}

#[tokio::test]
async fn planned_hand_over_time_uses_the_routers_zone_on_start_page_and_fragment() -> Result<(), Box<dyn Error>> {
    let directory = home(CONFIG, &[solo_lead(0, 115 * 60)?], false)?;

    let (page_status, page_body) = get_from(directory.path(), "/").await?;
    assert_eq!(page_status, StatusCode::OK);
    let fragment_body = fragment(directory.path()).await?;

    for (label, body) in [("/", page_body), ("/fragment/current-shifts", fragment_body)] {
        assert!(
            body.contains("Z to <a href=\"/model/ann-codex-1\">ann-codex-1</a>"),
            "expected UTC timestamp from router zone on {label}: {body}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn an_unreadable_configuration_is_said_without_the_path_of_the_home() -> Result<(), Box<dyn Error>> {
    let directory = home("[limits\n", &[solo_lead(0, 30 * 60)?], false)?;

    let body = fragment(directory.path()).await?;

    assert!(body.contains("<p data-reason>"), "{body}");
    let path = directory.path().to_str().ok_or("home is not UTF-8")?;
    assert!(!body.contains(path), "{body}");
    assert!(body.contains("agents.toml is not a valid configuration"), "{body}");
    Ok(())
}
