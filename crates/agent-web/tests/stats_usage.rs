//! The chart of the input tokens of the first model call on `/stats`, through the public HTTP router.
use agent_core::cli::RunUsage;
use agent_core::config::AbsolutePath;
use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunStart, RunWhy};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::local_time::Zone;
use agent_runtime::history::{HistoryDb, RunUsageRecord, Store};
use agent_runtime::store::Home;
use axum::http::StatusCode;
use std::error::Error;
use std::sync::Arc;

/// What the history holds of a run's usage.
enum Usage {
    /// No usage row.
    None,
    /// A usage row; `None` when the stream showed no first model call.
    Row(Option<u64>),
}

/// One run of the test home.
struct Run {
    /// Start in UTC (RFC 3339).
    at: &'static str,
    /// Role of the run.
    role: Role,
    /// CLI of the run.
    cli: CliKind,
    /// Its usage.
    usage: Usage,
}

/// A coordinator run of Claude at `at` with `usage`.
fn run(at: &'static str, usage: Usage) -> Run {
    Run {
        at,
        role: Role::Coordinator,
        cli: CliKind::Claude,
        usage,
    }
}

/// A member run of Codex at `at` with `usage`.
fn member(at: &'static str, usage: Usage) -> Run {
    Run {
        at,
        role: Role::Member,
        cli: CliKind::Codex,
        usage,
    }
}

/// Serves a home holding `runs` and requests `/stats{query}`, joining the server even when the response fails.
async fn get(runs: &[Run], query: &str) -> Result<(StatusCode, String), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("state.json"), include_str!("fixtures/state-teams.json"))?;
    let root: AbsolutePath = dir.path().to_str().ok_or("non UTF-8 temp path")?.parse()?;
    let home = Home::new(&root);
    let mut db = HistoryDb::open(&home.history_file(), MaxTextBytes::default())?;
    for (n, r) in runs.iter().enumerate() {
        let id: agent_core::ids::RunId = format!("run-20261201-120000-c{n:03}").parse()?;
        db.write(&[Record::Run(Box::new(RunStart {
            run: id.clone(),
            team: "team-20261201-120000-cccc".parse()?,
            task: "task-20261201-120000-cccc".parse()?,
            at: r.at.parse()?,
            agent: AgentIdentity {
                name: "example-agent".into(),
                tier: Tier::Normal,
                cli: r.cli,
                model: None,
            },
            role: r.role,
            rounds: Vec::new(),
            why: RunWhy::Item { item: "2.3".parse()? },
            prompt: "# Prompt\nexample\n".to_owned(),
            worktree: "/tmp/example-worktree".parse()?,
            branch: "example-branch".parse()?,
            session: None,
        }))])?;
        if let Usage::Row(first_context) = r.usage {
            db.write_usage(&[RunUsageRecord {
                run: id,
                usage: RunUsage {
                    first_context,
                    last_context: None,
                    tokens_written: None,
                    cost_usd: None,
                },
            }])?;
        }
    }
    let router = agent_web::server::router_for(home, Zone::Fixed(time::UtcOffset::UTC));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let stop = Arc::new(tokio::sync::Notify::new());
    let stopped = Arc::clone(&stop);
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move { stopped.notified().await })
            .await
    });
    let response = async {
        let response = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()?
            .get(format!("http://{address}/stats{query}"))
            .send()
            .await?;
        Ok::<_, Box<dyn Error>>((response.status(), response.text().await?))
    }
    .await;
    stop.notify_one();
    server.await??;
    response
}

/// The markup of the chart with the HTML id `id`, up to its closing `</section>`.
fn part<'a>(body: &'a str, id: &str) -> Result<&'a str, Box<dyn Error>> {
    let after = body
        .split(&format!("id=\"{id}\""))
        .nth(1)
        .ok_or_else(|| format!("no element with id {id}"))?;
    Ok(after.split("</section>").next().unwrap_or(after))
}

#[tokio::test]
async fn the_chart_averages_the_reported_tokens_of_the_runs_that_have_them() -> Result<(), Box<dyn Error>> {
    let runs = [
        run("2026-12-01T10:00:00Z", Usage::Row(Some(30_000))),
        run("2026-12-01T11:00:00Z", Usage::Row(Some(40_000))),
        run("2026-12-01T12:00:00Z", Usage::None),
    ];

    let (status, body) = get(&runs, "?days=all").await?;

    assert_eq!(status, StatusCode::OK);
    let chart = part(&body, "stats-first-call-tokens")?;
    assert!(chart.contains(
        "<td data-day=\"2026-12-01\" data-role=\"coordinator\" data-value=\"35000\" data-reported=\"2\" data-runs=\"3\">35000 / 2 of 3 runs</td>"
    ));
    assert!(chart.contains(
        "<circle data-day=\"2026-12-01\" data-role=\"coordinator\" data-value=\"35000\" data-reported=\"2\" data-runs=\"3\" cx="
    ));
    assert!(chart.contains("data-series=\"coordinator\" class=\"series-1\""));
    assert_eq!(body.matches("class=\"stats-usage-plot\"").count(), 1);
    assert_eq!(body.matches("class=\"stats-plot\"").count(), 2);
    Ok(())
}

