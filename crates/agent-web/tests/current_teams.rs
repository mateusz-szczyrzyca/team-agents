//! The dashboard block and its independently requested fragment.

use agent_core::config::AbsolutePath;
use agent_core::state::{Crew, ItemPhase, Member, MergeMode, Participant, State, TaskListText, Team, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::store::Home;
use agent_web::server::router_with_home;

/// The same HTTP request path is used by the page and htmx.
async fn body(home: &Home, path: &str) -> Result<(reqwest::StatusCode, String), Box<dyn std::error::Error>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let stop = std::sync::Arc::new(tokio::sync::Notify::new());
    let stopped = std::sync::Arc::clone(&stop);
    let router = router_with_home(home.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move { stopped.notified().await })
            .await
    });
    let response = reqwest::get(format!("http://{address}{path}")).await?;
    let status = response.status();
    let text = response.text().await?;
    stop.notify_one();
    server.await??;
    Ok((status, text))
}

/// One running holder with a real, unfinished plan in its own worktree.
fn fixture() -> Result<(tempfile::TempDir, Home), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let home = Home::new(
        &directory
            .path()
            .to_str()
            .ok_or("non-UTF-8 temp path")?
            .parse::<AbsolutePath>()?,
    );
    std::fs::write(home.root().join("agents.toml"), "[web]\nlisten = \"127.0.0.1:8787\"\n")?;
    agent_runtime::history::HistoryDb::open(&home.history_file(), agent_core::history::MaxTextBytes::default())?;
    let at: Timestamp = "2026-11-30T12:00:00Z".parse()?;
    let task = "task-20261130-120000-aaaa".parse()?;
    let repo = "example".parse()?;
    let worktree = home.worktree_dir(&repo, &task);
    std::fs::create_dir_all(worktree.join(".agent"))?;
    std::fs::write(
        worktree.join(".agent/plan.md"),
        "Work.\n\n1. Stage\n[x] 1.1 Done\n[-] 1.2 Skipped\n    Not needed.\n[>] 1.3 Write <日本語>\n[ ] 1.4 Later\n",
    )?;
    let mut member = Member::new(task, Participant::Normal("codex-1".parse()?));
    member.transition(TaskStatus::Running)?;
    let mut team = Team::new(
        "team-20261130-120000-aaaa".parse()?,
        repo,
        at,
        MergeMode::NoMerge,
        TaskListText::new("Short desc: Work <日本語>\n\nBuild.\n\n1. Stage\n[ ] 1.1 Work\n".into())?,
        Crew::solo(member)?,
    );
    team.open_round("round-20261130-120000-aaaa".parse()?, Some("1.1".parse()?), at)?;
    team.item_mut("1.1".parse()?)
        .ok_or("missing item")?
        .advance(ItemPhase::InProgress {
            assignee: "codex-1".parse()?,
            branch: "feature".parse()?,
        })?;
    let mut state = State::new();
    state.insert_team(team)?;
    std::fs::write(home.state_file(), state.to_json()?)?;
    Ok((directory, home))
}

#[tokio::test]
async fn dashboard_and_fragment_show_current_teams_and_the_holders_plan() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = fixture()?;
    for path in ["/activity", "/fragment/current-teams"] {
        let (status, html) = body(&home, path).await?;
        assert_eq!(status, reqwest::StatusCode::OK);
        assert!(html.contains("id=\"current-teams\""));
        assert!(html.contains("data-team=\"team-20261130-120000-aaaa\""));
        assert!(html.contains("1.3 Write &lt;日本語&gt;"));
        assert!(!html.contains("1.4 Later"));
        assert_eq!(html.contains("<!doctype html>"), path == "/activity");
    }
    assert!(!home.root().join("state.lock").exists());
    Ok(())
}

#[tokio::test]
async fn dashboard_omits_a_missing_or_invalid_plan() -> Result<(), Box<dyn std::error::Error>> {
    let (_directory, home) = fixture()?;
    let plan = home
        .worktree_dir(&"example".parse()?, &"task-20261130-120000-aaaa".parse()?)
        .join(".agent/plan.md");
    for contents in [Some(vec![0xff]), Some(b"not a plan".to_vec()), None] {
        match contents {
            Some(contents) => std::fs::write(&plan, contents)?,
            None => std::fs::remove_file(&plan)?,
        }
        let (status, html) = body(&home, "/fragment/current-teams").await?;
        assert_eq!(status, reqwest::StatusCode::OK);
        assert!(html.contains("item 1.1"));
        assert!(!html.contains("Write"));
    }
    Ok(())
}

