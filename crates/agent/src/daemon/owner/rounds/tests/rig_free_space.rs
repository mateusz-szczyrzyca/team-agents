//! The rig's daemon measures the rig's fake free space however the test starts it (#644): a test never depends on how
//! full the machine's temporary directory is.

use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_core::ids::AgentName;
use agent_core::protocol::{AgentList, Client, Command, FailureKind, RunRequest};
use agent_core::state::{MergeMode, TaskListText};
use agent_runtime::disk::GIBIBYTE;

use super::rig::{ONE, Rig, investigator, normal};
use crate::client::{ClientError, Connection};

/// A rig with one agent and the two reviewers a run needs, whose fake free space is 10 GB: below the default minimum
/// of 20 GB that the rig keeps.
async fn rig_below_minimum() -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    rig.free_space.set(10 * GIBIBYTE);
    rig
}

/// Asks the daemon of `rig` to start a team and asserts that it refuses for the fake free space of 10 GB, and not for
/// the free space of the machine's disk.
async fn run_is_refused_for_the_fake_free_space(rig: &Rig) {
    let names: Vec<AgentName> = vec!["claude-1".parse().unwrap()];
    let request = RunRequest {
        allow_unpushed_base: false,
        repo: "example".parse().unwrap(),
        checkout: AbsolutePath::from_str(rig.repo.to_str().unwrap()).unwrap(),
        agents: AgentList::try_from(names).unwrap(),
        task_list: TaskListText::new(ONE.to_owned()).unwrap(),
        coordinator: None,
        merge: MergeMode::Autopilot,
    };
    let result = Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(Client::Cli, Command::Run(request))
        .await;
    match result {
        Err(ClientError::Refused(failure)) => {
            assert_eq!(failure.kind, FailureKind::Refused);
            assert!(
                failure.message.contains("not enough free disk space: 10 GB free"),
                "the daemon measured another disk than the rig's fake one: {}",
                failure.message
            );
        }
        other => panic!("a refusal for the fake free space was expected, got {other:?}"),
    }
}

#[tokio::test]
async fn a_daemon_started_with_a_seeded_random_source_measures_the_fake_free_space() {
    let mut rig = rig_below_minimum().await;
    rig.start_with_rng(rand::SeedableRng::seed_from_u64(0)).await;
    run_is_refused_for_the_fake_free_space(&rig).await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_daemon_started_with_a_log_layer_measures_the_fake_free_space() {
    let mut rig = rig_below_minimum().await;
    rig.start_with_log_layer(agent_runtime::history::HistoryLayer::deferred(
        agent_core::log::LogLevel::Info,
        rig.history_test_clock(),
        agent_core::config::Secrets::default(),
    ))
    .await;
    run_is_refused_for_the_fake_free_space(&rig).await;
    rig.stop().await.unwrap();
}
