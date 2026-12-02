//! The model pages over HTTP, against a temporary home with a configuration and a state written by the test.

use std::error::Error;
use std::net::SocketAddr;

use agent_core::config::AbsolutePath;
use agent_core::decide::limit::Limit;
use agent_core::limit_reading::{LimitReading, LimitWindow};
use agent_core::local_time::Zone;
use agent_core::state::{AccountPause, InvalidTimestamp, ReadingOwner, State, Timestamp};
use agent_runtime::store::Home;
use reqwest::StatusCode;

/// An env value of an account the pages must not show.
const ENV_VALUE: &str = "SECRET-ENV-VALUE";
/// An argument of an agent: its arguments are never shown.
const ARGUMENT: &str = "--secret-argument";

const CONFIG: &str = r#"
[accounts.work]
owner = "ann"
max_runs = 2
hold_at = 0.9

[accounts.work.env]
CLAUDE_CONFIG_DIR = "SECRET-ENV-VALUE"

[agents.ann-claude-1]
cli = "claude"
model = "sonnet"
args = ["--secret-argument"]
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

/// Configuration that includes an opencode agent, for tests that need one.
const CONFIG_WITH_OPENCODE: &str = r#"
[agents.ann-opencode-1]
cli = "opencode"
model = "default"
capabilities = ["os:linux"]

[tiers]
normal = ["ann-opencode-1"]
"#;

/// Configuration with an opencode agent and a claude agent of no account, so that neither has a reading.
const CONFIG_WITH_OPENCODE_AND_CLAUDE: &str = r#"
[agents.ann-opencode-1]
cli = "opencode"
model = "default"
capabilities = ["os:linux"]

[agents.bob-claude-1]
cli = "claude"
model = "sonnet"
capabilities = ["os:linux"]

[tiers]
normal = ["ann-opencode-1", "bob-claude-1"]
"#;

fn at(text: &str) -> Result<Timestamp, InvalidTimestamp> {
    text.parse()
}

/// A solo team whose one task is `n`, of `agent`, in `status`, with its one run started at `started`.
fn solo(n: u32, agent: &str, status: &str, started: &str, worked: u64) -> String {
    let run_state = if status == "running" {
        r#"{"status":"running"}"#.to_owned()
    } else {
        format!(r#"{{"status":"ended","at":"{started}","end":{{"kind":"reported","outcome":"DONE"}}}}"#)
    };
    format!(
        r#"{{"id":"team-20261130-1000{n:02}-t1m1","repo":"toy","created_at":"{started}","merge":"autopilot",
"task_list":"Do it.\n","items":[],"rounds":[],"reviewers":[],"crew":{{"kind":"solo","member":{{
"task":"task-20261130-1000{n:02}-k3x9","agent":{{"tier":"normal","name":"{agent}"}},"status":"{status}",
"lead_worked_secs":{worked},
"runs":[{{"id":"run-20261130-1000{n:02}-r7q2","started_at":"{started}","state":{run_state}}}],"questions":[]}}}}}}"#
    )
}

/// The home of a dashboard: the configuration and a state with 25 finished tasks and a waiting one of `ann-claude-1`, a
/// running task of `codex-1`, the readings of the account, its pause and hold, and the refusal of `ann-claude-1`.
fn home() -> Result<tempfile::TempDir, Box<dyn Error>> {
    let mut teams: Vec<String> = (1..=25)
        .map(|n| {
            solo(
                n,
                "ann-claude-1",
                "done",
                &format!("2026-11-29T10:{n:02}:00Z"),
                if n == 25 { 5400 } else { 0 },
            )
        })
        .collect();
    teams.push(solo(26, "ann-claude-1", "waiting", "2026-11-30T09:00:00Z", 0));
    teams.push(solo(30, "codex-1", "running", "2026-11-30T11:50:00Z", 0));
    let text = format!(r#"{{"schema_version":12,"teams":[{}]}}"#, teams.join(","));
    let mut state = State::from_json(&text)?;
    let work = ReadingOwner::Account("work".parse()?);
    let readings = [
        LimitReading::new(LimitWindow::FiveHour, 0.62, at("2099-01-01T05:00:00Z")?)?,
        LimitReading::new(LimitWindow::SevenDay, 0.1, at("2099-01-05T00:00:00Z")?)?,
    ];
    state.keep_limit_readings(
        &work,
        &readings,
        at("2026-11-30T11:57:00Z")?,
        at("2026-11-30T12:00:00Z")?,
    );
    state.record_account_pause(
        "work".parse()?,
        Some(AccountPause {
            until: at("2099-01-01T10:00:00Z")?,
            reason: Limit::RateLimit,
        }),
    );
    state.record_account_hold("work".parse()?, Some(at("2099-01-01T06:00:00Z")?));
    state.record_refused_until("ann-claude-1".parse()?, Some(at("2099-01-02T08:30:00Z")?));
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

/// The status and body of `path` on the dashboard of a fresh home.
async fn page(path: &str) -> Result<(StatusCode, String), Box<dyn Error>> {
    let directory = home()?;
    let (address, stop, task) = serve(directory.path()).await?;
    let response = reqwest::get(format!("http://{address}{path}")).await?;
    let status = response.status();
    let body = response.text().await?;
    stop.send(()).map_err(|()| "the server stopped early")?;
    task.await??;
    Ok((status, body))
}

/// The markup from the first `start` to the next `end` after it.
fn between<'a>(body: &'a str, start: &str, end: &str) -> Result<&'a str, String> {
    let from = body.find(start).ok_or_else(|| format!("no {start} in the page"))?;
    let rest = body.get(from..).ok_or("the start is not on a character")?;
    let length = rest.find(end).ok_or_else(|| format!("no {end} after {start}"))?;
    rest.get(..length)
        .ok_or_else(|| format!("the end of {start} is not on a character"))
}

