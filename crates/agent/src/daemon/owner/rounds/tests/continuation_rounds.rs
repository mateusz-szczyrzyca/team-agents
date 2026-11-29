//! A follow-up run started by the human's answers works for the round its task works on, while that round is open.
//! The cases of a closed round are in the tests of `round_state`: no rig run reaches a coordinator or a member that is
//! answered after its round closed.

use std::num::NonZeroU32;

use agent_core::ids::TaskId;
use agent_core::protocol::{AnswerInput, AnswerList, AnswerRequest, Client, Command, Reply};
use agent_core::questions::Verdict;
use agent_core::state::{ItemPhase, MergeMode};
use agent_core::status::TaskStatus;

use super::rig::{ONE, Rig, investigator, normal};

/// A reviewer that approves.
const APPROVING: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

/// Answers the first question of questions `number` of `task` with `a`, as `agent answer` does.
async fn answer(rig: &Rig, task: &TaskId, number: u32) {
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: NonZeroU32::MIN,
        verdict: Verdict::from_text("a").unwrap().unwrap(),
    }])
    .unwrap();
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Answer(AnswerRequest {
                task: task.clone(),
                number: NonZeroU32::new(number).unwrap(),
                answers,
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
}

#[tokio::test]
async fn a_follow_up_run_while_its_round_is_open_keeps_it() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "ask,work"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    answer(&rig, &tasks[0], 1).await;
    let state = rig
        .item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    let round = state.team(&team).unwrap().rounds()[0].id().clone();
    let runs = state.find_task(&tasks[0]).unwrap().member.runs();
    assert!(runs.len() >= 2, "the first run asked and a follow-up run worked");
    assert!(runs.iter().all(|run| run.rounds() == std::slice::from_ref(&round)));
}
