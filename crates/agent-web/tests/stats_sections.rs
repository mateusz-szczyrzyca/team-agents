//! Charts per prompt section on `/stats`, through the public HTTP router.
use agent_core::config::AbsolutePath;
use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunStart, RunWhy};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::local_time::Zone;
use agent_runtime::history::{HistoryDb, Store};
use agent_runtime::store::Home;
use axum::http::StatusCode;
use std::error::Error;
use std::sync::Arc;

/// One run of the test home: when it started, its role and CLI, and its prompt.
struct Run {
    /// Start in UTC (RFC 3339).
    at: &'static str,
    /// Role of the run.
    role: Role,
    /// CLI of the run.
    cli: CliKind,
    /// The whole prompt.
    prompt: String,
}

/// A section `## {name}` of exactly `chars` characters, its heading line included.
fn section(name: &str, chars: usize) -> String {
    let heading = format!("## {name}\n");
    let filler = chars - heading.chars().count() - 1;
    format!("{heading}{}\n", "x".repeat(filler))
}

/// A coordinator run of Claude with `prompt`.
fn run(at: &'static str, prompt: String) -> Run {
    Run {
        at,
        role: Role::Coordinator,
        cli: CliKind::Claude,
        prompt,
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
        db.write(&[Record::Run(Box::new(RunStart {
            run: format!("run-20261201-120000-b{n:03}").parse()?,
            team: "team-20261201-120000-bbbb".parse()?,
            task: "task-20261201-120000-bbbb".parse()?,
            at: r.at.parse()?,
            agent: AgentIdentity {
                name: "example-agent".into(),
                tier: Tier::Normal,
                cli: r.cli,
                model: None,
            },
            role: r.role,
            rounds: Vec::new(),
            why: RunWhy::Item { item: "2.2".parse()? },
            prompt: r.prompt.clone(),
            worktree: "/tmp/example-worktree".parse()?,
            branch: "example-branch".parse()?,
            session: None,
        }))])?;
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

/// The markup of the chart or card with the HTML id `id`, up to its first closing `</section>`.
fn part<'a>(body: &'a str, id: &str) -> Result<&'a str, Box<dyn Error>> {
    let after = body
        .split(&format!("id=\"{id}\""))
        .nth(1)
        .ok_or_else(|| format!("no element with id {id}"))?;
    Ok(after.split("</section>").next().unwrap_or(after))
}

#[tokio::test]
async fn a_section_card_shows_its_daily_average_in_characters_and_tokens() -> Result<(), Box<dyn Error>> {
    let runs = [
        run("2026-12-01T10:00:00Z", section("The plan of steps", 1000)),
        run("2026-12-02T10:00:00Z", section("The plan of steps", 2000)),
    ];

    let (status, body) = get(&runs, "?days=all").await?;

    assert_eq!(status, StatusCode::OK);
    assert!(part(&body, "stats-section-1")?.contains("<h3>The plan of steps</h3>"));
    let chars = part(&body, "stats-section-1-characters")?;
    assert!(chars.contains(
        "<td data-day=\"2026-12-01\" data-section=\"The plan of steps\" data-value=\"1000\" data-runs=\"1\" data-longest=\"1000\">"
    ));
    assert!(chars.contains(
        "<td data-day=\"2026-12-02\" data-section=\"The plan of steps\" data-value=\"2000\" data-runs=\"1\" data-longest=\"2000\">"
    ));
    assert!(chars.contains("data-series=\"The plan of steps\" class=\"series-1\""));
    assert!(!chars.contains("stats-legend"));
    let tokens = part(&body, "stats-section-1-tokens")?;
    assert!(tokens.contains(
        "<td data-day=\"2026-12-01\" data-section=\"The plan of steps\" data-value=\"250\" data-runs=\"1\" data-longest=\"250\">"
    ));
    assert!(tokens.contains(
        "<td data-day=\"2026-12-02\" data-section=\"The plan of steps\" data-value=\"500\" data-runs=\"1\" data-longest=\"500\">"
    ));
    assert_eq!(body.matches("class=\"stats-plot\"").count(), 2);
    assert_eq!(body.matches("class=\"stats-section-plot\"").count(), 4);
    assert!(!body.contains("series-other"));
    Ok(())
}

