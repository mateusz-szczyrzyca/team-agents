//! Fixed-time pool request-count boundaries.
use super::*;
use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunStart, RunWhy};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_runtime::history::{HistoryDb, Store};

#[test]
fn day_counts_include_two_worker_runs_of_one_task_but_not_old_member_foreign_or_future_runs() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("history.db");
    let mut db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    for (index, (at, role, agent)) in [
        ("2026-12-01T11:00:00Z", Role::Worker, "pool-qwen"),
        ("2026-11-30T12:00:00Z", Role::Worker, "pool-qwen"),
        ("2026-11-30T11:00:00Z", Role::Worker, "pool-qwen"),
        ("2026-12-01T11:00:00Z", Role::Member, "pool-qwen"),
        ("2026-12-01T11:00:00Z", Role::Worker, "pool-other"),
        ("2026-12-01T12:00:01Z", Role::Worker, "pool-qwen"),
    ]
    .into_iter()
    .enumerate()
    {
        db.write(&[Record::Run(Box::new(RunStart {
            run: format!("run-20261201-120000-{index:04}").parse().unwrap(),
            task: "task-20261201-120000-0001".parse().unwrap(),
            team: "team-20261201-120000-0001".parse().unwrap(),
            at: at.parse().unwrap(),
            agent: AgentIdentity {
                name: agent.into(),
                tier: Tier::Worker,
                cli: CliKind::Codex,
                model: None,
            },
            role,
            rounds: Vec::new(),
            why: RunWhy::FirstRun,
            prompt: String::new(),
            worktree: "/work/example".parse().unwrap(),
            branch: "agents/pool/request".parse().unwrap(),
            session: None,
        }))])
        .unwrap();
    }
    let reader = Reader::open(&path).unwrap();
    let workers = ["pool-free".parse().unwrap(), "pool-qwen".parse().unwrap()];
    assert_eq!(
        recent_counts(&reader, &workers, "2026-12-01T12:00:00Z".parse().unwrap()).unwrap(),
        [0, 2]
    );
}

#[test]
fn request_details_cover_each_status_escape_steps_and_ignore_unrelated_tasks() {
    let task: TaskId = "task-20261201-120000-0001".parse().unwrap();
    for (status, expected) in [
        ("queued", "queued"),
        ("starting", "working"),
        ("running", "working"),
        ("done", "not rated yet"),
        ("failed", "failed"),
        ("unclear", "unclear, asked back"),
    ] {
        let records = serde_json::from_value(serde_json::json!([{
            "id": 7, "from": "codex-1", "from_task": "task-20261201-120000-0002", "repo": "example", "branch": "agents/member/work",
            "status": status, "worker": "pool-qwen", "helper_task": task.as_str(), "step": "<日本語>", "request": "Implement", "verdict": null
        }])).unwrap();
        let view = View {
            workers: Vec::new(),
            records: Ok(records),
        };
        let mut html = Html::new();
        view.detail(&mut html, &task);
        assert_eq!(
            html.finish().into_string(),
            format!(" — step &lt;日本語&gt; · {expected}")
        );
        let mut html = Html::new();
        view.detail(&mut html, &"task-20261201-120000-9999".parse().unwrap());
        assert_eq!(html.finish().into_string(), "");
    }
}

#[tokio::test]
async fn missing_settings_preserve_history_with_an_explicit_snapshot_warning() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().to_str().unwrap().parse().unwrap();
    let view = View::load(&Home::new(&root)).await;
    assert!(matches!(view.records, Err(ReadPoolError::Settings(_))));
    let mut html = Html::new();
    view.warning(&mut html);
    view.detail(&mut html, &"task-20261201-120000-0001".parse().unwrap());
    assert_eq!(
        html.finish().into_string(),
        "<p>pool: the bus cannot be read (the settings cannot be read)</p>"
    );
}

#[tokio::test]
async fn pool_table_renders_zero_for_free_and_two_recent_runs_for_busy_worker() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().to_str().unwrap().parse().unwrap();
    let home = Home::new(&root);
    let mut db = HistoryDb::open(&home.history_file(), MaxTextBytes::default()).unwrap();
    for (index, at) in ["2026-12-01T11:00:00Z", "2026-11-30T12:00:00Z", "2026-11-30T11:00:00Z"]
        .into_iter()
        .enumerate()
    {
        db.write(&[Record::Run(Box::new(RunStart {
            run: format!("run-20261201-120000-{index:04}").parse().unwrap(),
            task: "task-20261201-120000-0001".parse().unwrap(),
            team: "team-20261201-120000-0001".parse().unwrap(),
            at: at.parse().unwrap(),
            agent: AgentIdentity {
                name: "pool-qwen".into(),
                tier: Tier::Worker,
                cli: CliKind::Codex,
                model: None,
            },
            role: Role::Worker,
            rounds: Vec::new(),
            why: RunWhy::FirstRun,
            prompt: String::new(),
            worktree: "/work/example".parse().unwrap(),
            branch: "agents/pool/request".parse().unwrap(),
            session: None,
        }))])
        .unwrap();
    }
    let state: State = State::from_json(include_str!("../../tests/fixtures/state-teams.json")).unwrap();
    let records = serde_json::from_value(serde_json::json!([{
        "id": 7, "from": "codex-1", "from_task": "task-20261111-193002-k3x9", "repo": "example", "branch": "agents/member/work",
        "status": "running", "worker": "pool-qwen", "helper_task": "task-20261201-120000-0001", "step": "2.1", "request": "Implement", "verdict": null
    }])).unwrap();
    let view = View {
        workers: vec!["pool-free".parse().unwrap(), "pool-qwen".parse().unwrap()],
        records: Ok(records),
    };
    let body = view
        .block(&home, &state, Some("2026-12-01T12:00:00Z".parse().unwrap()))
        .await
        .into_string();
    let rows: Vec<_> = body.split("<tr>").skip(2).collect();
    assert_eq!(rows.len(), 2);
    assert!(rows[0].contains("pool-free"));
    assert!(rows[0].contains("data-label=\"Availability\">free</td>"));
    assert!(rows[0].contains("data-label=\"Requests in 24 hours\">0</td>"));
    assert!(rows[1].contains("serving <a href=\"/team/team-20261111-193000-a1b2\""));
    assert!(rows[1].contains("(step 2.1)"));
    assert!(rows[1].contains("data-label=\"Requests in 24 hours\">2</td>"));
}

#[tokio::test]
async fn availability_remains_visible_with_unknown_counts_when_history_cannot_be_read() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().to_str().unwrap().parse().unwrap();
    let home = Home::new(&root);
    std::fs::write(home.history_file(), "not a database").unwrap();
    let view = View {
        workers: vec!["pool-free".parse().unwrap()],
        records: Ok(Vec::new()),
    };
    let body = view
        .block(&home, &State::new(), Some("2026-12-01T12:00:00Z".parse().unwrap()))
        .await
        .into_string();
    assert!(body.contains("pool workers: the history cannot be read ("));
    assert!(body.contains("data-label=\"Availability\">free</td>"));
    assert!(body.contains("data-label=\"Requests in 24 hours\">unknown</td>"));
}