fn row<'a>(body: &'a str, agent: &str) -> Result<&'a str, String> {
    between(body, &format!("<tr data-agent=\"{agent}\""), "</tr>")
}

fn section<'a>(body: &'a str, id: &str) -> Result<&'a str, String> {
    between(body, &format!("<section id=\"{id}\""), "</section>")
}

#[tokio::test]
async fn models_lists_every_agent_and_investigator_with_the_running_one_first() -> Result<(), Box<dyn Error>> {
    let (status, body) = page("/models").await?;

    assert_eq!(status, StatusCode::OK);
    let positions = ["codex-1", "ann-claude-1", "ann-inv-opus"]
        .into_iter()
        .map(|name| {
            body.find(&format!("<tr data-agent=\"{name}\""))
                .ok_or_else(|| format!("no row of {name}"))
        })
        .collect::<Result<Vec<usize>, String>>()?;
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{positions:?}");
    assert!(row(&body, "codex-1")?.contains("data-running=\"true\""));
    assert!(row(&body, "ann-claude-1")?.contains("data-running=\"false\""));
    Ok(())
}

#[tokio::test]
async fn a_row_shows_the_cli_model_tier_account_and_what_it_does_now() -> Result<(), Box<dyn Error>> {
    let (_, body) = page("/models").await?;

    let claude = row(&body, "ann-claude-1")?;
    assert!(
        claude.contains("<a href=\"/model/ann-claude-1\">ann-claude-1</a>"),
        "{claude}"
    );
    assert!(claude.contains("<td data-label=\"CLI\">claude</td>"), "{claude}");
    assert!(claude.contains("<td data-label=\"Model\">sonnet</td>"), "{claude}");
    assert!(claude.contains("<td data-label=\"Tier\">normal</td>"), "{claude}");
    assert!(claude.contains("<td data-label=\"Account\">work</td>"), "{claude}");
    assert!(claude.contains("<td data-label=\"Now\">idle</td>"), "{claude}");
    let codex = row(&body, "codex-1")?;
    assert!(
        codex.contains("<a href=\"/task/task-20261130-100030-k3x9\">task-20261130-100030-k3x9</a>"),
        "{codex}"
    );
    assert!(row(&body, "ann-inv-opus")?.contains("<td data-label=\"Tier\">investigator</td>"));
    Ok(())
}

#[tokio::test]
async fn the_limits_line_of_a_row_shows_both_windows() -> Result<(), Box<dyn Error>> {
    let (_, body) = page("/models").await?;

    let limits = between(row(&body, "ann-claude-1")?, "<td data-label=\"Limits\">", "</td>")?;
    assert!(limits.contains("5h 62%"), "{limits}");
    assert!(limits.contains("7d 10%"), "{limits}");
    assert!(row(&body, "codex-1")?.contains("<td data-label=\"Limits\">5h —, 7d —</td>"));
    Ok(())
}

#[tokio::test]
async fn an_opencode_model_without_readings_shows_pay_per_use_on_the_models_page() -> Result<(), Box<dyn Error>> {
    let directory = home_with_config(CONFIG_WITH_OPENCODE)?;
    let (_, body) = page_of(directory.path(), "/models").await?;

    assert!(
        row(&body, "ann-opencode-1")?.contains("<td data-label=\"Limits\">pay per use, no 5h/7d windows</td>"),
        "{}",
        body
    );
    Ok(())
}