#[tokio::test]
async fn the_overview_names_the_eight_largest_sections_and_sums_the_rest_as_other() -> Result<(), Box<dyn Error>> {
    let prompt: String = (0..10).map(|i| section(&format!("S{i}"), 1000 - i * 50)).collect();

    let (_, body) = get(&[run("2026-12-01T10:00:00Z", prompt)], "?days=all").await?;

    let chars = part(&body, "stats-sections-characters")?;
    assert_eq!(chars.matches("<g data-series=").count(), 9);
    for (slot, name) in (1..=8).zip(0..8) {
        assert!(chars.contains(&format!("data-series=\"S{name}\" class=\"series-{slot}\"")));
    }
    assert!(!chars.contains("data-series=\"S8\""));
    assert!(!chars.contains("data-series=\"S9\""));
    assert!(chars.contains("data-series=\"Other\" class=\"series-other\""));
    assert!(chars.contains("<circle data-day=\"2026-12-01\" data-section=\"Other\" data-value=\"1150\" cx="));
    assert!(chars.contains("<td data-day=\"2026-12-01\" data-section=\"Other\" data-value=\"1150\">1150</td>"));
    let tokens = part(&body, "stats-sections-tokens")?;
    assert!(tokens.contains("<td data-day=\"2026-12-01\" data-section=\"Other\" data-value=\"288\">288</td>"));
    assert!(tokens.contains(
        "<td data-day=\"2026-12-01\" data-section=\"S0\" data-value=\"250\" data-runs=\"1\" data-longest=\"250\">"
    ));
    Ok(())
}

#[tokio::test]
async fn cards_and_slots_follow_the_total_characters_of_the_range() -> Result<(), Box<dyn Error>> {
    let runs = [
        run("2026-12-01T10:00:00Z", section("Alpha", 300) + &section("Beta", 500)),
        run("2026-12-02T10:00:00Z", section("Alpha", 400) + &section("Gamma", 600)),
    ];

    let (_, body) = get(&runs, "?days=all").await?;

    let alpha = body.find("<h3>Alpha</h3>").unwrap();
    let gamma = body.find("<h3>Gamma</h3>").unwrap();
    let beta = body.find("<h3>Beta</h3>").unwrap();
    assert!(
        alpha < gamma && gamma < beta,
        "cards out of order: {alpha} {gamma} {beta}"
    );
    let overview = part(&body, "stats-sections-characters")?;
    assert!(overview.contains("data-series=\"Alpha\" class=\"series-1\""));
    assert!(overview.contains("data-series=\"Gamma\" class=\"series-2\""));
    assert!(overview.contains("data-series=\"Beta\" class=\"series-3\""));
    Ok(())
}

#[tokio::test]
async fn at_most_twenty_four_cards_are_shown() -> Result<(), Box<dyn Error>> {
    let prompt: String = (0..25).map(|i| section(&format!("N{i:02}"), 100 + i * 10)).collect();

    let (_, body) = get(&[run("2026-12-01T10:00:00Z", prompt)], "?days=all").await?;

    assert_eq!(body.matches("class=\"stats-card\"").count(), 24);
    assert!(body.contains("<h3>N24</h3>"));
    assert!(!body.contains("<h3>N00</h3>"));
    Ok(())
}

#[tokio::test]
async fn role_and_cli_filters_apply_to_the_sections() -> Result<(), Box<dyn Error>> {
    let runs = [
        run("2026-12-01T10:00:00Z", section("Lead notes", 200)),
        Run {
            at: "2026-12-01T11:00:00Z",
            role: Role::Member,
            cli: CliKind::Codex,
            prompt: section("Member notes", 300),
        },
    ];

    let (_, member) = get(&runs, "?days=all&role=member").await?;
    let (_, claude) = get(&runs, "?days=all&cli=claude").await?;

    assert!(member.contains("<h3>Member notes</h3>"));
    assert!(!member.contains("Lead notes"));
    assert!(claude.contains("<h3>Lead notes</h3>"));
    assert!(!claude.contains("Member notes"));
    Ok(())
}

