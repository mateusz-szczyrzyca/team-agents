//! Escalation budgets and holds survive stopping and starting the same daemon home.

use agent_core::protocol::{Client, Command, Reply, StatusRequest};
use agent_core::state::{MergeMode, PrNumber};
use agent_core::status::TaskStatus;

use super::fake_github::{MergeAnswer, SLUG};
use super::rig::{ONE, Rig, investigator, normal};

/// Reviewers approve every pull request.
const APPROVING: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

/// Creates a solo team with independent approving reviewers.
async fn solo(script: &'static str) -> Rig {
    Rig::new(
        &[
            normal("claude-1", script),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await
}

/// Requests are answered between owner turns, so subsequent observations include another look.
async fn looked_again(rig: &Rig) {
    for _ in 0..3 {
        let reply = crate::client::Connection::connect(&rig.home.socket_file())
            .await
            .unwrap()
            .request(Client::Cli, Command::Status(StatusRequest { target: None }))
            .await
            .unwrap();
        assert!(matches!(reply, Reply::Teams { .. }), "{reply:?}");
    }
}

#[tokio::test]
async fn the_gate_send_backs_survive_a_restart() {
    let mut rig = solo("break,hold,break").await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = &tasks[0];
    let first = rig.prompt(lead, 2).await;
    assert!(first.contains("sent back 1 of 3"), "{first}");
    rig.stop().await.unwrap();
    rig.start().await;
    rig.notification_with("could not be published").await;
    rig.stop().await.unwrap();

    assert_eq!(rig.runs(lead), 5);
    assert_eq!(rig.state().escalations().sent_back(lead), 3);
    assert_eq!(rig.github.calls("POST", &format!("/repos/{SLUG}/pulls")).len(), 0);
}

#[tokio::test]
async fn a_lead_held_for_the_human_stays_held_after_a_restart() {
    let mut rig = solo("break").await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = &tasks[0];
    rig.notification_with("could not be published").await;
    rig.stop().await.unwrap();
    let runs = rig.runs(lead);
    rig.start().await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert_eq!(rig.runs(lead), runs);
    assert!(rig.state().escalations().is_held(lead));
    assert_eq!(rig.state().escalations().sent_back(lead), 3);
}

#[tokio::test]
async fn the_asleep_wakes_survive_a_restart() {
    let mut rig = solo("sleep,hold,sleep").await;
    rig.wake_sleeping_teams();
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = &tasks[0];
    let first = rig.prompt(lead, 2).await;
    assert!(first.contains("woken for it 1 of 2"), "{first}");
    rig.stop().await.unwrap();
    rig.start().await;
    rig.notification_with("sleeps with item 1.1 unfinished").await;
    rig.stop().await.unwrap();

    assert_eq!(rig.runs(lead), 4);
    assert_eq!(rig.state().escalations().asleep_wakes(&team), 2);
}

#[tokio::test]
async fn the_split_refusals_survive_a_restart() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "split-line:9.9@SLEEPING,hold,split-line:9.9@SLEEPING"),
            normal("claude-1", "sleep"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(rig.home.config_file(), format!("{config}\n[split]\ncorrections = 2\n")).unwrap();
    rig.start().await;
    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, None)
        .await;
    let lead = &tasks[0];
    rig.prompt(lead, 2).await;
    rig.stop().await.unwrap();
    rig.start().await;
    rig.prompt(lead, 4).await;
    rig.status_is(lead, TaskStatus::Waiting).await;
    rig.stop().await.unwrap();

    let messages = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap();
    assert_eq!(
        messages
            .lines()
            .filter(|line| line.contains("The team has no item named"))
            .count(),
        2,
        "{messages}"
    );
    assert_eq!(rig.runs(lead), 4);
    assert_eq!(rig.state().escalations().split_refusals(lead), 3);
}

#[tokio::test]
async fn the_head_moved_retries_survive_a_restart() {
    let mut rig = solo("work,sleep").await;
    rig.github.answer_merges(MergeAnswer::HeadMovedTimes(5));
    let merge_path = format!("/repos/{SLUG}/pulls/1/merge");
    let pull_path = format!("/repos/{SLUG}/pulls/1");
    // The fake starts failing the reads of the pull request itself once two merges were seen: a poll of the test
    // could come after the daemon had made its next read and a third merge.
    rig.github
        .fail_calls_after(("PUT", &merge_path, 2), ("GET", &pull_path, 503));
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.wait_for("two head-moved refusals", || {
        rig.github.calls("PUT", &merge_path).len() == 2
    })
    .await;
    // The daemon counts and saves a refusal after GitHub's answer: a stop before that loses the second retry, and the
    // restarted daemon makes a fourth merge.
    rig.state_where("two head-moved refusals saved", |state| {
        let pr = PrNumber::new(std::num::NonZeroU32::new(1).unwrap());
        state.escalations().head_moved(&team, pr) == 2
    })
    .await;
    rig.stop().await.unwrap();
    rig.github.answer_calls_to("GET", &pull_path);
    rig.start().await;
    rig.notification_with("could not be merged").await;
    rig.stop().await.unwrap();

    assert_eq!(rig.github.calls("PUT", &merge_path).len(), 3);
    let pr = PrNumber::new(std::num::NonZeroU32::new(1).unwrap());
    assert_eq!(rig.state().escalations().head_moved(&team, pr), 3);
    assert!(rig.state().escalations().is_refused(&team, pr));
}

#[tokio::test]
async fn a_refused_merge_is_not_tried_again_after_a_restart() {
    let mut rig = solo("work,sleep").await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        format!("{config}\n[merge]\nconflict_passes = 0\n"),
    )
    .unwrap();
    rig.github.answer_merges(MergeAnswer::Refuse(405));
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.notification_with("could not be merged").await;
    rig.stop().await.unwrap();
    let merge_path = format!("/repos/{SLUG}/pulls/1/merge");
    let pull_path = format!("/repos/{SLUG}/pulls/1");
    let merges = rig.github.calls("PUT", &merge_path).len();
    let reads = rig.github.calls("GET", &pull_path).len();
    rig.start().await;
    rig.wait_for("three polls after restart", || {
        rig.github.calls("GET", &pull_path).len() >= reads + 3
    })
    .await;
    rig.stop().await.unwrap();

    assert_eq!(rig.github.calls("PUT", &merge_path).len(), merges);
    assert!(
        rig.state()
            .escalations()
            .is_refused(&team, PrNumber::new(std::num::NonZeroU32::new(1).unwrap()))
    );
}
