//! A message wake during review cannot stand in for the fix pass decided by a later verdict.

use std::fmt::Write as _;
use std::num::NonZeroU32;

use agent_core::history::RunWhy;
use agent_core::ids::TeamId;
use agent_core::state::{ItemPhase, MergeMode, ReviewOutcome};
use agent_core::status::{ReviewVerdict, TaskStatus};
use agent_runtime::agentbus::{AgentBus, Outgoing, Recipient};
use agent_runtime::history::Reader;

use super::rig::{ONE, Rig, investigator, normal};

/// The first review introduces a finding; its verification leaves that finding open.
const CHANGES_TWICE: &str = "verify:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/lib.rs:7 — the case is untested → add coverage\\n   CHECK: read src/lib.rs:7,verify:VERDICT: REQUEST_CHANGES\\nSUMMARY: still open";

/// The approving verification is held until the holder finishes its message wake.
const APPROVES_LATER: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine,held-verify:VERDICT: APPROVE\\nSUMMARY: fixed";

/// Send the message that wakes the holder while its second reviewer remains pending.
async fn wake_holder(rig: &Rig, team: &TeamId) {
    let bus = AgentBus::new(
        super::super::fixture::agentbus_binary()
            .to_str()
            .unwrap()
            .parse()
            .unwrap(),
        rig.home.root().to_str().unwrap().parse().unwrap(),
    );
    bus.send(
        &"inv-lead".parse().unwrap(),
        &Recipient::Member {
            team: team.clone(),
            agent: "claude-1".parse().unwrap(),
        },
        &Outgoing::Chat {
            text: "Read the first review while the second is pending".to_owned(),
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_fix_pass_is_queued_after_an_approval_even_when_a_bus_wake_ran_between_the_verdicts() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "bus-sleep"),
            normal("claude-1", "work,fix-work,bus-sleep,hold"),
            investigator("inv-r1", CHANGES_TWICE),
            investigator("inv-r2", APPROVES_LATER),
        ],
        5,
        true,
    )
    .await;
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    writeln!(config, "publication = \"per-item\"").unwrap();
    std::fs::write(rig.home.config_file(), config).unwrap();
    rig.start().await;
    let (team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::NoMerge, Some("inv-lead"))
        .await;

    let state = rig
        .state_where(
            "first verification submitted and the other reviewer still at work",
            |state| {
                let progress = state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap();
                let ItemPhase::InReview { reviews, .. } = progress.phase() else {
                    return false;
                };
                progress.fix_passes().len() == 1
                    && reviews.iter().any(|review| {
                        review.reviewer.as_str() == "inv-r1"
                            && matches!(
                                review.outcome,
                                ReviewOutcome::Submitted {
                                    verdict: ReviewVerdict::RequestChanges,
                                    ..
                                }
                            )
                    })
                    && reviews
                        .iter()
                        .any(|review| review.reviewer.as_str() == "inv-r2" && review.outcome == ReviewOutcome::Pending)
                    && state.find_task(&tasks[1]).unwrap().member.status() == TaskStatus::Waiting
            },
        )
        .await;
    let reviewer = match state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap().phase() {
        ItemPhase::InReview { reviews, .. } => reviews
            .iter()
            .find(|review| review.reviewer.as_str() == "inv-r2")
            .unwrap()
            .task
            .clone(),
        other => panic!("expected review, got {other:?}"),
    };
    rig.prompt(&reviewer, 2).await;
    wake_holder(&rig, &team).await;
    let intervening = rig
        .state_where("the message wake has slept before the deciding approval", |state| {
            let member = state.find_task(&tasks[1]).unwrap().member;
            member.runs().len() == 3 && member.status() == TaskStatus::Waiting
        })
        .await;
    let round = intervening
        .team(&team)
        .unwrap()
        .round_of("1.1".parse().unwrap())
        .unwrap()
        .id();
    assert_eq!(
        intervening.find_task(&tasks[1]).unwrap().member.runs()[2].rounds(),
        std::slice::from_ref(round)
    );
    std::fs::write(rig.worktree(&reviewer).join(".fake-continue"), "approve").unwrap();

    rig.prompt(&tasks[1], 4).await;
    rig.stop().await.unwrap();

    let state = rig.state();
    let progress = state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap();
    assert!(matches!(progress.phase(), ItemPhase::Fixing { .. }));
    assert_eq!(progress.fix_passes().len(), 2);
    let rows = Reader::open(&rig.home.history_file())
        .unwrap()
        .runs_of_team(&team)
        .unwrap();
    let holder = state.find_task(&tasks[1]).unwrap().member;
    let run = holder.runs().get(3).unwrap();
    let row = rows.iter().find(|row| row.start.value.run == *run.id()).unwrap();
    assert_eq!(
        row.start.value.why,
        RunWhy::FixPass {
            number: NonZeroU32::new(2).unwrap()
        }
    );
    assert_eq!(holder.runs().len(), 4);
}
