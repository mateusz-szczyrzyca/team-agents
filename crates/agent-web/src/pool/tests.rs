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