#[tokio::test]
async fn an_opencode_model_without_readings_shows_pay_per_use_on_the_model_page() -> Result<(), Box<dyn Error>> {
    let directory = home_with_config(CONFIG_WITH_OPENCODE)?;
    let (_, body) = page_of(directory.path(), "/model/ann-opencode-1").await?;

    let account = section(&body, "model-account")?;
    assert!(
        account.contains("<dd data-field=\"limits\">pay per use, no 5h/7d windows</dd>"),
        "{account}"
    );
    Ok(())
}

#[tokio::test]
async fn a_codex_model_without_readings_still_shows_the_windows_on_the_models_page() -> Result<(), Box<dyn Error>> {
    let (_, body) = page("/models").await?;

    assert!(
        row(&body, "codex-1")?.contains("<td data-label=\"Limits\">5h —, 7d —</td>"),
        "{}",
        body
    );
    Ok(())
}

#[tokio::test]
async fn a_claude_model_without_readings_still_shows_the_windows_on_the_models_page() -> Result<(), Box<dyn Error>> {
    let directory = home_with_config(CONFIG_WITH_OPENCODE_AND_CLAUDE)?;
    let (_, body) = page_of(directory.path(), "/models").await?;

    assert!(
        row(&body, "bob-claude-1")?.contains("<td data-label=\"Limits\">5h —, 7d —</td>"),
        "{}",
        body
    );
    assert!(
        row(&body, "ann-opencode-1")?.contains("<td data-label=\"Limits\">pay per use, no 5h/7d windows</td>"),
        "{}",
        body
    );
    Ok(())
}

#[tokio::test]
async fn no_env_value_and_no_argument_appears_on_either_page() -> Result<(), Box<dyn Error>> {
    for path in ["/models", "/model/ann-claude-1", "/model/ann-inv-opus"] {
        let (status, body) = page(path).await?;

        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(!body.contains(ENV_VALUE), "{path}");
        assert!(!body.contains(ARGUMENT), "{path}");
    }
    Ok(())
}

#[tokio::test]
async fn the_model_page_shows_its_configuration_with_the_names_of_the_env() -> Result<(), Box<dyn Error>> {
    let (_, body) = page("/model/ann-claude-1").await?;

    let config = section(&body, "model-config")?;
    assert!(config.contains("<dd data-field=\"cli\">claude</dd>"), "{config}");
    assert!(config.contains("<dd data-field=\"model\">sonnet</dd>"), "{config}");
    assert!(
        config.contains("<li data-env=\"CLAUDE_CONFIG_DIR\">CLAUDE_CONFIG_DIR</li>"),
        "{config}"
    );
    assert!(
        config.contains("<dd data-field=\"capabilities\">os:linux</dd>"),
        "{config}"
    );
    Ok(())
}

#[tokio::test]
async fn the_model_page_shows_the_account_its_limits_and_any_hold_or_pause() -> Result<(), Box<dyn Error>> {
    let (_, body) = page("/model/ann-claude-1").await?;

    let account = section(&body, "model-account")?;
    assert!(account.contains("<dd data-field=\"account\">work</dd>"), "{account}");
    assert!(account.contains("<dd data-field=\"max_runs\">2</dd>"), "{account}");
    assert!(account.contains("<dd data-field=\"hold_at\">90%</dd>"), "{account}");
    assert!(account.contains("5h 62%") && account.contains("7d 10%"), "{account}");
    assert!(
        account.contains("paused until 2099-01-01T10:00:00Z (rate limit)"),
        "{account}"
    );
    assert!(account.contains("held until 2099-01-01T06:00:00Z"), "{account}");
    Ok(())
}

#[tokio::test]
async fn the_model_page_lists_its_current_task_and_its_last_twenty() -> Result<(), Box<dyn Error>> {
    let (_, body) = page("/model/ann-claude-1").await?;

    let tasks = section(&body, "model-tasks")?;
    assert_eq!(tasks.matches("<tr data-task=").count(), 21, "{tasks}");
    assert!(tasks.contains("<tr data-task=\"task-20261130-100026-k3x9\" data-status=\"waiting\">"));
    assert!(tasks.contains("<a href=\"/task/task-20261130-100026-k3x9\">"));
    assert!(tasks.contains("data-task=\"task-20261130-100006-k3x9\""));
    assert!(!tasks.contains("data-task=\"task-20261130-100005-k3x9\""));
    Ok(())
}