#[tokio::test]
async fn dashboard_uses_local_origin_and_recorded_draft_events() -> Result<(), Box<dyn std::error::Error>> {
    use agent_core::history::{EventRecord, HistoryEvent, MaxTextBytes, Record, RoundOpening, RoundSubject, TeamStart};
    use agent_core::state::{PrNumber, PullRequest};
    use agent_runtime::history::{HistoryDb, Store};
    let (_directory, home) = fixture()?;
    let mut state = State::from_json(&std::fs::read_to_string(home.state_file())?)?;
    let team_id = "team-20261130-120000-aaaa".parse()?;
    let at = "2026-11-30T12:00:00Z".parse()?;
    let number = PrNumber::new(std::num::NonZeroU32::new(42).ok_or("nonzero PR")?);
    state
        .team_mut(&team_id)
        .ok_or("missing team")?
        .item_mut("1.1".parse()?)
        .ok_or("missing item")?
        .advance(ItemPhase::InReview {
            pr: PullRequest {
                number,
                branch: "feature".parse()?,
                opened_at: at,
            },
            reviews: vec![],
        })?;
    std::fs::write(home.state_file(), state.to_json()?)?;
    let worktree = home.worktree_dir(&"example".parse()?, &"task-20261130-120000-aaaa".parse()?);
    for args in [
        vec!["init", "--quiet"],
        vec!["remote", "add", "origin", "git@github.com:example/project.git"],
    ] {
        let output = std::process::Command::new("git")
            .current_dir(&worktree)
            .args(args)
            .output()?;
        assert!(output.status.success(), "git failed: {:?}", output.stderr);
    }
    let round: agent_core::ids::RoundId = "round-20261130-120000-aaaa".parse()?;
    let mut db = HistoryDb::open(&home.history_file(), MaxTextBytes::default())?;
    db.write(&[
        Record::Team(Box::new(TeamStart {
            team: team_id.clone(),
            at,
            repo: "example".into(),
            base_branch: "main".parse()?,
            merge: MergeMode::NoMerge,
            task_list: "Work.".into(),
            plan: vec![],
        })),
        Record::Round(Box::new(RoundOpening {
            round: round.clone(),
            team: team_id.clone(),
            at,
            subject: RoundSubject::Brief("Work.".into()),
        })),
        Record::Event(Box::new(EventRecord {
            at,
            team: team_id,
            rounds: vec![round],
            event: HistoryEvent::PullOpened {
                number,
                branch: "feature".parse()?,
                head: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse()?,
                title: "Work".into(),
                body: "Draft".into(),
            },
        })),
    ])?;
    drop(db);
    let (status, html) = body(&home, "/fragment/current-teams").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(html.contains("href=\"https://github.com/example/project/pull/42\""));
    assert!(html.contains("PR #42</a> (draft)"));
    // A solo task remains the holder even while its item is reviewed.
    assert!(html.contains("1.3 Write"));
    let output = std::process::Command::new("git")
        .current_dir(&worktree)
        .args(["remote", "remove", "origin"])
        .output()?;
    assert!(output.status.success(), "git failed: {:?}", output.stderr);
    std::fs::remove_file(home.history_file())?;
    let (status, html) = body(&home, "/fragment/current-teams").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(html.contains("PR #42"));
    assert!(!html.contains("github.com"));
    assert!(!html.contains("(draft)"));
    Ok(())
}

#[tokio::test]
async fn dashboard_selects_the_assigned_holder_and_omits_an_unknown_holder() -> Result<(), Box<dyn std::error::Error>> {
    use agent_core::state::{PrNumber, PullRequest, TeamMembers};
    let (_directory, home) = fixture()?;
    let original = State::from_json(&std::fs::read_to_string(home.state_file())?)?;
    let base = original.teams().first().ok_or("missing fixture team")?;
    let holder = base
        .crew()
        .roster()
        .into_iter()
        .next()
        .ok_or("missing holder")?
        .1
        .clone();
    let coordinator = Member::new(
        "task-20261130-120001-aaaa".parse()?,
        Participant::Normal("claude-1".parse()?),
    );
    let plan = home
        .worktree_dir(base.repo(), coordinator.task())
        .join(".agent/plan.md");
    std::fs::create_dir_all(plan.parent().ok_or("plan parent")?)?;
    std::fs::write(&plan, "Work.\n\n1. Stage\n[>] 1.9 Coordinator step\n")?;
    let mut team = Team::new(
        base.id().clone(),
        base.repo().clone(),
        base.created_at(),
        base.merge(),
        base.task_list().clone(),
        Crew::team(TeamMembers {
            coordinator,
            members: vec![holder],
            workers: vec![],
        })?,
    );
    team.open_round(
        "round-20261130-120000-aaaa".parse()?,
        Some("1.1".parse()?),
        base.created_at(),
    )?;
    team.item_mut("1.1".parse()?)
        .ok_or("missing item")?
        .advance(ItemPhase::InProgress {
            assignee: "codex-1".parse()?,
            branch: "feature".parse()?,
        })?;
    let mut state = State::new();
    state.insert_team(team)?;
    std::fs::write(home.state_file(), state.to_json()?)?;
    let (status, html) = body(&home, "/fragment/current-teams").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(html.contains("1.3 Write &lt;日本語&gt;"));
    assert!(!html.contains("Coordinator step"));
    assert!(html.contains("href=\"/task/task-20261130-120001-aaaa\""));
    state
        .team_mut(base.id())
        .ok_or("missing team")?
        .item_mut("1.1".parse()?)
        .ok_or("missing item")?
        .advance(ItemPhase::InReview {
            pr: PullRequest {
                number: PrNumber::new(std::num::NonZeroU32::new(42).ok_or("nonzero PR")?),
                branch: "feature".parse()?,
                opened_at: base.created_at(),
            },
            reviews: vec![],
        })?;
    std::fs::write(home.state_file(), state.to_json()?)?;
    let (status, html) = body(&home, "/fragment/current-teams").await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert!(html.contains("item 1.1"));
    assert!(!html.contains("1.3 Write"));
    assert!(!html.contains("Coordinator step"));
    Ok(())
}
