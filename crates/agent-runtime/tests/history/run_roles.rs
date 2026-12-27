//! Migration 101 admits the `security` role in `runs`: a run of every role is kept, and the runs of a version 100
//! history survive the upgrade (#1211).

use agent_core::history::{AgentIdentity, Record, RunStart, RunWhy};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_runtime::history::schema::MIGRATIONS;
use agent_runtime::history::{HistoryDb, Store};
use strum::VariantArray;

use super::support::{at, roomy, world};

/// The start of run number `n`, of `role`, in the team of `world(0)`.
fn start(n: u32, role: Role) -> Record {
    Record::Run(Box::new(RunStart {
        run: format!("run-20261227-010000-r{n:03}").parse().unwrap(),
        team: world(0).team.team,
        task: "task-20261227-010000-tttt".parse().unwrap(),
        at: at(i64::from(n), 0),
        agent: AgentIdentity {
            name: "inv-1".to_owned(),
            tier: Tier::Investigator,
            cli: CliKind::Codex,
            model: None,
        },
        role,
        rounds: vec![],
        why: RunWhy::FirstRun,
        prompt: "Run roles fixture".to_owned(),
        worktree: "/home/you/agents/worktrees/example".parse().unwrap(),
        branch: "agents/inv-1/task-1".parse().unwrap(),
        session: None,
    }))
}

/// The roles of the kept runs, in run order.
fn kept_roles(path: &std::path::Path) -> Vec<String> {
    let connection = rusqlite::Connection::open(path).unwrap();
    let mut statement = connection.prepare("SELECT role FROM runs ORDER BY run").unwrap();
    statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn a_run_of_every_role_is_kept_in_the_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let mut db = HistoryDb::open(&path, roomy()).unwrap();
    db.write(&[Record::Team(Box::new(world(0).team))]).unwrap();
    for (n, role) in (1..).zip(Role::VARIANTS) {
        db.write(&[start(n, *role)])
            .unwrap_or_else(|error| panic!("a run of role {role} is refused: {error}"));
    }
    drop(db);
    let expected: Vec<String> = Role::VARIANTS.iter().map(ToString::to_string).collect();
    assert_eq!(kept_roles(&path), expected);
}

#[test]
fn a_version_100_history_keeps_its_runs_and_accepts_a_security_run_after_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let mut old = HistoryDb::open_with(&path, &MIGRATIONS[..100], roomy()).unwrap();
    old.write(&[Record::Team(Box::new(world(0).team))]).unwrap();
    old.write(&[start(1, Role::Member), start(2, Role::Investigator)])
        .unwrap();
    drop(old);

    let mut upgraded = HistoryDb::open(&path, roomy()).unwrap();
    upgraded.write(&[start(3, Role::Security)]).unwrap();
    drop(upgraded);

    assert_eq!(kept_roles(&path), ["member", "investigator", "security"]);
}