#[tokio::test]
async fn the_model_page_shows_the_shift_worked_and_the_refusal_of_the_provider() -> Result<(), Box<dyn Error>> {
    let (_, body) = page("/model/ann-claude-1").await?;

    assert!(section(&body, "model-shifts")?.contains("1h30m"));
    assert!(section(&body, "model-refusals")?.contains("refused by its provider until 2099-01-02T08:30:00Z"));
    let (_, other) = page("/model/ann-inv-opus").await?;
    assert!(section(&other, "model-refusals")?.contains("not refused"));
    Ok(())
}

#[tokio::test]
async fn an_unknown_name_is_404_with_the_layout() -> Result<(), Box<dyn Error>> {
    assert_eq!(page("/model/ann-claude-1").await?.0, StatusCode::OK);
    for path in ["/model/nobody", "/model/%3Cscript%3E", "/model/work"] {
        let (status, body) = page(path).await?;

        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert!(body.contains("data-page=\"/models\""), "{path}");
        assert!(!body.contains("<script>alert"), "{path}");
    }
    Ok(())
}

#[tokio::test]
async fn every_link_of_the_models_page_that_leads_to_a_model_answers() -> Result<(), Box<dyn Error>> {
    let directory = home()?;
    let (address, stop, task) = serve(directory.path()).await?;
    let body = reqwest::get(format!("http://{address}/models")).await?.text().await?;
    let links: Vec<&str> = body
        .split("href=\"")
        .skip(1)
        .filter_map(|part| part.split('"').next())
        .filter(|link| link.starts_with("/model/"))
        .collect();
    assert_eq!(links.len(), 3, "{links:?}");
    for link in links {
        let status = reqwest::get(format!("http://{address}{link}")).await?.status();
        assert_eq!(status, StatusCode::OK, "{link}");
    }
    stop.send(()).map_err(|()| "the server stopped early")?;
    task.await??;
    Ok(())
}

/// A task of the reviewer `agent`, which works for some time but is no lead, in a team of a solo task of `solo_agent`.
fn team_with_reviewer(n: u32, solo_agent: &str, reviewer: &str, worked: u64) -> String {
    let started = "2026-11-29T10:00:00Z";
    let team = solo(n, solo_agent, "done", started, 0);
    let reviewer_task = format!(
        r#""reviewers":[{{"task":"task-20261129-1000{n:02}-r3v1","agent":{{"tier":"investigator","name":"{reviewer}"}},
"status":"done","lead_worked_secs":{worked},"runs":[{{"id":"run-20261129-1000{n:02}-r3v1","started_at":"{started}",
"state":{{"status":"ended","at":"{started}","end":{{"kind":"reported","outcome":"DONE"}}}}}}],"questions":[]}}]"#
    );
    team.replacen(r#""reviewers":[]"#, &reviewer_task, 1)
}

/// The home of a dashboard whose state is `teams`, after `edit` changed it.
fn home_built(
    teams: &[String],
    edit: impl FnOnce(&mut State) -> Result<(), Box<dyn Error>>,
) -> Result<tempfile::TempDir, Box<dyn Error>> {
    let text = format!(r#"{{"schema_version":12,"teams":[{}]}}"#, teams.join(","));
    let mut state = State::from_json(&text)?;
    edit(&mut state)?;
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("agents.toml"), CONFIG)?;
    std::fs::write(directory.path().join("state.json"), state.to_json()?)?;
    Ok(directory)
}

/// A home with `config` as `agents.toml` and a state that holds one done task of the first normal-tier agent.
fn home_with_config(config: &str) -> Result<tempfile::TempDir, Box<dyn Error>> {
    let teams = [solo(1, "ann-opencode-1", "done", "2026-11-29T10:00:00Z", 0)];
    let text = format!(r#"{{"schema_version":12,"teams":[{}]}}"#, teams.join(","));
    let state = State::from_json(&text)?;
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("agents.toml"), config)?;
    std::fs::write(directory.path().join("state.json"), state.to_json()?)?;
    Ok(directory)
}

/// The status and body of `path` on the dashboard of `directory`.
async fn page_of(directory: &std::path::Path, path: &str) -> Result<(StatusCode, String), Box<dyn Error>> {
    let (address, stop, task) = serve(directory).await?;
    let response = reqwest::get(format!("http://{address}{path}")).await?;
    let status = response.status();
    let body = response.text().await?;
    stop.send(()).map_err(|()| "the server stopped early")?;
    task.await??;
    Ok((status, body))
}

