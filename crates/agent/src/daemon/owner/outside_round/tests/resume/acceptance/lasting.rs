//! A stop of the human that the notice record cannot carry is lasting for a daemon that starts afterwards.

use super::*;
use std::os::unix::fs::PermissionsExt;

/// How the outside-round notice record of the stopped member is when the human stops it.
#[derive(Clone, Copy)]
enum Record {
    /// The member had no run before its stop: the record cannot be disarmed.
    NoRun,
    /// The record holds a run that the member's runs do not name yet, which is a pending rearm.
    PendingRearm,
    /// The record names an earlier run but is read-only, so it cannot be rewritten either.
    ReadOnly,
}

/// Stops member B outside every round, makes its record `how`, stops it with `agent stop` while the task directory
/// cannot be changed, and gives back a daemon that starts afterwards with the saved state: B must still be stopped.
async fn stopped_by_the_human_across_a_restart(how: Record) -> TaskStatus {
    let daemon = Daemon::new(&team_with_open_round_and_pending_item(), None);
    prepare_b(&daemon);
    let (mut owner, sinks) = daemon.bare_owner().await;
    owner.stop_outside_round(&task(3), &[], When::Start).await.unwrap();
    let directory = daemon.home.task_dir(&task(3));
    let record = directory.join("outside-round-notice.json");
    let earlier: agent_core::ids::RunId = "run-20261204-010003-b3b3".parse().unwrap();
    if !matches!(how, Record::NoRun) {
        owner
            .parts
            .state
            .team_mut(&team_id(0))
            .unwrap()
            .begin_run(
                &task(3),
                agent_core::state::NewRun {
                    id: earlier.clone(),
                    at: at(3),
                    session: None,
                    rounds: vec![],
                },
            )
            .unwrap();
    }
    let pending = "run-20261204-010004-c4c4".parse().unwrap();
    let (after, rearmed_by) = match how {
        Record::NoRun => (None, None),
        Record::PendingRearm => (Some(earlier), Some(pending)),
        Record::ReadOnly => (Some(earlier), None),
    };
    agent_runtime::outside_round_notice::write(
        &directory,
        &agent_runtime::outside_round_notice::Record { after, rearmed_by },
    )
    .await
    .unwrap();
    if matches!(how, Record::ReadOnly) {
        std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o444)).unwrap();
    }
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o555)).unwrap();

    let answer = owner
        .control_request(
            &agent_core::protocol::Client::Cli,
            crate::daemon::control::Steer::Stop,
            &agent_core::protocol::Target::Task(task(3)),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await;
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(answer.is_ok(), "the stop is answered: {answer:?}");
    assert!(
        record.try_exists().unwrap(),
        "the record stayed, so the test covers a surviving record"
    );
    drop(owner);
    drop(sinks);

    let (mut next, _sinks) = daemon.bare_owner().await;
    next.look_after(&team_id(0)).await.unwrap();
    status(&next, 3)
}

#[tokio::test]
async fn a_stop_of_a_member_with_no_earlier_run_survives_a_restart_when_its_notice_stays() {
    assert_eq!(
        stopped_by_the_human_across_a_restart(Record::NoRun).await,
        TaskStatus::Stopped
    );
}

#[tokio::test]
async fn a_stop_whose_notice_has_a_pending_rearm_survives_a_restart_when_the_notice_stays() {
    assert_eq!(
        stopped_by_the_human_across_a_restart(Record::PendingRearm).await,
        TaskStatus::Stopped
    );
}

#[tokio::test]
async fn a_stop_whose_notice_is_read_only_survives_a_restart() {
    assert_eq!(
        stopped_by_the_human_across_a_restart(Record::ReadOnly).await,
        TaskStatus::Stopped
    );
}

/// A resume the task accepts ends its lasting stop: the stop of the harness that follows is resumed by the next item.
#[tokio::test]
async fn an_accepted_resume_ends_a_lasting_stop() {
    let daemon = Daemon::new(&team_with_open_round_and_pending_item(), None);
    prepare_b(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.stop_outside_round(&task(3), &[], When::Start).await.unwrap();
    owner.parts.state.add_lasting_stop(task(3));
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(
        status(&owner, 3),
        TaskStatus::Stopped,
        "the lasting stop holds before the resume"
    );

    let resumed = owner
        .control_request(
            &agent_core::protocol::Client::Cli,
            crate::daemon::control::Steer::Resume,
            &agent_core::protocol::Target::Task(task(3)),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await;

    assert!(resumed.is_ok(), "the resume is answered: {resumed:?}");
    assert!(!owner.parts.state.lasting_stop(&task(3)));
    owner.stop_outside_round(&task(3), &[], When::Start).await.unwrap();
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 3), TaskStatus::Queued);
}