#[tokio::test]
async fn an_overview_with_one_section_names_it_in_its_title_without_a_legend() -> Result<(), Box<dyn Error>> {
    let runs = [run("2026-12-01T10:00:00Z", section("The plan of steps", 1000))];

    let (_, body) = get(&runs, "?days=all").await?;

    let overview = part(&body, "stats-sections-characters")?;
    assert!(overview.contains("Average size of the largest sections — characters: The plan of steps</h2>"));
    assert!(!overview.contains("stats-legend"));
    Ok(())
}

/// A coordinator run of Claude `days_ago` days before the current UTC day, at noon.
fn run_days_ago(days_ago: i64, prompt: String) -> Run {
    let day = time::OffsetDateTime::now_utc().date() - time::Duration::days(days_ago);
    run(format!("{day}T12:00:00Z").leak(), prompt)
}

#[tokio::test]
async fn sections_rank_by_their_total_characters_not_their_longest_run() -> Result<(), Box<dyn Error>> {
    let large: String = (1..=7).map(|i| section(&format!("F{i}"), 1000)).collect();
    let runs = [
        run("2026-12-01T10:00:00Z", large + &section("Once", 500)),
        run("2026-12-01T11:00:00Z", section("Twice", 300)),
        run("2026-12-01T12:00:00Z", section("Twice", 300)),
    ];

    let (_, body) = get(&runs, "?days=all").await?;

    let overview = part(&body, "stats-sections-characters")?;
    assert!(overview.contains("data-series=\"Twice\" class=\"series-8\""));
    assert!(!overview.contains("data-series=\"Once\""));
    assert!(overview.contains("<td data-day=\"2026-12-01\" data-section=\"Other\" data-value=\"500\">500</td>"));
    assert!(part(&body, "stats-section-8")?.contains("<h3>Twice</h3>"));
    assert!(part(&body, "stats-section-9")?.contains("<h3>Once</h3>"));
    Ok(())
}

#[tokio::test]
async fn a_section_plots_its_average_over_the_runs_that_hold_it() -> Result<(), Box<dyn Error>> {
    let runs = [
        run("2026-12-01T10:00:00Z", section("Plan", 1000)),
        run("2026-12-01T11:00:00Z", section("Plan", 2000)),
        run("2026-12-01T12:00:00Z", section("Notes", 400)),
    ];

    let (_, body) = get(&runs, "?days=all").await?;

    assert!(part(&body, "stats-section-1")?.contains("<h3>Plan</h3>"));
    assert!(part(&body, "stats-section-1-characters")?.contains(
        "<td data-day=\"2026-12-01\" data-section=\"Plan\" data-value=\"1500\" data-runs=\"2\" data-longest=\"2000\">"
    ));
    assert!(part(&body, "stats-section-1-tokens")?.contains(
        "<td data-day=\"2026-12-01\" data-section=\"Plan\" data-value=\"375\" data-runs=\"2\" data-longest=\"500\">"
    ));
    assert!(part(&body, "stats-sections-characters")?.contains(
        "<circle data-day=\"2026-12-01\" data-section=\"Plan\" data-value=\"1500\" data-runs=\"2\" data-longest=\"2000\" cx="
    ));
    Ok(())
}

#[tokio::test]
async fn a_day_without_a_section_or_any_folded_section_has_no_dot() -> Result<(), Box<dyn Error>> {
    let full: String = (1..=8).map(|i| section(&format!("S{i}"), 1000)).collect();
    let runs = [
        run("2026-12-01T10:00:00Z", full.clone() + &section("Rare", 100)),
        run("2026-12-02T10:00:00Z", section("S1", 1000)),
        run("2026-12-03T10:00:00Z", full + &section("Rare", 100)),
    ];

    let (_, body) = get(&runs, "?days=all").await?;

    let rare = part(&body, "stats-section-9-characters")?;
    assert!(part(&body, "stats-section-9")?.contains("<h3>Rare</h3>"));
    assert_eq!(rare.matches("<circle ").count(), 2);
    assert!(rare.contains("<td data-day=\"2026-12-02\" data-section=\"Rare\"></td>"));
    let overview = part(&body, "stats-sections-characters")?;
    assert!(overview.contains("<td data-day=\"2026-12-01\" data-section=\"Other\" data-value=\"100\">100</td>"));
    assert!(overview.contains("<td data-day=\"2026-12-02\" data-section=\"Other\"></td>"));
    assert!(!overview.contains("<circle data-day=\"2026-12-02\" data-section=\"Other\""));
    assert!(overview.contains("<circle data-day=\"2026-12-02\" data-section=\"S1\""));
    Ok(())
}