#[tokio::test]
async fn a_pause_a_hold_and_a_refusal_that_are_over_are_not_shown() -> Result<(), Box<dyn Error>> {
    let teams = [solo(1, "ann-claude-1", "done", "2026-11-29T10:00:00Z", 0)];
    let directory = home_built(&teams, |state| {
        state.record_account_pause(
            "work".parse()?,
            Some(AccountPause {
                until: at("2000-01-01T10:00:00Z")?,
                reason: Limit::RateLimit,
            }),
        );
        state.record_account_hold("work".parse()?, Some(at("2000-01-01T06:00:00Z")?));
        state.record_refused_until("ann-claude-1".parse()?, Some(at("2000-01-02T08:30:00Z")?));
        Ok(())
    })?;

    let (status, body) = page_of(directory.path(), "/model/ann-claude-1").await?;

    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("data-field=\"pause\""), "{body}");
    assert!(!body.contains("data-field=\"hold\""), "{body}");
    assert!(section(&body, "model-refusals")?.contains("not refused"), "{body}");
    Ok(())
}

#[tokio::test]
async fn the_task_of_a_reviewer_is_listed_but_its_time_is_no_shift() -> Result<(), Box<dyn Error>> {
    let teams = [team_with_reviewer(1, "ann-claude-1", "ann-inv-opus", 7200)];
    let directory = home_built(&teams, |_| Ok(()))?;

    let (status, body) = page_of(directory.path(), "/model/ann-inv-opus").await?;

    assert_eq!(status, StatusCode::OK);
    let task = "task-20261129-100001-r3v1";
    assert!(
        section(&body, "model-tasks")?.contains(task),
        "the reviewer's task is the model's"
    );
    assert!(
        !section(&body, "model-shifts")?.contains(task),
        "a reviewer works no shift"
    );
    Ok(())
}

#[tokio::test]
async fn a_time_of_the_next_day_is_shown_with_its_date_and_seconds() -> Result<(), Box<dyn Error>> {
    let now = time::UtcDateTime::now();
    let stamp = |hours: i64| -> Result<(Timestamp, String), Box<dyn Error>> {
        let moment = Timestamp::from_utc(now + time::Duration::hours(hours))?;
        Ok((moment, Zone::Utc.stamp(moment)))
    };
    let (pause, pause_text) = stamp(30)?;
    let (hold, hold_text) = stamp(36)?;
    let (refusal, refusal_text) = stamp(40)?;
    let teams = [solo(1, "ann-claude-1", "done", "2026-11-29T10:00:00Z", 0)];
    let directory = home_built(&teams, |state| {
        state.record_account_pause(
            "work".parse()?,
            Some(AccountPause {
                until: pause,
                reason: Limit::RateLimit,
            }),
        );
        state.record_account_hold("work".parse()?, Some(hold));
        state.record_refused_until("ann-claude-1".parse()?, Some(refusal));
        Ok(())
    })?;

    let (_, body) = page_of(directory.path(), "/model/ann-claude-1").await?;

    assert!(
        body.contains(&format!("paused until {pause_text} (rate limit)")),
        "{body}"
    );
    assert!(body.contains(&format!("held until {hold_text}")), "{body}");
    assert!(
        body.contains(&format!("refused by its provider until {refusal_text}")),
        "{body}"
    );
    Ok(())
}

#[tokio::test]
async fn an_agent_with_no_capabilities_says_none() -> Result<(), Box<dyn Error>> {
    let (_, body) = page("/model/codex-1").await?;

    assert!(
        section(&body, "model-config")?.contains("<dd data-field=\"capabilities\">none</dd>"),
        "{body}"
    );
    Ok(())
}

#[tokio::test]
async fn a_state_that_cannot_be_read_gives_a_503_that_names_no_path() -> Result<(), Box<dyn Error>> {
    for broken in ["unreadable", "malformed"] {
        let directory = home()?;
        let state_file = directory.path().join("state.json");
        std::fs::remove_file(&state_file)?;
        if broken == "unreadable" {
            std::fs::create_dir(&state_file)?;
        } else {
            std::fs::write(&state_file, "{ this is not a state")?;
        }
        let home_path = directory.path().to_str().ok_or("home is not UTF-8")?;

        for path in ["/models", "/model/ann-claude-1"] {
            let (status, body) = page_of(directory.path(), path).await?;

            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{broken} {path}");
            assert!(!body.contains(home_path), "{broken} {path}: {body}");
            assert!(!body.contains("state.json"), "{broken} {path}: {body}");
        }
    }
    Ok(())
}
