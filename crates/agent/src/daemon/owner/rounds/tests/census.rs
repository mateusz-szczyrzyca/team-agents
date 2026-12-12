//! Removed-test prechecks fail closed when the census service is unavailable.

use super::*;
use crate::daemon::owner::fixture::Daemon;

#[tokio::test]
async fn census_nextest_without_a_queue_returns_a_publication_error() {
    let daemon = Daemon::new(&agent_core::state::State::new(), None);
    let configuration = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    std::fs::write(
        daemon.home.config_file(),
        configuration.replace("[verify]\n", "[verify]\ncensus = 'nextest'\n"),
    )
    .unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let task = TaskId::from_str("task-20261211-002641-lo7f").unwrap();
    let repo = RepoName::from_str("team-agents").unwrap();
    let head = CommitId::from_str("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();

    let result = owner.removed_tests_of(&task, &repo, &head, &head);

    assert!(matches!(result, Err(PublishError::Census { commit, source })
        if commit == head && matches!(*source, crate::daemon::gate::GateError::CensusStopped)));
}

#[test]
fn census_shutdown_is_distinguished_from_a_failed_listing() {
    use crate::daemon::gate::GateError;
    for (source, stopped) in [
        (GateError::Cancelled, true),
        (GateError::CensusStopped, true),
        (GateError::CensusQueueFull, false),
        (
            GateError::CensusCommand {
                outcome: agent_core::state::GateOutcome::Failed {
                    exit_code: std::num::NonZeroI32::new(1).unwrap(),
                },
            },
            false,
        ),
    ] {
        let error = PublishError::Census {
            commit: CommitId::from_str("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap(),
            source: Box::new(source),
        };
        assert_eq!(error.is_census_shutdown(), stopped);
    }
}
