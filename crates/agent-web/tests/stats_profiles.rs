//! The model section reads closed-round and ended-run history through the public HTTP router.
use agent_core::{
    cli::RunUsage,
    config::AbsolutePath,
    history::{
        AgentIdentity, EventRecord, MaxTextBytes, Record, RoundOpening, RoundSubject, RunEndRecord, RunStart, RunWhy,
    },
    kinds::{CliKind, Role, Tier},
    local_time::Zone,
    state::RunEnd,
    status::RunOutcome,
};
use agent_runtime::{
    history::{HistoryDb, RunUsageRecord, Store},
    store::Home,
};
use std::{error::Error, sync::Arc};

/// Creates a closed round whose run usage arrives after its start day.
fn fixture() -> Result<(tempfile::TempDir, Home), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    std::fs::write(dir.path().join("state.json"), include_str!("fixtures/state-teams.json"))?;
    let root: AbsolutePath = dir.path().to_str().ok_or("non UTF-8 temp path")?.parse()?;
    let home = Home::new(&root);
    let mut db = HistoryDb::open(&home.history_file(), MaxTextBytes::default())?;
    let team: agent_core::ids::TeamId = "team-20261201-120000-cccc".parse()?;
    let round: agent_core::ids::RoundId = "round-20261201-120000-cccc".parse()?;
    db.write(&[Record::Round(Box::new(RoundOpening {
        round: round.clone(),
        team: team.clone(),
        at: "2026-12-01T12:00:00Z".parse()?,
        subject: RoundSubject::Brief("Profile item".to_owned()),
    }))])?;
    for (n, tokens) in [Some(100), Some(300), None].into_iter().enumerate() {
        let run: agent_core::ids::RunId = format!("run-20261201-120000-c{n:03}").parse()?;
        db.write(&[
            Record::Run(Box::new(RunStart {
                run: run.clone(),
                team: team.clone(),
                task: "task-20261201-120000-cccc".parse()?,
                at: "2026-12-01T12:00:00Z".parse()?,
                agent: AgentIdentity {
                    name: "model-a".into(),
                    tier: Tier::Normal,
                    cli: CliKind::Codex,
                    model: None,
                },
                role: Role::Member,
                rounds: vec![round.clone()],
                why: RunWhy::FirstRun,
                prompt: "# Profile\nA profile item\n".to_owned(),
                worktree: "/tmp/example-worktree".parse()?,
                branch: "profile-branch".parse()?,
                session: None,
            })),
            Record::RunEnd(Box::new(RunEndRecord {
                run: run.clone(),
                at: "2026-12-02T00:01:00Z".parse()?,
                end: RunEnd::Reported {
                    outcome: RunOutcome::Done,
                },
                final_message: None,
            })),
        ])?;
        db.write_usage(&[RunUsageRecord {
            run,
            usage: RunUsage {
                tokens_written: tokens,
                first_context: None,
                last_context: None,
                cost_usd: Some(0.5),
            },
        }])?;
    }
    for (at, event) in [
        (
            "2026-12-01T12:40:00Z",
            serde_json::json!({"event":"pull_opened","number":1,"branch":"profile-branch","head":"1".repeat(40),"title":"Draft","body":""}),
        ),
        (
            "2026-12-01T13:00:00Z",
            serde_json::json!({"event":"review_asked","pr":1,"pass":1,"head":"1".repeat(40),"reviewer":"reviewer-a","task":"task-20261201-120000-cccc"}),
        ),
        (
            "2026-12-01T14:30:00Z",
            serde_json::json!({"event":"pull_approved","pr":1}),
        ),
        (
            "2026-12-02T00:02:00Z",
            serde_json::json!({"event":"round_closed","round":round,"end":"merged"}),
        ),
    ] {
        db.write(&[Record::Event(Box::new(EventRecord {
            at: at.parse()?,
            team: team.clone(),
            rounds: vec![round.clone()],
            event: serde_json::from_value(event)?,
        }))])?;
    }
    Ok((dir, home))
}

#[tokio::test]
async fn stats_reads_profiles_and_applies_role_and_cli_filters() -> Result<(), Box<dyn Error>> {
    let (_dir, home) = fixture()?;
    let router = agent_web::server::router_for(home, Zone::Utc);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let stop = Arc::new(tokio::sync::Notify::new());
    let stopped = Arc::clone(&stop);
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move { stopped.notified().await })
            .await
    });
    let result = async {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()?;
        for query in ["days=all", "days=all&role=coordinator", "days=all&cli=claude"] {
            let response = client.get(format!("http://{address}/stats?{query}")).send().await?;
            assert_eq!(response.status(), axum::http::StatusCode::OK);
            let body = response.text().await?;
            let section = body
                .split("id=\"stats-models\"")
                .nth(1)
                .ok_or("missing Models section")?;
            if query == "days=all" {
                assert_eq!(section.matches("<table class=\"profile-table\">").count(), 4);
                assert!(section.contains("200 / 100 <small class=\"profile-cover\">2/3</small>"));
                assert!(section.contains("style=\"width: 100%\""));
                assert!(section.contains("<td>40</td><td>—</td><td>90</td>"));
            } else {
                assert!(section.contains("No runs in this range."));
                assert!(!section.contains("model-a"));
            }
        }
        Ok::<_, Box<dyn Error>>(())
    }
    .await;
    stop.notify_one();
    server.await??;
    result
}