#[tokio::test]
async fn sections_outside_the_days_of_the_range_are_not_ranked() -> Result<(), Box<dyn Error>> {
    let runs = [
        run_days_ago(20, section("Old", 5000)),
        run_days_ago(1, section("Recent", 100)),
    ];

    let (_, body) = get(&runs, "?days=7").await?;

    assert!(part(&body, "stats-section-1")?.contains("<h3>Recent</h3>"));
    assert!(!body.contains("Old"));
    assert!(part(&body, "stats-sections-characters")?.contains("data-series=\"Recent\" class=\"series-1\""));
    Ok(())
}

#[tokio::test]
async fn other_is_the_folded_characters_per_run_holding_one_of_them() -> Result<(), Box<dyn Error>> {
    let named: String = (1..=8).map(|i| section(&format!("S{i}"), 1000)).collect();
    let runs = [
        run("2026-12-01T10:00:00Z", named + &section("F1", 600)),
        run("2026-12-01T11:00:00Z", section("F2", 550)),
        run("2026-12-01T12:00:00Z", section("S1", 1000)),
    ];

    let (_, body) = get(&runs, "?days=all").await?;

    let chars = part(&body, "stats-sections-characters")?;
    assert!(chars.contains("<circle data-day=\"2026-12-01\" data-section=\"Other\" data-value=\"575\" cx="));
    assert!(chars.contains("<td data-day=\"2026-12-01\" data-section=\"Other\" data-value=\"575\">575</td>"));
    let tokens = part(&body, "stats-sections-tokens")?;
    assert!(tokens.contains("<td data-day=\"2026-12-01\" data-section=\"Other\" data-value=\"144\">144</td>"));
    Ok(())
}

#[tokio::test]
async fn a_section_keeps_its_overview_colour_when_a_filter_hides_another() -> Result<(), Box<dyn Error>> {
    let runs = [
        run(
            "2026-12-01T10:00:00Z",
            section("Lead notes", 300) + &section("Shared", 200),
        ),
        Run {
            at: "2026-12-01T11:00:00Z",
            role: Role::Member,
            cli: CliKind::Codex,
            prompt: section("Shared", 50),
        },
    ];

    for query in ["?days=all", "?days=all&role=member", "?days=all&cli=codex"] {
        let (_, body) = get(&runs, query).await?;

        let overview = part(&body, "stats-sections-characters")?;
        assert!(
            overview.contains("data-series=\"Shared\" class=\"series-2\""),
            "{query}: Shared is not in slot 2"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_section_that_a_filter_lifts_into_the_overview_takes_a_free_slot() -> Result<(), Box<dyn Error>> {
    let lead: String = (1..=8).map(|i| section(&format!("A{i}"), 1100 - i * 100)).collect();
    let runs = [
        run("2026-12-01T10:00:00Z", lead),
        Run {
            at: "2026-12-01T11:00:00Z",
            role: Role::Member,
            cli: CliKind::Codex,
            prompt: section("Member notes", 100) + &section("A3", 50),
        },
    ];

    let (_, body) = get(&runs, "?days=all&role=member").await?;

    let overview = part(&body, "stats-sections-characters")?;
    assert!(overview.contains("data-series=\"A3\" class=\"series-3\""));
    assert!(overview.contains("data-series=\"Member notes\" class=\"series-1\""));
    assert_eq!(overview.matches("<g data-series=").count(), 2);
    Ok(())
}
