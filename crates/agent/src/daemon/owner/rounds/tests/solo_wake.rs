//! A solo task is not on the bus, so the harness wakes it itself when it puts a message there for a waiting solo task.

use agent_core::protocol::{Client, Command, Reply, SayRequest, Target};
use agent_core::state::MergeMode;
use agent_core::status::TaskStatus;

use super::rig::{ONE, Rig, investigator, normal};
use crate::client::Connection;

#[tokio::test]
async fn a_word_of_the_human_wakes_a_sleeping_solo_task() {
    let mut rig = Rig::new(
        &[
            normal("claude-solo", "sleep,done"),
            investigator("inv-r1", "done:VERDICT: APPROVE"),
            investigator("inv-r2", "done:VERDICT: APPROVE"),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-solo"], ONE, MergeMode::Autopilot, None).await;
    let task = &tasks[0];
    rig.status_is(task, TaskStatus::Waiting).await;
    assert_eq!(rig.runs(task), 1);

    let mut connection = Connection::connect(&rig.home.socket_file()).await.unwrap();
    let said = connection
        .request(
            Client::Cli,
            Command::Say(SayRequest {
                target: Target::Task(task.clone()),
                text: "Go on with the next step.".to_owned().try_into().unwrap(),
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        said,
        Reply::Applied {
            tasks: vec![task.clone()],
            entry: None,
        }
    );

    rig.wait_for("the solo task ran again after the word", || rig.runs(task) >= 2)
        .await;
    rig.stop().await.unwrap();
}

// Rule: the run that a message wakes is told that a message woke it and to read its messages first.
#[tokio::test]
async fn a_woken_solo_task_is_told_to_read_its_messages() {
    let mut rig = Rig::new(
        &[
            normal("claude-solo", "sleep,done"),
            investigator("inv-r1", "done:VERDICT: APPROVE"),
            investigator("inv-r2", "done:VERDICT: APPROVE"),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-solo"], ONE, MergeMode::Autopilot, None).await;
    let task = &tasks[0];
    rig.status_is(task, TaskStatus::Waiting).await;

    let mut connection = Connection::connect(&rig.home.socket_file()).await.unwrap();
    connection
        .request(
            Client::Cli,
            Command::Say(SayRequest {
                target: Target::Task(task.clone()),
                text: "Go on with the next step.".to_owned().try_into().unwrap(),
            }),
        )
        .await
        .unwrap();

    let woken = rig.prompt(task, 2).await;
    rig.stop().await.unwrap();
    assert!(woken.contains("# A MESSAGE WOKE YOU UP"), "{woken}");
    assert!(woken.contains("Call `read_messages` now"), "{woken}");
}
