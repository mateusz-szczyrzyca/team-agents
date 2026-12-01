//! The teams pages over HTTP, with a temporary home holding the fixture state.

use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_runtime::store::Home;
use agent_web::server::router_with_home;
use axum::http::StatusCode;

/// The fixture state teams, as the daemon wrote them.
const FIXTURE: &str = include_str!("fixtures/state-teams.json");

/// A home holding `state` as its state file, or no state file when `state` is `None`.
fn home(state: Option<&str>) -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    if let Some(state) = state {
        std::fs::write(directory.path().join("state.json"), state)?;
    }
    Ok(directory)
}

/// Requests `path` from a dashboard on `home` through a real loopback listener.
async fn get(home: &tempfile::TempDir, path: &str) -> Result<(StatusCode, String), Box<dyn std::error::Error>> {
    let root = AbsolutePath::from_str(home.path().to_str().ok_or("temp path is not UTF-8")?)?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let stop = std::sync::Arc::new(tokio::sync::Notify::new());
    let stopped = std::sync::Arc::clone(&stop);
    let server = tokio::spawn(async move {
        axum::serve(listener, router_with_home(Home::new(&root)))
            .with_graceful_shutdown(async move { stopped.notified().await })
            .await
    });
    let response = reqwest::get(format!("http://{address}{path}")).await?;
    let status = response.status();
    let body = response.text().await?;
    stop.notify_one();
    server.await??;
    Ok((status, body))
}

#[tokio::test]
async fn the_teams_page_lists_the_teams_of_the_state() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home(Some(FIXTURE))?;
    let (status, body) = get(&directory, "/teams").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("data-team=\"team-20261111-193000-a1b2\""));
    assert!(body.contains("data-team=\"team-20261111-200000-e5f6\""));
    Ok(())
}

#[tokio::test]
async fn a_known_team_is_200_and_an_unknown_one_is_404() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home(Some(FIXTURE))?;
    let (known, body) = get(&directory, "/team/team-20261111-193000-a1b2").await?;
    assert_eq!(known, StatusCode::OK);
    assert!(body.contains("data-team-page=\"team-20261111-193000-a1b2\""));
    let (unknown, body) = get(&directory, "/team/team-20261111-000000-zzzz").await?;
    assert_eq!(unknown, StatusCode::NOT_FOUND);
    assert!(body.contains("data-page=\"/teams\""));
    Ok(())
}

#[tokio::test]
async fn a_home_without_a_state_file_has_an_empty_list() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home(None)?;
    let (status, body) = get(&directory, "/teams").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.contains("data-team="));
    Ok(())
}

#[tokio::test]
async fn the_team_page_links_a_pull_request_to_the_origin_and_marks_a_recorded_draft()
-> Result<(), Box<dyn std::error::Error>> {
    use agent_core::history::{EventRecord, HistoryEvent, MaxTextBytes, Record, RoundOpening, RoundSubject, TeamStart};
    use agent_core::state::{MergeMode, PrNumber};
    use agent_runtime::history::{HistoryDb, Store};
    let directory = home(Some(FIXTURE))?;
    let root = AbsolutePath::from_str(directory.path().to_str().ok_or("temp path is not UTF-8")?)?;
    let store = Home::new(&root);
    let lead = store.worktree_dir(&"team-agents".parse()?, &"task-20261111-193001-k3x9".parse()?);
    std::fs::create_dir_all(&lead)?;
    for args in [
        vec!["init", "--quiet"],
        vec!["remote", "add", "origin", "git@github.com:example/project.git"],
    ] {
        let output = std::process::Command::new("git")
            .current_dir(&lead)
            .args(args)
            .output()?;
        assert!(output.status.success(), "git failed: {:?}", output.stderr);
    }
    let at = "2026-11-11T19:40:00Z".parse()?;
    let team: agent_core::ids::TeamId = "team-20261111-193000-a1b2".parse()?;
    let round: agent_core::ids::RoundId = "round-20261111-193900-p7w3".parse()?;
    let number = PrNumber::new(std::num::NonZeroU32::new(82).ok_or("nonzero PR")?);
    let mut db = HistoryDb::open(&store.history_file(), MaxTextBytes::default())?;
    db.write(&[
        Record::Team(Box::new(TeamStart {
            team: team.clone(),
            at,
            repo: "team-agents".into(),
            base_branch: "main".parse()?,
            merge: MergeMode::NoMerge,
            task_list: "Build the thing.".into(),
            plan: vec![],
        })),
        Record::Round(Box::new(RoundOpening {
            round: round.clone(),
            team: team.clone(),
            at,
            subject: RoundSubject::Brief("Build the thing.".into()),
        })),
        Record::Event(Box::new(EventRecord {
            at,
            team,
            rounds: vec![round],
            event: HistoryEvent::PullOpened {
                number,
                branch: "agents/codex-1/item-1-3".parse()?,
                head: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse()?,
                title: "Work".into(),
                body: "Draft".into(),
            },
        })),
    ])?;
    drop(db);
    let (status, body) = get(&directory, "/team/team-20261111-193000-a1b2").await?;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<a href=\"https://github.com/example/project/pull/82\">PR #82</a> (draft)"));
    assert!(body.contains("<a href=\"https://github.com/example/project/pull/80\">PR #80</a>"));
    assert!(!body.contains("PR #80</a> (draft)"));
    Ok(())
}