#[tokio::test]
async fn the_title_says_the_tokens_are_measured_by_the_clis() -> Result<(), Box<dyn Error>> {
    let runs = [run("2026-12-01T10:00:00Z", Usage::Row(Some(30_000)))];

    let (_, body) = get(&runs, "?days=all").await?;

    let chart = part(&body, "stats-first-call-tokens")?;
    assert!(chart.contains(
        "Input tokens of the first model call, as the CLIs reported them — average per role (coordinator)</h2>"
    ));
    assert!(body.contains(
        "Measured by the CLIs, not estimated: the context of the first model call may include the CLI's own system prompt and tools."
    ));
    Ok(())
}

#[tokio::test]
async fn a_usage_row_without_a_first_call_counts_as_a_run_without_a_value() -> Result<(), Box<dyn Error>> {
    let runs = [
        run("2026-12-01T10:00:00Z", Usage::Row(Some(30_000))),
        run("2026-12-01T11:00:00Z", Usage::Row(None)),
        run("2026-12-02T10:00:00Z", Usage::Row(None)),
    ];

    let (_, body) = get(&runs, "?days=all").await?;

    let chart = part(&body, "stats-first-call-tokens")?;
    assert!(chart.contains(
        "<td data-day=\"2026-12-01\" data-role=\"coordinator\" data-value=\"30000\" data-reported=\"1\" data-runs=\"2\">30000 / 1 of 2 runs</td>"
    ));
    assert!(chart.contains("<td data-day=\"2026-12-02\" data-role=\"coordinator\"></td>"));
    assert!(!chart.contains("<circle data-day=\"2026-12-02\""));
    Ok(())
}

#[tokio::test]
async fn only_roles_with_a_reported_value_have_a_series() -> Result<(), Box<dyn Error>> {
    let runs = [
        run("2026-12-01T10:00:00Z", Usage::Row(Some(30_000))),
        member("2026-12-01T11:00:00Z", Usage::None),
    ];

    let (_, body) = get(&runs, "?days=all").await?;

    let chart = part(&body, "stats-first-call-tokens")?;
    assert_eq!(chart.matches("<g data-series=").count(), 1);
    assert!(!chart.contains("stats-legend"));
    Ok(())
}

#[tokio::test]
async fn role_and_cli_filters_apply_and_a_role_keeps_its_colour() -> Result<(), Box<dyn Error>> {
    let runs = [
        run("2026-12-01T10:00:00Z", Usage::Row(Some(30_000))),
        member("2026-12-01T11:00:00Z", Usage::Row(Some(10_000))),
    ];

    let (_, all) = get(&runs, "?days=all").await?;
    let (_, members) = get(&runs, "?days=all&role=member").await?;
    let (_, claude) = get(&runs, "?days=all&cli=claude").await?;

    let all = part(&all, "stats-first-call-tokens")?;
    assert!(all.contains("data-series=\"coordinator\" class=\"series-1\""));
    assert!(all.contains("data-series=\"member\" class=\"series-2\""));
    let members = part(&members, "stats-first-call-tokens")?;
    assert!(members.contains("data-series=\"member\" class=\"series-2\""));
    assert!(members.contains("data-value=\"10000\" data-reported=\"1\" data-runs=\"1\">10000 / 1 of 1 run</td>"));
    assert!(!members.contains("data-series=\"coordinator\""));
    let claude = part(&claude, "stats-first-call-tokens")?;
    assert!(claude.contains("data-series=\"coordinator\" class=\"series-1\""));
    assert!(!claude.contains("data-series=\"member\""));
    Ok(())
}

#[tokio::test]
async fn a_range_without_reported_values_says_so() -> Result<(), Box<dyn Error>> {
    let runs = [run("2026-12-01T10:00:00Z", Usage::None)];

    let (_, body) = get(&runs, "?days=all").await?;

    let chart = part(&body, "stats-first-call-tokens")?;
    assert!(chart.contains("<p>No run in this range has a reported value.</p>"));
    assert!(!chart.contains("No runs in this range."));
    Ok(())
}
