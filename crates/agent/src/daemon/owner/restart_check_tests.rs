//! The restart check of the owner: a pool worker that serves a request of another team is a blocker, as a crew worker is.

use std::num::NonZeroU64;

use agent_core::decide::restart::RestartBlocker;
use agent_core::protocol::Reply;
use agent_runtime::agentbus::RequestId;

use super::fixture::{Daemon, pair_state};
use super::teams::Served;
use crate::fixtures::{at, task, team_id};

#[tokio::test]
async fn a_pool_worker_serving_a_request_blocks_a_restart() {
    let daemon = Daemon::new(&pair_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let worker_task = task(9);
    owner.serving.insert(
        worker_task.clone(),
        Served {
            request: RequestId::new(NonZeroU64::MIN),
            requester: "claude-2".parse().unwrap(),
            requester_task: task(2),
            worker: "glm-1".parse().unwrap(),
            started: at(0),
            base: None,
        },
    );
    owner.pool_dispatch.run_teams.insert(worker_task, team_id(5));

    let Reply::RestartCheck { blockers } = owner.restart_check() else {
        panic!("the restart check answers with its blockers");
    };

    assert_eq!(
        blockers,
        vec![RestartBlocker::PoolWorker {
            worker: "glm-1".parse().unwrap(),
            team: team_id(5),
        }]
    );
}
