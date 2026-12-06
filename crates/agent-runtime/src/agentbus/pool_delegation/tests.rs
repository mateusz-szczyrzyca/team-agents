//! Pool admission context on runtime delegation requests.

use super::*;

#[test]
fn pool_delegation_sends_workers_and_home_task_directory() {
    let home: AbsolutePath = "/tmp/pool-home".parse().unwrap();
    let bus = AgentBus::new("agentbus".parse().unwrap(), home.clone());
    let delegation = Delegation {
        step: None,
        team: "team-20261206-143526-ab12".parse().unwrap(),
        requester: "member-1".parse().unwrap(),
        task: "task-20261206-143526-ab12".parse().unwrap(),
        repo: "example".parse().unwrap(),
        branch: "agents/example".parse().unwrap(),
        worktree: "/tmp/worktree".parse().unwrap(),
        dispatcher: "agent".parse().unwrap(),
        request: "Write the guide".to_owned(),
        context: "The guide".to_owned(),
    };
    let workers = ["worker-a".parse().unwrap(), "worker-b".parse().unwrap()];
    let mut expected = delegation.args(&home).0;
    expected.extend(["--workers", "worker-a,worker-b", "--tasks-dir", "/tmp/pool-home/tasks"].map(OsString::from));
    assert_eq!(bus.delegation_args(&delegation, &workers).0, expected);
    assert_eq!(bus.delegation_args(&delegation, &[]).0, delegation.args(&home).0);
}
