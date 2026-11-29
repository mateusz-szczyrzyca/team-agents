//! Follow-up runs of a task and the rounds they record: a coordinator records every open round, a member drops closed
//! rounds and records its current item's round, and an answered question while the round is open keeps it.

use std::num::NonZeroU32;

use agent_core::ids::TaskId;
use agent_core::protocol::{AnswerInput, AnswerList, AnswerRequest, Client, Command, Reply};
use agent_core::questions::Verdict;
use agent_core::state::{ItemPhase, MergeMode};
use agent_core::status::TaskStatus;

use super::fake_github::MergeAnswer;
use super::rig::{CHAIN, Rig, git, investigator, normal};

/// A reviewer that approves.
const APPROVING: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

/// Answers questions number `number` of `task` with `verdict`, as `client`.
async fn answer(rig: &Rig, task: &TaskId, number: u32, verdict: &str) {
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: NonZeroU32::MIN,
        verdict: Verdict::from_text(verdict).unwrap().unwrap(),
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

/// Moves the base on `origin`: a file the task never touches, so that the lead's merge of it makes a commit.
fn move_base(rig: &Rig) {
    std::fs::write(rig.repo.join("base-file.txt"), "moved\n").unwrap();
    git(&rig.repo, &["add", "base-file.txt"]);
    git(&rig.repo, &["commit", "-q", "-m", "Move the base"]);
    let origin = rig.origin.to_str().unwrap();
    git(&rig.repo, &["push", "-q", origin, "HEAD:refs/heads/main"]);
}

#[tokio::test]
async fn a_coordinators_follow_up_run_records_the_rounds_open_then_and_not_a_merged_one() {
    use std::io::Write as _;

    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,integrate,merge-base,ask-here,integrate"),
            normal("claude-1", "work"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    {
        let mut config = std::fs::OpenOptions::new()
            .append(true)
            .open(rig.home.config_file())
            .unwrap();
        writeln!(config, "[merge]\nconflict_passes = 1\ninvestigator_pass = false").unwrap();
    }
    rig.github.answer_merges(MergeAnswer::Refuse(405));
    rig.start().await;

    let (team_id, tasks) = rig
        .run(&["inv-lead", "claude-1"], CHAIN, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    let lead_task = tasks[0].clone();

    // Member works on item 1.1, coordinator integrates it to open PR 1.
    rig.state_where("the coordinator is sent to merge the base", |state| {
        state
            .team(&team_id)
            .and_then(|t| t.item("1.1".parse().unwrap()))
            .is_some_and(|item| item.merge_conflict().is_some())
    })
    .await;

    move_base(&rig);
    std::fs::write(rig.worktree(&lead_task).join(".fake-base-ready"), "").unwrap();

    // Coordinator asked questions during conflict pass on round 1.1.
    rig.status_is(&lead_task, TaskStatus::Questions).await;

    // Human merges PR 1. Item 1.1 is merged, round 1.2 opens.
    rig.github.merged_by_a_human(1);
    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;

    let before_answer = rig.state().find_task(&lead_task).unwrap().member.runs().len();
    // Answering the coordinator's question starts its follow-up run.
    answer(&rig, &lead_task, 1, "a").await;

    rig.state_where("the coordinator's follow-up run to settle", |state| {
        state
            .find_task(&lead_task)
            .is_some_and(|found| found.member.runs().len() > before_answer)
    })
    .await;

    let state = rig.state();
    rig.stop().await.unwrap();

    let team = state.team(&team_id).unwrap();
    let round_1_2 = team.round_of("1.2".parse().unwrap()).unwrap().id().clone();
    let coordinator = team.find(&lead_task).unwrap().1;
    assert_eq!(
        coordinator.runs().last().unwrap().rounds(),
        &[round_1_2],
        "coordinator follow-up run should record open round 1.2, not closed round 1.1"
    );
}

#[tokio::test]
async fn a_members_follow_up_run_drops_its_closed_round_and_takes_its_items_round() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,integrate"),
            normal("claude-1", "work,work"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", "hold-done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;

    let (team_id, tasks) = rig
        .run(&["inv-lead", "claude-1"], CHAIN, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    let member_task = tasks[1].clone();

    // Both reviewers have started on PR 1; inv-r2 holds until released.
    rig.state_where("both reviewers of item 1.1 have started", |state| {
        state
            .team(&team_id)
            .is_some_and(|team| team.reviewers().len() == 2 && team.reviewers().iter().all(|r| !r.runs().is_empty()))
    })
    .await;

    // Hold new launches before releasing the second review so item 1.2 is assigned and queued without starting yet.
    rig.free_space.set(0);
    std::fs::write(rig.home.root().join("fake-continue"), "").unwrap();
    rig.item_where("1.2", "in progress", |phase| {
        matches!(phase, ItemPhase::InProgress { .. })
    })
    .await;
    rig.status_is(&member_task, TaskStatus::Queued).await;

    // Restart the daemon so the queued member starts its follow-up run without the in-memory Assigned reason.
    rig.stop().await.unwrap();
    rig.free_space.set(200 * 1024 * 1024 * 1024);
    rig.start().await;

    rig.state_where("the member's follow-up run to settle", |state| {
        state
            .find_task(&member_task)
            .is_some_and(|found| found.member.runs().len() >= 2)
    })
    .await;

    let state = rig.state();
    rig.stop().await.unwrap();

    let team = state.team(&team_id).unwrap();
    let round_1_2 = team.round_of("1.2".parse().unwrap()).unwrap().id().clone();
    let member = team.find(&member_task).unwrap().1;
    assert_eq!(
        member.runs()[1].rounds(),
        &[round_1_2],
        "member follow-up run should drop closed round 1.1 and take item 1.2 round"
    );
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

    let (_, tasks) = rig.run(&["claude-1"], CHAIN, MergeMode::Autopilot, None).await;
    let member_task = tasks[0].clone();

    rig.status_is(&member_task, TaskStatus::Questions).await;

    // Round 1.1 is still open. Answering starts follow-up run.
    answer(&rig, &member_task, 1, "a").await;

    rig.state_where("the member's follow-up run to settle", |state| {
        state
            .find_task(&member_task)
            .is_some_and(|found| found.member.runs().len() >= 2)
    })
    .await;

    let state = rig.state();
    rig.stop().await.unwrap();

    let member = state.find_task(&member_task).unwrap().member;
    assert_eq!(
        member.runs()[1].rounds(),
        member.runs()[0].rounds(),
        "follow-up run while round is open should keep the same round"
    );
}
