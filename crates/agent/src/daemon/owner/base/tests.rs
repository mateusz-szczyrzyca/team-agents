//! Repository attribution includes request-owned runs after their live bookkeeping is removed.

use agent_core::history::{AgentIdentity, RunStart, RunWhy};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::status::TaskStatus;

use crate::daemon::owner::fixture::{Daemon, pair_state};
use crate::fixtures::{at, repo, run, task, team_id};

/// The same run-start record the pool dispatch records before spawning a worker.
fn pool_start(daemon: &Daemon, number: u32) -> RunStart {
    RunStart {
        run: run(number),
        team: team_id(0),
        task: task(number),
        at: at(number),
        agent: AgentIdentity {
            name: "claude-2".into(),
            tier: Tier::Worker,
            cli: CliKind::Claude,
            model: None,
        },
        role: Role::Worker,
        rounds: Vec::new(),
        why: RunWhy::Request { asked_by: None },
        prompt: "Work".into(),
        worktree: daemon.home.absolute_root().clone(),
        branch: "main".parse().unwrap(),
        session: None,
    }
}

#[tokio::test]
async fn moved_base_warning_attributes_the_later_pool_run_after_it_finishes() {
    let mut state = pair_state();
    let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
    member.transition(TaskStatus::Running).unwrap();
    member.begin_run(run(1), at(0), None).unwrap();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.record_pool_run_start(pool_start(&daemon, 4));
    assert_eq!(owner.last_base_task(&repo()), Some(task(4).as_str()));

    // Settlement removes these live maps; attribution must have independent ownership.
    owner.serving.clear();
    owner.pool_dispatch.run_teams.clear();
    assert_eq!(owner.last_base_task(&repo()), Some(task(4).as_str()));

    owner.parts.state.remove_team(&team_id(0)).unwrap();
    assert_eq!(owner.last_base_task(&repo()), Some(task(4).as_str()));
    assert_eq!(owner.last_base_task(&"elsewhere".parse().unwrap()), None);
}

#[tokio::test]
async fn a_newer_member_run_supersedes_the_retained_pool_run_for_the_warning() {
    let daemon = Daemon::new(&pair_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.record_pool_run_start(pool_start(&daemon, 4));
    owner.record_pool_run_start(pool_start(&daemon, 3));
    assert_eq!(owner.last_base_task(&repo()), Some(task(4).as_str()));

    let (_, mut member) = owner.parts.state.find_task_mut(&task(1)).unwrap();
    member.transition(TaskStatus::Running).unwrap();
    member.begin_run(run(5), at(5), None).unwrap();
    assert_eq!(owner.last_base_task(&repo()), Some(task(1).as_str()));
}