/// Each person's optional task plan contributes its first unfinished step, escaped and kept in its row.
#[tokio::test]
async fn the_team_page_shows_each_tasks_first_unfinished_plan_step() -> Result<(), Box<dyn std::error::Error>> {
    let directory = home(Some(FIXTURE))?;
    let root = AbsolutePath::from_str(directory.path().to_str().ok_or("temp path is not UTF-8")?)?;
    let store = Home::new(&root);
    let state = agent_core::state::State::from_json(FIXTURE)?;
    let team = state
        .team(&"team-20261111-193000-a1b2".parse()?)
        .ok_or("fixture team missing")?;
    let people: Vec<_> = team
        .crew()
        .roster()
        .into_iter()
        .map(|(_, member)| member)
        .chain(team.reviewers())
        .collect();
    for (index, member) in people.iter().enumerate() {
        let plan = store
            .worktree_dir(team.repo(), member.task())
            .join(agent_core::plan::PLAN_FILE);
        std::fs::create_dir_all(plan.parent().ok_or("plan parent missing")?)?;
        std::fs::write(
            plan,
            format!("1. Work\n[x] 1.1 Completed only\n[>] 1.2 Inspect <task-{index}> & report\n[ ] 1.3 Later only\n"),
        )?;
    }
    let (status, body) = get(&directory, "/team/team-20261111-193000-a1b2").await?;
    assert_eq!(status, StatusCode::OK);
    for (index, member) in people.iter().enumerate() {
        let marker = format!("<tr data-member=\"{}\"", member.agent().name());
        let row = body
            .split(&marker)
            .nth(1)
            .ok_or("person row missing")?
            .split("</tr>")
            .next()
            .ok_or("person row unfinished")?;
        assert!(
            row.contains(&format!(
                "<td data-label=\"Plan\">1.2 Inspect &lt;task-{index}&gt; &amp; report</td>"
            )),
            "task plan missing for {}: {row}",
            member.task()
        );
        assert!(!row.contains("Completed only"));
        assert!(!row.contains("Later only"));
    }
    assert!(body.contains("<th>Plan</th>"));
    Ok(())
}

#[tokio::test]
async fn an_unreadable_state_is_the_same_503_page_on_the_teams_and_the_rounds_pages()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = home(Some("this is not JSON"))?;
    for path in [
        "/teams",
        "/team/team-20261111-193000-a1b2",
        "/fragment/current-teams",
        "/rounds",
    ] {
        let (status, body) = get(&directory, path).await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert!(body.contains("The data of the harness cannot be read"), "{path}");
        assert!(!body.contains(&directory.path().display().to_string()), "{path}");
    }
    Ok(())
}
