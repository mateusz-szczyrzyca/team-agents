//! Daily prompt statistics through the public HTTP router.
use agent_core::config::AbsolutePath;
use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunStart, RunWhy};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::local_time::Zone;
use agent_runtime::history::{HistoryDb, Store};
use agent_runtime::store::Home;
use axum::http::StatusCode;
use std::error::Error;
use std::sync::Arc;

/// Writes one prompt without a real CLI or account.
fn write(db: &mut HistoryDb, n: u8, at: &str, role: Role, cli: CliKind, chars: usize) -> Result<(), Box<dyn Error>> {
    db.write(&[Record::Run(Box::new(RunStart {
        run: format!("run-20261203-120000-aaa{n}").parse()?,
        team: "team-20261203-120000-aaaa".parse()?,
        task: "task-20261203-120000-aaaa".parse()?,
        at: at.parse()?,
        agent: AgentIdentity {
            name: "example-agent".into(),
            tier: Tier::Normal,
            cli,
            model: None,
        },
        role,
        rounds: Vec::new(),
        why: RunWhy::Item { item: "2.1".parse()? },
        prompt: "é".repeat(chars),
        worktree: "/tmp/example-worktree".parse()?,
        branch: "example-branch".parse()?,
        session: None,
    }))])?;
    Ok(())
}

/// Requests the real page, joining the server even when the response fails.
async fn get(query: &str) -> Result<(StatusCode, String), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("state.json"), include_str!("fixtures/state-teams.json"))?;
    let root: AbsolutePath = dir.path().to_str().ok_or("non UTF-8 temp path")?.parse()?;
    let home = Home::new(&root);
    let mut db = HistoryDb::open(&home.history_file(), MaxTextBytes::default())?;
    write(
        &mut db,
        1,
        "2026-12-01T22:30:00Z",
        Role::Coordinator,
        CliKind::Claude,
        400,
    )?;
    write(
        &mut db,
        2,
        "2026-12-02T10:00:00Z",
        Role::Coordinator,
        CliKind::Claude,
        800,
    )?;
    write(&mut db, 3, "2026-12-02T22:30:00Z", Role::Member, CliKind::Codex, 100)?;
    let router = agent_web::server::router_for(home, Zone::Fixed(time::UtcOffset::from_hms(2, 0, 0)?));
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

#[tokio::test]
async fn averages_tokens_longest_and_missing_days_are_rendered_separately() -> Result<(), Box<dyn Error>> {
    let (status, body) = get("?days=all").await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.matches("class=\"stats-plot\"").count(), 2);
    let chars = body
        .split("id=\"stats-characters\"")
        .nth(1)
        .unwrap()
        .split("</section>")
        .next()
        .unwrap();
    assert!(chars.contains(
        "data-day=\"2026-12-02\" data-role=\"coordinator\" data-value=\"600\" data-runs=\"2\" data-longest=\"800\""
    ));
    assert!(chars.contains(
        "data-day=\"2026-12-03\" data-role=\"member\" data-value=\"100\" data-runs=\"1\" data-longest=\"100\""
    ));
    assert!(chars.contains("<td data-day=\"2026-12-03\" data-role=\"coordinator\"></td>"));
    assert!(!chars.contains("<circle data-day=\"2026-12-03\" data-role=\"coordinator\""));
    let tokens = body.split("id=\"stats-tokens\"").nth(1).unwrap();
    assert!(tokens.contains(
        "data-day=\"2026-12-02\" data-role=\"coordinator\" data-value=\"150\" data-runs=\"2\" data-longest=\"200\""
    ));
    assert!(body.contains("≈tokens = characters / 4; measured on these prompts: 1 token ≈ 4.3 characters."));
    assert!(body.contains("+02:00"));
    assert!(body.find("data-page=\"/worktrees\"").unwrap() < body.find("data-page=\"/stats\"").unwrap());
    Ok(())
}

#[tokio::test]
async fn role_and_cli_filters_keep_the_original_colour_slot() -> Result<(), Box<dyn Error>> {
    let (_, member) = get("?days=all&role=member").await?;
    assert!(member.contains("data-series=\"member\" class=\"series-2\""));
    assert!(!member.contains("data-series=\"coordinator\""));
    let (_, claude) = get("?days=all&cli=claude").await?;
    assert!(claude.contains("data-series=\"coordinator\" class=\"series-1\""));
    assert!(!claude.contains("data-series=\"member\""));
    Ok(())
}

#[tokio::test]
async fn invalid_filters_name_the_allowed_values() -> Result<(), Box<dyn Error>> {
    for (query, allowed) in [
        ("?days=3x", "7, 14, 30, all"),
        (
            "?role=unknown",
            "coordinator, member, solo, reviewer, worker, investigator",
        ),
        ("?cli=unknown", "claude, codex, gemini, opencode"),
    ] {
        let (status, body) = get(query).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body.contains(allowed));
    }
    Ok(())
}
