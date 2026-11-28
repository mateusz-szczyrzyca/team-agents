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
            tasks: vec![task.clone()]
        }
    );

    rig.wait_for("the solo task ran again after the word", || rig.runs(task) >= 2)
        .await;
    rig.stop().await.unwrap();
}
