//! The autopilot in a daemon: a team's branch is published as a pull request, investigators from outside the team
//! review it, and what they say leads to a merge, a fix pass or a question — against a fake GitHub, a bare `origin` and
//! stand-ins for the model CLIs.

use agent_core::protocol::{Client, Command, Reply, StatusRequest};
use agent_core::state::{ItemPhase, MergeMode, ReviewOutcome};
use agent_core::status::TaskStatus;

use super::fake_github::SLUG;
use super::rig::PARALLEL;
use super::rig::{ONE, Rig, git, investigator, normal};

/// The reviewers that never give a verdict: they end their turn and wait.
const SILENT: &str = "sleep";

/// Waits until the daemon has looked at its teams since now: its answer to a request comes between two turns of its
/// loop, and each turn starts with a look at the teams that something happened to.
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

/// A rig with a solo agent that does its item and two reviewers who say nothing.
async fn solo_rig() -> Rig {
    Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await
}

// ---- publishing ----------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_solo_agent_that_did_its_item_with_a_green_gate_has_its_branch_pushed_and_a_pull_request_opened() {
    let mut rig = solo_rig().await;
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    rig.stop().await.unwrap();

    let ItemPhase::InReview { pr, .. } = state.teams()[0].item("1.1".parse().unwrap()).unwrap().phase().clone() else {
        panic!("the item is not in review");
    };
    let branch = format!("agents/claude-1/{}-1.1", tasks[0]);
    assert_eq!((pr.number.get().get(), pr.branch.as_str()), (1, branch.as_str()));
    assert_eq!(rig.remote_tip(&branch), git(&rig.repo, &["rev-parse", &branch]));
    let created = rig.github.calls("POST", &format!("/repos/{SLUG}/pulls"));
    assert_eq!(created.len(), 1);
    let sent = created[0].json();
    assert_eq!(sent["head"], branch);
    assert_eq!(sent["base"], "main");
    assert_eq!(sent["draft"], true);
    assert_eq!(sent["title"], "Item 1.1: The first item");
    let body = sent["body"].as_str().unwrap();
    assert!(body.contains("Do the first thing in the repository."), "{body}");
    assert!(body.contains("- the first thing works"), "{body}");
    assert!(body.contains("passed at"), "{body}");
    assert_eq!(rig.github.calls("POST", "/graphql").len(), 1);
    assert!(!rig.github.pulls()[0].draft);
}

#[tokio::test]
async fn the_pull_request_of_an_item_is_asked_for_two_reviews_of_two_investigators_outside_the_team() {
    let mut rig = solo_rig().await;
    rig.start().await;

    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where(
            "1.1",
            "asked for reviews",
            |phase| matches!(phase, ItemPhase::InReview { reviews, .. } if reviews.len() == 2),
        )
        .await;
    rig.stop().await.unwrap();

    let found = state.team(&team).unwrap();
    let ItemPhase::InReview { reviews, .. } = found.item("1.1".parse().unwrap()).unwrap().phase().clone() else {
        panic!("the item is not in review");
    };
    let mut names: Vec<&str> = reviews.iter().map(|review| review.reviewer.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["inv-r1", "inv-r2"]);
    assert!(reviews.iter().all(|review| review.outcome == ReviewOutcome::Pending));
    assert_eq!(found.reviewers().len(), 2);
    for review in &reviews {
        let task = found.find(&review.task).map(|(_, member)| member.task().clone());
        assert_eq!(task.as_ref(), Some(&review.task));
        let worktree = rig.worktree(&review.task);
        assert_eq!(
            git(&worktree, &["rev-parse", "HEAD"]),
            rig.remote_tip(&format!("agents/claude-1/{}-1.1", found.crew().roster()[0].1.task()))
        );
    }
}

#[tokio::test]
async fn the_prompt_of_a_reviewer_holds_the_pull_request_and_the_items_title_description_and_expected_result() {
    let mut rig = solo_rig().await;
    rig.start().await;

    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where(
            "1.1",
            "asked for reviews",
            |phase| matches!(phase, ItemPhase::InReview { reviews, .. } if reviews.len() == 2),
        )
        .await;
    let reviewer = state.team(&team).unwrap().reviewers()[0].task().clone();
    let prompt = rig.prompt(&reviewer, 1).await;
    rig.stop().await.unwrap();

    assert!(prompt.contains("pull request #1"), "{prompt}");
    assert!(prompt.contains("1.1 — The first item"), "{prompt}");
    assert!(prompt.contains("Do the first thing in the repository."), "{prompt}");
    assert!(prompt.contains("- the first thing works"), "{prompt}");
    assert!(prompt.contains("- run the first thing"), "{prompt}");
    assert!(prompt.contains("VERDICT: APPROVE"), "{prompt}");
    assert!(prompt.contains("Your role: reviewer"), "{prompt}");
}

#[tokio::test]
async fn nothing_is_published_while_the_gate_has_not_passed_at_the_tip_of_the_branch() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "done"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert_eq!(rig.github.requests(), []);
    assert_eq!(rig.state().teams()[0].reviewers().len(), 0);
}

// ---- the gate the harness runs ---------------------------------------------------------------------------------

/// A rig with a solo agent that does what `scenario` says and two reviewers that approve.
async fn gate_rig(scenario: &'static str) -> Rig {
    Rig::new(
        &[
            normal("claude-1", scenario),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await
}

// Rule: a lead that ends DONE without having run the gate gets it run by the harness, and its branch is published.
#[tokio::test]
async fn a_lead_that_is_done_without_a_gate_has_the_gate_run_by_the_harness_and_its_branch_published() {
    let mut rig = gate_rig("commit-clean").await;
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    // The agent ran once: nobody had to tell it to run the gate.
    assert_eq!(rig.kept_runs(&tasks[0]), 1);
    let record = std::fs::read_to_string(rig.home.gate_record_file(&tasks[0])).unwrap();
    assert!(record.contains("\"kind\": \"passed\""), "{record}");
    assert_eq!(rig.github.calls("POST", &format!("/repos/{SLUG}/pulls")).len(), 1);
}

// Rule: a gate that fails is run once more by the harness before the lead is woken: a check that fails for a reason
// outside the change and then passes does not cost a run of the lead, and the branch is published.
#[tokio::test]
async fn a_gate_that_fails_once_and_then_passes_is_run_again_by_the_harness_and_the_lead_is_not_woken() {
    let mut rig = gate_rig("commit-clean").await;
    // A gate that fails the first time it runs in this home and passes afterwards, whatever the tree has.
    let marker = rig.home.root().join("gate-ran-once");
    let flaky = format!(
        "if [ -e {m} ]; then exit 0; else touch {m}; exit 1; fi",
        m = marker.display()
    );
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    assert!(config.contains("test ! -e gate-fails"), "{config}");
    std::fs::write(rig.home.config_file(), config.replace("test ! -e gate-fails", &flaky)).unwrap();
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    // The agent ran once: the harness ran the gate twice and woke nobody.
    assert_eq!(rig.kept_runs(&tasks[0]), 1);
    let record = std::fs::read_to_string(rig.home.gate_record_file(&tasks[0])).unwrap();
    assert!(record.contains("\"kind\": \"passed\""), "{record}");
    assert!(record.contains("gate-2.log"), "{record}");
    assert_eq!(rig.github.calls("POST", &format!("/repos/{SLUG}/pulls")).len(), 1);
}

// Rule: a gate that fails sends the lead back with what the gate said; the fix is gated and published.
#[tokio::test]
async fn a_gate_that_fails_sends_the_lead_back_with_the_reason_and_the_fix_is_published() {
    let mut rig = gate_rig("break,mend").await;
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let prompt = rig.kept_prompt(&tasks[0], 2);
    rig.stop().await.unwrap();

    assert!(
        prompt.contains("THE GATE HAS NOT PASSED (sent back 1 of 3)"),
        "{prompt}"
    );
    assert!(prompt.contains("the gate failed (exit 1) at "), "{prompt}");
    // The log is that of the gate the harness ran once more, which failed as well.
    assert!(prompt.contains("gate-2.log"), "{prompt}");
    assert!(
        prompt.contains(&format!("agents/claude-1/{}-1.1", tasks[0])),
        "{prompt}"
    );
    assert_eq!(rig.kept_runs(&tasks[0]), 2);
    // Only what passed the gate went to GitHub.
    assert_eq!(rig.github.calls("POST", &format!("/repos/{SLUG}/pulls")).len(), 1);
}

// Rule: a lead whose gate never passes is sent back three times; then the human is told, once, and it waits.
#[tokio::test]
async fn a_lead_whose_gate_never_passes_is_sent_back_three_times_and_then_the_human_is_told_once() {
    let mut rig = gate_rig("break").await;
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let notice = rig.notification_with("could not be published").await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert!(notice.starts_with("📕 example\n"), "{notice}");
    assert!(notice.contains("\nStatus: 📕 not published\n"), "{notice}");
    assert!(notice.contains("Note: The pull request of "), "{notice}");
    assert!(
        notice.contains("the gate has not passed at the tip of the branch"),
        "{notice}"
    );
    assert!(notice.contains("failed (exit 1)"), "{notice}");
    assert!(notice.contains("sent back 3 times"), "{notice}");
    // The first run and the three it was sent back for.
    assert_eq!(rig.runs(&tasks[0]), 4);
    let told: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("could not be published"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(rig.github.calls("POST", &format!("/repos/{SLUG}/pulls")).len(), 0);
}

// ---- a reviewer that cannot work ---------------------------------------------------------------------------------

/// One of two reviewers that run it fails; the others approve.
const ONE_FAILS: &str = "fail-first-tool:VERDICT: APPROVE\\nSUMMARY: fine";

// Rule: a reviewer whose task failed is replaced by another free investigator, and the pass is decided by the reviews
// of those that worked.
#[tokio::test]
async fn a_reviewer_that_failed_is_replaced_by_a_free_investigator_and_the_pull_request_is_merged() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", ONE_FAILS),
            investigator("inv-r2", ONE_FAILS),
            investigator("inv-r3", ONE_FAILS),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    let state = rig.state();
    let reviewers = state.team(&team).unwrap().reviewers();
    let failed: Vec<_> = reviewers
        .iter()
        .filter(|member| member.status() == TaskStatus::Failed)
        .collect();
    // All three investigators were asked: the two that were drawn, and the third for the one that failed.
    assert_eq!(reviewers.len(), 3, "{reviewers:?}");
    assert_eq!(failed.len(), 1, "{reviewers:?}");
    // The two reviews that count are approvals, and none is by the reviewer that failed.
    let reviews = rig.github.reviews(1);
    assert_eq!(reviews.len(), 2, "{reviews:?}");
    assert!(rig.notifications().iter().all(|text| !text.contains("gave no verdict")));
}

// Rule: when no investigator is free to take the review of a reviewer that failed, the human is told, once.
#[tokio::test]
async fn a_reviewer_that_failed_with_no_investigator_free_is_told_to_the_human_once() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", ONE_FAILS),
            investigator("inv-r2", ONE_FAILS),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let notice = rig.notification_with("gave no verdict on pull request 1").await;
    looked_again(&rig).await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert!(
        notice.contains("its task is failed and no other investigator is free to take the review"),
        "{notice}"
    );
    let told: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("gave no verdict"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
}

// Rule: a round whose reviewer failed and has no free investigator to replace it says what it waits for.
#[tokio::test]
async fn a_round_whose_failed_reviewer_has_nobody_to_replace_it_waits_for_a_free_investigator() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", ONE_FAILS),
            investigator("inv-r2", ONE_FAILS),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.notification_with("gave no verdict on pull request 1").await;
    rig.state_where("both reviewer results to be recorded", |state| {
        let team = &state.teams()[0];
        team.reviewers()
            .iter()
            .all(|reviewer| matches!(reviewer.status(), TaskStatus::Waiting | TaskStatus::Failed))
            && team.items().iter().any(|item| {
                matches!(item.phase(), ItemPhase::InReview { reviews, .. }
                    if reviews.iter().any(|review| matches!(review.outcome, ReviewOutcome::Submitted { .. })))
            })
    })
    .await;
    looked_again(&rig).await;
    let state = rig.state();
    let round = state.teams()[0].rounds()[0].id().clone();
    let mut shown = Vec::new();
    crate::commands::status::status(
        &mut crate::client::Connection::connect(&rig.home.socket_file())
            .await
            .unwrap(),
        Some(agent_core::protocol::Target::Round(round)),
        &mut shown,
    )
    .await
    .unwrap();
    rig.stop().await.unwrap();

    let shown = String::from_utf8(shown).unwrap();
    assert!(shown.contains(", waits for a free independent investigator"), "{shown}");
}

// ---- a team that sleeps ------------------------------------------------------------------------------------------

// Rule: a lead that sleeps on an unfinished item with nobody at work is woken and told so; after two wake-ups that
// change nothing the human is told, once.
#[tokio::test]
async fn a_team_that_sleeps_with_its_item_unfinished_has_its_lead_woken_twice_and_then_the_human_is_told() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "sleep"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await;
    rig.wake_sleeping_teams();
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let notice = rig.notification_with("sleeps with item 1.1 unfinished").await;
    looked_again(&rig).await;
    let second = rig.prompt(&tasks[0], 2).await;
    let third = rig.prompt(&tasks[0], 3).await;
    rig.stop().await.unwrap();

    assert!(
        second.contains(&format!(
            "NOBODY IN YOUR TEAM IS WORKING (team {team}, woken for it 1 of 2)"
        )),
        "{second}"
    );
    assert!(second.contains("Item 1.1 is not finished"), "{second}");
    assert!(
        second.contains(&format!(
            "- claude-1 (solo, task {}): waiting; its last run ended at ",
            tasks[0]
        )),
        "{second}"
    );
    assert!(second.contains("with: STATUS: SLEEPING"), "{second}");
    assert!(third.contains("woken for it 2 of 2"), "{third}");
    assert!(notice.starts_with("💤 example\n"), "{notice}");
    assert!(notice.contains("\nStatus: 💤 team asleep\n"), "{notice}");
    assert!(
        notice.contains(&format!("Note: Team {team} sleeps with item 1.1 unfinished")),
        "{notice}"
    );
    assert!(notice.contains(&format!("agent say {} ", tasks[0])), "{notice}");
    assert!(notice.contains(&format!("agent stop {team}")), "{notice}");
    // The first run and the two it was woken for; the human is told once.
    assert_eq!(rig.runs(&tasks[0]), 3);
    let told: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("sleeps with item"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
}

// Rule: a lead that sleeps is given the time a team may sleep: until then it is left alone.
#[tokio::test]
async fn a_team_that_has_not_slept_as_long_as_it_may_is_left_alone() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "sleep"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    looked_again(&rig).await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert_eq!(rig.runs(&tasks[0]), 1);
}

// Rule: when the lead is done and an item stands behind a failed member, the human is told immediately.
#[tokio::test]
async fn a_team_whose_lead_is_done_and_item_stands_behind_failed_member_tells_human_immediately() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,work"),
            normal("claude-1", "fail"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    rig.wake_sleeping_teams();
    rig.start().await;

    let (team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    rig.status_is(&tasks[1], TaskStatus::Failed).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;

    let notice = rig.notification_with("waits with item 1.1 behind failed member").await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert!(notice.starts_with("💤 example\n"), "{notice}");
    assert!(notice.contains("\nStatus: 💤 team asleep\n"), "{notice}");
    assert!(
        notice.contains(&format!(
            "Note: Team {team} waits with item 1.1 behind failed member claude-1"
        )),
        "{notice}"
    );
    let say_pos = notice
        .find(&format!("agent say {} ", tasks[1]))
        .expect("say member task");
    let resume_pos = notice
        .find(&format!("agent resume {}", tasks[1]))
        .expect("resume member task");
    assert!(
        say_pos < resume_pos,
        "agent say must come before agent resume in {notice}"
    );
    assert!(notice.contains(&format!("agent stop {team}")), "{notice}");

    let told: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("behind failed member"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
}

// Rule: a member with nostatus,work is asked again in the same session with short prompt, no notices, then PR.
#[tokio::test]
async fn member_nostatus_work_same_session_short_prompt_no_notices_then_pr() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,integrate,fix-work"),
            normal("claude-1", "nostatus,work"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    rig.wake_sleeping_teams();
    rig.start().await;

    let (team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;

    rig.status_is(&tasks[1], TaskStatus::Waiting).await;
    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let _merged = rig.notification_with("Status: 🟣 merged").await;

    assert_eq!(rig.runs(&tasks[1]), 2);
    let prompt2 = rig.prompt(&tasks[1], 2).await;
    assert_eq!(
        prompt2.trim(),
        "Your previous run ended without a `STATUS:` line. Continue in this session from where you stopped: do not redo work already done, finish any open work, and select your true `STATUS:` line (`DONE`, `SLEEPING`, `QUESTIONS`, or `FAILED`) following the rules of your first message."
    );

    let state = rig.state();
    let member = state
        .team(&team)
        .unwrap()
        .crew()
        .roster()
        .into_iter()
        .find(|(_, m)| m.task() == &tasks[1])
        .unwrap()
        .1;
    let runs = member.runs();
    assert_eq!(runs.len(), 2);
    assert!(runs[0].session().is_some());
    assert_eq!(runs[0].session(), runs[1].session());

    let messages = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap_or_default();
    assert!(
        !messages.contains("member_failed") && !messages.contains("member_no_status"),
        "unexpected failure message on bus during retry: {messages}"
    );

    let failures: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|n| n.contains("failed") || n.contains("no STATUS"))
        .collect();
    assert!(failures.is_empty(), "unexpected failure notices: {failures:?}");

    rig.stop().await.unwrap();
}

// Rule: a coordinator with first run without status is asked again and succeeds.
#[tokio::test]
async fn coordinator_first_nostatus_then_success() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "nostatus,sleep,integrate"),
            normal("claude-1", "work"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    rig.wake_sleeping_teams();
    rig.start().await;

    let (_team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;

    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let _merged = rig.notification_with("Status: 🟣 merged").await;

    assert_eq!(rig.runs(&tasks[0]), 3);
    let prompt2 = rig.prompt(&tasks[0], 2).await;
    assert_eq!(
        prompt2.trim(),
        "Your previous run ended without a `STATUS:` line. Continue in this session from where you stopped: do not redo work already done, finish any open work, and select your true `STATUS:` line (`DONE`, `SLEEPING`, `QUESTIONS`, or `FAILED`) following the rules of your first message."
    );

    let failures: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|n| n.contains("failed") || n.contains("no STATUS"))
        .collect();
    assert!(failures.is_empty(), "unexpected failure notices: {failures:?}");

    rig.stop().await.unwrap();
}

// Rule: a member with nostatus alone has three runs and then fails, with single human notice and item notice.
#[tokio::test]
async fn member_with_nostatus_alone_has_three_runs_and_fails_with_item_branch_notice() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "nostatus"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    // The rungs of a new session and of a takeover are off: this test is about the retries of the same session.
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    config.push_str("[replacement]\nnew_sessions = 0\nmode = \"off\"\n");
    std::fs::write(rig.home.config_file(), config).unwrap();
    rig.start().await;

    let (_team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;

    rig.status_is(&tasks[1], TaskStatus::Failed).await;
    assert_eq!(rig.runs(&tasks[1]), 3);

    rig.wait_for("the exhausted member failure notice to be delivered", || {
        rig.notifications()
            .iter()
            .any(|text| text.contains("failed") || text.contains("no STATUS"))
    })
    .await;

    let told: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("failed") || text.contains("no STATUS"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");

    rig.wait_for("the exhausted member failure to reach the coordinator", || {
        std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl"))
            .expect("read the team bus messages")
            .contains("member_no_status")
    })
    .await;
    let messages = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap_or_default();
    assert!(
        messages.contains("member_no_status")
            && messages.contains("1.1")
            && messages.contains(&format!("agents/claude-1/{}-1.1", tasks[1])),
        "coordinator message must contain member_no_status, item 1.1 and branch: {messages}"
    );

    rig.stop().await.unwrap();
}

// Rule: restart after second no-status does not give a fourth run.
#[tokio::test]
async fn restart_after_second_no_status_does_not_give_a_fourth_run() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "nostatus-hold-2"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    // The rungs of a new session and of a takeover are off: this test is about the retries of the same session.
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    config.push_str("[replacement]\nnew_sessions = 0\nmode = \"off\"\n");
    // The run the restart cuts is resumed in its session: the retries of that session are what is counted.
    config.push_str("[restart]\nsession = \"same\"\n");
    // The rig's clock ticks once per reading, so a slow machine ages the team: it must not be removed as idle (issue 218)
    // while the test reads its state and its worktree.
    config.push_str("[limits]\nidle_team_minutes = 0\n");
    std::fs::write(rig.home.config_file(), config).unwrap();
    rig.start().await;

    let (team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;

    rig.wait_for("run 2 of member started", || rig.runs(&tasks[1]) >= 2)
        .await;

    rig.stop().await.unwrap();

    let worktree = rig.worktree(&tasks[1]);
    std::fs::write(worktree.join(".fake-continue"), "").unwrap();
    rig.start().await;

    rig.status_is(&tasks[1], TaskStatus::Failed).await;
    // Wait for the state the assertions below read, not for the order of two files: the third run counted by the fake CLI
    // and recorded as ended in the state (issue 218).
    rig.wait_for("the third run of the member to be counted", || rig.runs(&tasks[1]) >= 3)
        .await;
    rig.state_where(
        "the third run of the member recorded as the end of its retries",
        |state| {
            state
                .find_task(&tasks[1])
                .is_some_and(|found| found.member.runs().len() == 3 && found.member.status() == TaskStatus::Failed)
        },
    )
    .await;
    assert_eq!(rig.runs(&tasks[1]), 3);

    let state_after = rig.state();
    let member_after = state_after
        .team(&team)
        .unwrap()
        .crew()
        .roster()
        .into_iter()
        .find(|(_, m)| m.task() == &tasks[1])
        .unwrap()
        .1;
    assert_eq!(member_after.runs().len(), 3);
    assert_eq!(member_after.status(), TaskStatus::Failed);

    rig.stop().await.unwrap();
}

// Rule: lead DONE blocked notice dedup, resume member with status then PR.
#[tokio::test]
async fn lead_done_blocked_notice_dedup_resume_member_with_status_then_pr() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,done,integrate"),
            normal("claude-1", "fail-first-tool:member failed,work"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    rig.wake_sleeping_teams();
    // A declared FAILED ends the task here, as it did before the ladder took it: `mode = "off"`.
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    config.push_str("\n[replacement]\nmode = \"off\"\n");
    std::fs::write(rig.home.config_file(), config).unwrap();
    rig.start().await;

    let (_team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    rig.status_is(&tasks[1], TaskStatus::Failed).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;

    let _notice = rig.notification_with("waits with item 1.1 behind failed member").await;
    looked_again(&rig).await;

    // Only notified once while blocked
    let told: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("behind failed member"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");

    // Resume member: member does work, lead finishes round, PR merged
    rig.resume(&tasks[1]).await;
    rig.status_is(&tasks[1], TaskStatus::Waiting).await;
    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let _merged = rig.notification_with("Status: 🟣 merged").await;

    rig.stop().await.unwrap();
}

// Rule: re-failure reset: resuming clears dedup, so failing again notifies again.
#[tokio::test]
async fn refailure_reset_notifies_again_after_resume_and_second_failure() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,done"),
            normal("claude-1", "fail,fail"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    rig.wake_sleeping_teams();
    rig.start().await;

    let (_team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    rig.status_is(&tasks[1], TaskStatus::Failed).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;

    let _notice = rig.notification_with("waits with item 1.1 behind failed member").await;
    looked_again(&rig).await;

    // Resume member: member fails a second time
    rig.resume(&tasks[1]).await;
    rig.status_is(&tasks[1], TaskStatus::Failed).await;
    rig.wait_for("tasks[0] run 3", || rig.runs(&tasks[0]) >= 3).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    looked_again(&rig).await;

    rig.wait_for("the second failure's standing-item notice to be delivered", || {
        rig.notifications()
            .iter()
            .filter(|text| text.contains("behind failed member"))
            .count()
            == 2
    })
    .await;

    let told: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("behind failed member"))
        .collect();
    assert_eq!(told.len(), 2, "{told:?}");

    rig.stop().await.unwrap();
}

// Rule: when lead.done is false and a failed member owns an unfinished item, ordinary sleeping-team handling wakes twice then tells human team asleep.
#[tokio::test]
async fn sleeping_team_with_failed_member_and_undone_lead_notifies_team_asleep() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,sleep,sleep"),
            normal("claude-1", "fail"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    rig.wake_sleeping_teams();
    rig.start().await;

    let (_team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;

    rig.status_is(&tasks[1], TaskStatus::Failed).await;
    rig.wait_for("inv-lead runs 3", || rig.runs(&tasks[0]) >= 3).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;

    let notice = rig.notification_with("sleeps with item 1.1 unfinished").await;
    assert!(notice.contains("sleeps with item 1.1 unfinished"), "{notice}");

    rig.stop().await.unwrap();
}

// Rule: resuming an unrelated task or another member does not clear blocked item dedup for members still failed.
#[tokio::test]
async fn unrelated_resume_does_not_clear_blocked_dedup_for_other_failed_members() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "done,done"),
            normal("claude-1", "fail,fail"),
            normal("claude-2", "fail"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    rig.wake_sleeping_teams();
    rig.start().await;

    let (_team, tasks) = rig
        .run(
            &["inv-lead", "claude-1", "claude-2"],
            PARALLEL,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;

    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    rig.status_is(&tasks[1], TaskStatus::Failed).await;
    rig.status_is(&tasks[2], TaskStatus::Failed).await;

    let _notice_1 = rig.notification_with("item 1.1 behind failed member claude-1").await;
    let _notice_2 = rig.notification_with("item 2.1 behind failed member claude-2").await;
    looked_again(&rig).await;

    // Resuming claude-1 clears only claude-1's item (1.1), NOT claude-2's item (2.1)
    let lead_runs = rig.runs(&tasks[0]);
    rig.resume(&tasks[1]).await;
    rig.status_is(&tasks[1], TaskStatus::Failed).await;
    rig.wait_for("tasks[0] to run again", || rig.runs(&tasks[0]) > lead_runs)
        .await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    looked_again(&rig).await;

    let told_2_1: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|t| t.contains("item 2.1 behind failed member claude-2"))
        .collect();
    assert_eq!(
        told_2_1.len(),
        1,
        "item 2.1 must not be re-announced on claude-1 resume: {told_2_1:?}"
    );

    rig.wait_for("the second blocked notice for the resumed member", || {
        rig.notifications()
            .iter()
            .filter(|text| text.contains("item 1.1 behind failed member claude-1"))
            .count()
            == 2
    })
    .await;

    // claude-1 failed a second time: 1.1 IS re-announced
    let told_1_1: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|t| t.contains("item 1.1 behind failed member claude-1"))
        .collect();
    assert_eq!(
        told_1_1.len(),
        2,
        "item 1.1 must be re-announced after claude-1 refailure: {told_1_1:?}"
    );

    rig.stop().await.unwrap();
}

// ---- reviews and the merge -----------------------------------------------------------------------------------

use agent_core::state::Completion;

use super::rig::CHAIN;

/// The reviewers that approve whatever they are asked to review.
const APPROVING: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

/// A reviewer whose first run reports FAILED without calling a tool, and whose retried run approves: the review thus
/// counts from the second run, and the reviewer is not failed nor replaced.
const FAILS_THEN_APPROVES: &str = "fail,done:VERDICT: APPROVE\\nSUMMARY: fine";

/// A rig with a solo agent that does two items one after the other and two reviewers that approve both.
async fn approving_rig() -> Rig {
    Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await
}

/// The phase of item `id` of the only team.
fn phase_of(state: &agent_core::state::State, id: &str) -> ItemPhase {
    state.teams()[0].item(id.parse().unwrap()).unwrap().phase().clone()
}

#[tokio::test]
async fn two_approving_reviews_merge_the_pull_request_through_the_api_at_the_head_they_reviewed() {
    let mut rig = approving_rig().await;
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], CHAIN, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let merged_notice = rig.notification_with("Status: 🟣 merged").await;
    assert!(merged_notice.starts_with("🟣 example\n"), "{merged_notice}");
    assert!(merged_notice.contains("Status: 🟣 merged"), "{merged_notice}");
    assert!(merged_notice.contains("Note: Pull request 1 of "), "{merged_notice}");
    assert!(merged_notice.contains("/pull/1"), "{merged_notice}");
    assert!(merged_notice.contains("1.1"), "{merged_notice}");

    rig.stop().await.unwrap();
    rig.start().await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    let merged_notifications: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|n| n.starts_with("🟣 example\n") && n.contains("Note: Pull request 1 of"))
        .collect();
    assert_eq!(
        merged_notifications.len(),
        1,
        "merged notification was repeated after restart: {merged_notifications:?}"
    );

    let ItemPhase::Done { completion } = phase_of(&state, "1.1") else {
        panic!("item 1.1 is not done");
    };
    let Completion::Merged { pr, .. } = completion else {
        panic!("item 1.1 was not merged");
    };
    assert_eq!(pr.number.get().get(), 1);
    let merges = rig.github.calls("PUT", &format!("/repos/{SLUG}/pulls/1/merge"));
    assert_eq!(merges.len(), 1);
    let sent = merges[0].json();
    assert_eq!(sent["merge_method"], "merge");
    let branch = format!("agents/claude-1/{}-1.1", tasks[0]);
    assert_eq!(sent["sha"], git(&rig.origin, &["rev-parse", &branch]));
    let reviewers: Vec<_> = state
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .map(|member| member.task().clone())
        .collect();
    assert_eq!(reviewers.len(), 2);
    assert_eq!(rig.github.reviews(1).len(), 2);
}

// Rule: a run of a reviewer that reported FAILED without calling a tool is retried once too: the reviewer keeps its
// place, approves from its retried run, and the merge happens on the two reviews.
#[tokio::test]
async fn a_reviewer_run_that_failed_without_a_tool_is_retried_once_and_still_approves() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", FAILS_THEN_APPROVES),
            investigator("inv-r2", FAILS_THEN_APPROVES),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    let ItemPhase::Done { completion } = phase_of(&state, "1.1") else {
        panic!("item 1.1 is not done");
    };
    let Completion::Merged { .. } = completion else {
        panic!("item 1.1 was not merged");
    };
    let reviews = rig.github.reviews(1);
    assert_eq!(reviews.len(), 2, "{reviews:?}");
    for review in &reviews {
        assert_eq!(review["event"], "COMMENT");
        assert!(review["body"].as_str().unwrap().contains("APPROVED"), "{review}");
    }
    assert_eq!(
        rig.github.calls("PUT", &format!("/repos/{SLUG}/pulls/1/merge")).len(),
        1
    );
    let reviewers = state.team(&team).unwrap().reviewers();
    assert_eq!(reviewers.len(), 2, "{reviewers:?}");
    for member in reviewers {
        assert_ne!(member.status(), TaskStatus::Failed, "{member:?}");
        let task = member.task();
        assert_eq!(rig.kept_runs(task), 2, "the reviewer was retried once: {member:?}");
        let second = rig.kept_prompt(task, 2);
        assert!(
            second.contains("did not offer or did not use the tools of the bus"),
            "{second}"
        );
    }
}

#[tokio::test]
async fn the_review_of_a_reviewer_is_posted_on_the_pull_request_as_a_comment_with_its_report_and_kept() {
    let mut rig = approving_rig().await;
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], CHAIN, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    let branch = format!("agents/claude-1/{}-1.1", tasks[0]);
    let head = rig.remote_tip("main");
    assert_ne!(head, "");
    let posted = rig.github.reviews(1);
    assert_eq!(posted.len(), 2);
    for review in &posted {
        assert_eq!(review["event"], "COMMENT");
        assert_eq!(review["commit_id"], git(&rig.origin, &["rev-parse", &branch]));
        let body = review["body"].as_str().unwrap();
        assert!(body.contains("APPROVED"), "{body}");
        assert!(!body.contains("VERDICT: APPROVE"), "{body}");
        assert!(body.contains("SUMMARY: fine"), "{body}");
        assert!(!body.contains("STATUS: DONE"), "{body}");
        assert!(body.contains("inv-r"), "{body}");
    }
    for member in state.team(&team).unwrap().reviewers() {
        let kept = std::fs::read_to_string(rig.home.review_report_file(
            member.task(),
            agent_core::state::PrNumber::new(std::num::NonZeroU32::MIN),
            0,
        ))
        .unwrap();
        assert!(kept.starts_with("VERDICT: APPROVE"), "{kept}");
    }
}

#[tokio::test]
async fn the_next_item_starts_from_what_was_merged_and_is_published_in_its_turn() {
    let mut rig = approving_rig().await;
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], CHAIN, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where("1.2", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    rig.stop().await.unwrap();

    let ItemPhase::InReview { pr, .. } = phase_of(&state, "1.2") else {
        panic!("item 1.2 is not in review");
    };
    let second = format!("agents/claude-1/{}-1.2", tasks[0]);
    assert_eq!((pr.number.get().get(), pr.branch.as_str()), (2, second.as_str()));
    // The first pull request was merged into the remote's main; the second item was started from it.
    let merged = rig.remote_tip("main");
    let started_from_it = std::process::Command::new("git")
        .args(["merge-base", "--is-ancestor", &merged, &second])
        .current_dir(&rig.repo)
        .status()
        .unwrap();
    assert!(started_from_it.success(), "{merged} is not part of {second}");
}

#[tokio::test]
async fn a_reviewer_that_gave_its_review_waits_and_reviews_the_next_pull_request_in_the_same_task() {
    let mut rig = approving_rig().await;
    rig.start().await;

    let (team, _) = rig.run(&["claude-1"], CHAIN, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where(
            "1.2",
            "asked for reviews",
            |phase| matches!(phase, ItemPhase::InReview { reviews, .. } if reviews.len() == 2),
        )
        .await;
    rig.stop().await.unwrap();

    let found = state.team(&team).unwrap();
    assert_eq!(found.reviewers().len(), 2);
    let ItemPhase::InReview { reviews, .. } = phase_of(&state, "1.2") else {
        panic!("item 1.2 is not in review");
    };
    let mut asked: Vec<_> = reviews.iter().map(|review| review.task.clone()).collect();
    let mut known: Vec<_> = found.reviewers().iter().map(|member| member.task().clone()).collect();
    asked.sort();
    known.sort();
    assert_eq!(asked, known);
}

#[tokio::test]
async fn when_every_item_is_merged_the_team_ends_its_reviewers_are_closed_and_the_human_is_told() {
    let mut rig = approving_rig().await;
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], CHAIN, MergeMode::Autopilot, None).await;
    let notice = rig.notification_with("is finished").await;
    let state = rig
        .state_where("every task to be done", |state| {
            state.team(&team).is_some_and(|found| {
                found
                    .reviewers()
                    .iter()
                    .all(|member| member.status() == TaskStatus::Done)
                    && found
                        .crew()
                        .roster()
                        .iter()
                        .all(|(_, member)| member.status() == TaskStatus::Done)
            })
        })
        .await;
    rig.stop().await.unwrap();

    assert!(notice.starts_with("✅ example\n"), "{notice}");
    assert!(notice.contains(&format!("Note: Team {team} is finished")), "{notice}");
    let found = state.team(&team).unwrap();
    for id in ["1.1", "1.2"] {
        assert!(
            matches!(
                found.item(id.parse().unwrap()).unwrap().phase(),
                ItemPhase::Done {
                    completion: Completion::Merged { .. }
                }
            ),
            "item {id}"
        );
    }
    assert_eq!(
        rig.github.calls("PUT", &format!("/repos/{SLUG}/pulls/2/merge")).len(),
        1
    );
    // Both items are in the remote's main.
    let second = format!("agents/claude-1/{}-1.2", tasks[0]);
    assert_eq!(rig.remote_tip("main"), git(&rig.repo, &["rev-parse", &second]));
}

#[tokio::test]
async fn a_report_without_a_verdict_is_asked_for_again_and_then_counts() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator(
                "inv-r1",
                "done:I read it and it looks fine.,verify:VERDICT: APPROVE\\nSUMMARY: fine",
            ),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    let silent = state
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .find(|member| member.agent().name() == "inv-r1")
        .map(|member| member.task().clone())
        .unwrap();
    assert_eq!(rig.runs(&silent), 2);
    let second = rig.prompt(&silent, 2).await;
    assert!(second.contains("Your report has no verdict"), "{second}");
}

/// A reviewer that always asks for changes.
const CHANGES: &str = "verify:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/lib.rs:7 — the case is untested → add coverage\\n   CHECK: read src/lib.rs:7";

#[tokio::test]
async fn a_request_for_changes_sends_the_item_back_to_its_lead_for_a_fix_pass_that_records_the_reviews() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-work"),
            investigator("inv-r1", CHANGES),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .state_where("a fix pass", |state| {
            state
                .team(&team)
                .and_then(|found| found.item("1.1".parse().unwrap()))
                .is_some_and(|progress| !progress.fix_passes().is_empty())
        })
        .await;
    rig.stop().await.unwrap();

    let progress = state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap();
    let pass = &progress.fix_passes()[0];
    assert!(
        pass.requested_by.iter().any(|review| matches!(
            review.outcome,
            ReviewOutcome::Submitted {
                verdict: agent_core::status::ReviewVerdict::RequestChanges,
                ..
            }
        )),
        "{pass:?}"
    );
    let branch = format!("agents/claude-1/{}-1.1", tasks[0]);
    // Nothing is merged while a reviewer asks for changes.
    assert_eq!(rig.github.calls("PUT", &format!("/repos/{SLUG}/pulls/1/merge")), []);
    assert_ne!(rig.remote_tip("main"), rig.remote_tip(&branch));
}

// ---- fix passes ----------------------------------------------------------------------------------------------

/// A reviewer that asks for changes the first time and approves afterwards.
const CHANGES_ONCE: &str = "verify:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/lib.rs:7 — the case is untested → add coverage\\n   CHECK: read src/lib.rs:7,verify:VERDICT: APPROVE\\nSUMMARY: fixed";

/// A rig with a solo agent that works twice on its item (the second time is the fix pass), a reviewer that asks for
/// changes once and one that approves.
async fn fixing_rig(fix_passes: u32) -> Rig {
    Rig::new(
        &[
            normal("claude-1", "work,fix-work"),
            investigator("inv-r1", CHANGES_ONCE),
            investigator("inv-r2", APPROVING),
        ],
        fix_passes,
        false,
    )
    .await
}

#[tokio::test]
async fn the_lead_is_given_the_fix_pass_with_the_findings_of_the_reviewers() {
    let mut rig = fixing_rig(5).await;
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let prompt = rig.prompt(&tasks[0], 2).await;
    rig.stop().await.unwrap();

    assert!(prompt.contains("THE REVIEWERS ASKED FOR CHANGES"), "{prompt}");
    assert!(prompt.contains("pull request #1, fix pass 1 of 5"), "{prompt}");
    assert!(
        prompt.contains("1. [MAJOR] TDD-2 src/lib.rs:7 — the case is untested"),
        "{prompt}"
    );
    assert!(prompt.contains("inv-r1"), "{prompt}");
    assert!(
        prompt.contains(&format!("agents/claude-1/{}-1.1", tasks[0])),
        "{prompt}"
    );
    assert!(prompt.contains("agent gate"), "{prompt}");
}

// Rule: a review pass is decided when both reviews are in: the verdicts may differ, and the lead gets every report at
// once. A reviewer that is slower than one that asked for changes is waited for, and reviews the fix in its turn.
#[tokio::test]
async fn a_request_for_changes_waits_for_the_other_review_and_the_lead_is_given_both_reports() {
    let slow = "late-verify:VERDICT: APPROVE\\nSUMMARY: looks fine to me,verify:VERDICT: APPROVE\\nSUMMARY: fine";
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-work"),
            investigator("inv-r1", CHANGES_ONCE),
            investigator("inv-r2", slow),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let prompt = rig.prompt(&tasks[0], 2).await;
    let state = rig
        .item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    assert!(prompt.contains("fix pass 1 of 5"), "{prompt}");
    assert!(
        prompt.contains("1. [MAJOR] TDD-2 src/lib.rs:7 — the case is untested"),
        "{prompt}"
    );
    assert!(prompt.contains("inv-r2"), "{prompt}");
    assert!(prompt.contains("SUMMARY: looks fine to me"), "{prompt}");
    let found = state.team(&team).unwrap();
    let progress = found.item("1.1".parse().unwrap()).unwrap();
    // One fix pass, asked for when both reviews were in: none of its reviews was left pending.
    assert_eq!(progress.fix_passes().len(), 1);
    let pass = &progress.fix_passes()[0];
    assert_eq!(pass.requested_by.len(), 2, "{pass:?}");
    assert!(
        pass.requested_by
            .iter()
            .all(|review| matches!(review.outcome, ReviewOutcome::Submitted { .. })),
        "{pass:?}"
    );
    // The same two investigators reviewed the fix: nobody was drawn in their place.
    assert_eq!(found.reviewers().len(), 2, "{:?}", found.reviewers());
    assert_eq!(rig.github.reviews(1).len(), 4);
}

#[tokio::test]
async fn a_fixed_branch_updates_the_pull_request_and_is_reviewed_again_until_it_is_merged() {
    let mut rig = fixing_rig(5).await;
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    // One pull request, its findings table, and the update comment for the second push.
    assert_eq!(rig.github.calls("POST", &format!("/repos/{SLUG}/pulls")).len(), 1);
    let comments = rig.github.comments(1);
    assert_eq!(comments.len(), 2, "{comments:?}");
    assert!(comments[1].contains("The branch was updated to"), "{}", comments[1]);
    let branch = format!("agents/claude-1/{}-1.1", tasks[0]);
    assert!(comments[1].contains(&rig.remote_tip(&branch)), "{}", comments[1]);
    // Four reviews were posted: two on the first head, two on the fixed one.
    assert_eq!(rig.github.reviews(1).len(), 4);
    let merges = rig.github.calls("PUT", &format!("/repos/{SLUG}/pulls/1/merge"));
    assert_eq!(merges.len(), 1);
    assert_eq!(merges[0].json()["sha"], rig.remote_tip(&branch));
    let progress = state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap();
    assert_eq!(progress.fix_passes().len(), 1);
    // The reports of the second review pass are kept apart from those of the first.
    for member in state.team(&team).unwrap().reviewers() {
        let number = agent_core::state::PrNumber::new(std::num::NonZeroU32::MIN);
        assert!(rig.home.review_report_file(member.task(), number, 0).exists());
        assert!(rig.home.review_report_file(member.task(), number, 1).exists());
    }
}

// Rule: a fix that origin has already (the agent pushed it itself, or GitHub was slow to show the harness's own push)
// is still a fix the reviewers have not seen: it goes to them.
#[tokio::test]
async fn a_fix_that_is_on_origin_already_is_still_reviewed_again() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-work-pushed"),
            investigator("inv-r1", CHANGES_ONCE),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    let comments = rig.github.comments(1);
    assert_eq!(comments.len(), 2, "{comments:?}");
    let branch = format!("agents/claude-1/{}-1.1", tasks[0]);
    assert!(comments[1].contains(&rig.remote_tip(&branch)), "{}", comments[1]);
    assert_eq!(rig.github.reviews(1).len(), 4);
}

#[tokio::test]
async fn a_fix_pass_whose_gate_has_not_passed_does_not_update_the_pull_request() {
    let mut rig = Rig::new(
        &[
            // The second run, the fix pass, commits nothing and records no gate.
            normal("claude-1", "work,fix-done"),
            investigator("inv-r1", CHANGES_ONCE),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.prompt(&tasks[0], 2).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert_eq!(rig.github.comments(1).len(), 1);
    assert!(rig.github.comments(1)[0].starts_with("<!-- agent-findings -->"));
    assert_eq!(rig.github.reviews(1).len(), 2);
    assert!(matches!(phase_of(&rig.state(), "1.1"), ItemPhase::Fixing { .. }));
}

// ---- the human ------------------------------------------------------------------------------------------------

use agent_core::protocol::{AnswerInput, AnswerList, AnswerRequest};
use agent_core::questions::Verdict;

/// Answers questions number `number` of `task` with `ok`, as the human does.
async fn accept(rig: &Rig, task: &agent_core::ids::TaskId, number: u32) {
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: std::num::NonZeroU32::MIN,
        verdict: Verdict::from_text("ok").unwrap().unwrap(),
    }])
    .unwrap();
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Answer(AnswerRequest {
                task: task.clone(),
                number: std::num::NonZeroU32::new(number).unwrap(),
                answers,
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
}

/// A rig in which the only reviewer that matters always asks for changes and one pass is allowed, with a solo agent that
/// works on the item, fixes it once, and then does what `third` says.
async fn exhausting_rig(solo: &'static str) -> Rig {
    Rig::new(
        &[
            normal("claude-1", solo),
            investigator("inv-r1", CHANGES),
            investigator("inv-r2", APPROVING),
        ],
        1,
        false,
    )
    .await
}

#[tokio::test]
async fn when_the_fix_passes_are_used_up_the_lead_is_asked_to_put_the_question_to_the_human() {
    let mut rig = exhausting_rig("work,fix-work,ask").await;
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig.status_is(&tasks[0], TaskStatus::Questions).await;
    let prompt = rig.prompt(&tasks[0], 3).await;
    let notice = rig.notification_with("has questions").await;
    assert!(notice.starts_with("❓ example\n"), "{notice}");
    assert!(notice.contains("Status: ❓ waiting for answers"), "{notice}");
    assert!(notice.contains("Task: "), "{notice}");
    rig.stop().await.unwrap();

    assert!(
        prompt.contains("THE REVIEWERS STILL ASK FOR CHANGES (pull request #1)"),
        "{prompt}"
    );
    assert!(prompt.contains("The team used its 1 fix passes"), "{prompt}");
    assert!(
        prompt.contains("1. [MAJOR] TDD-2 src/lib.rs:7 — the case is untested"),
        "{prompt}"
    );
    assert!(prompt.contains("questions-1.md"), "{prompt}");
    let found = &state.teams()[0];
    assert!(matches!(
        found.item("1.1".parse().unwrap()).unwrap().phase(),
        ItemPhase::InReview { .. }
    ));
    assert_eq!(found.item("1.1".parse().unwrap()).unwrap().fix_passes().len(), 1);
    assert!(found.crew().roster()[0].1.open_question().is_some());
    assert!(notice.contains("questions-1.md"), "{notice}");
    assert_eq!(rig.github.calls("PUT", &format!("/repos/{SLUG}/pulls/1/merge")), []);
}

#[tokio::test]
async fn the_humans_answer_starts_one_more_fix_pass_with_the_findings_and_the_answer() {
    let mut rig = exhausting_rig("work,fix-work,ask,fix-work").await;
    rig.start().await;

    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    accept(&rig, &tasks[0], 1).await;
    let prompt = rig.prompt(&tasks[0], 4).await;
    let state = rig
        .state_where("a second fix pass", |state| {
            state
                .team(&team)
                .and_then(|found| found.item("1.1".parse().unwrap()))
                .is_some_and(|progress| progress.fix_passes().len() >= 2)
        })
        .await;
    rig.stop().await.unwrap();

    assert!(prompt.contains("THE REVIEWERS ASKED FOR CHANGES"), "{prompt}");
    assert!(prompt.contains("fix pass 2 of 1"), "{prompt}");
    assert!(
        prompt.contains("1. [MAJOR] TDD-2 src/lib.rs:7 — the case is untested"),
        "{prompt}"
    );
    assert!(
        prompt.contains("What should the team do about the pull request?"),
        "{prompt}"
    );
    let progress = state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap();
    assert_eq!(progress.fix_passes().len(), 2);
}

#[tokio::test]
async fn a_lead_that_ends_without_the_question_leaves_the_human_told_directly_once() {
    let mut rig = exhausting_rig("work,fix-work,done").await;
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.prompt(&tasks[0], 3).await;
    let notice = rig.notification_with("needs your decision").await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert!(notice.starts_with("❓ example\n"), "{notice}");
    assert!(notice.contains("\nStatus: ❓ needs your decision\n"), "{notice}");
    assert!(notice.contains("pull request #1"), "{notice}");
    let told: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("needs your decision"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(rig.runs(&tasks[0]), 3);
}

// ---- --no-merge and a merge that does not happen --------------------------------------------------------------

use super::fake_github::MergeAnswer;

#[tokio::test]
async fn with_no_merge_nothing_is_merged_and_the_human_is_told_that_the_pull_request_is_approved() {
    let mut rig = approving_rig().await;
    rig.start().await;

    rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let notice = rig.notification_with("is approved").await;
    let state = rig
        .item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert!(notice.starts_with("✅✅ example\n"), "{notice}");
    assert!(notice.contains("\nStatus: ✅✅ approved: ready to merge\n"), "{notice}");
    assert!(
        notice.contains("\nPR: https://github.example.com/octo/example/pull/1\n"),
        "{notice}"
    );
    assert!(notice.contains("Note: Pull request 1 of "), "{notice}");
    assert!(notice.contains("--no-merge"), "{notice}");
    assert_eq!(rig.github.calls("PUT", &format!("/repos/{SLUG}/pulls/1/merge")), []);
    assert!(matches!(phase_of(&state, "1.1"), ItemPhase::Approved { .. }));
    let told: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("is approved"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
}

#[tokio::test]
async fn with_no_merge_the_next_item_starts_when_the_first_is_approved() {
    let mut rig = approving_rig().await;
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], CHAIN, MergeMode::NoMerge, None).await;
    let state = rig
        .item_where("1.2", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    rig.stop().await.unwrap();

    assert!(matches!(phase_of(&state, "1.1"), ItemPhase::Approved { .. }));
    let ItemPhase::InReview { pr, .. } = phase_of(&state, "1.2") else {
        panic!("item 1.2 is not in review");
    };
    assert_eq!(pr.branch.as_str(), format!("agents/claude-1/{}-1.2", tasks[0]));
    assert_eq!(rig.github.calls("PUT", &format!("/repos/{SLUG}/pulls/1/merge")), []);
}

#[tokio::test]
async fn the_item_is_done_and_the_team_ends_when_the_human_merges_the_approved_pull_request() {
    let mut rig = approving_rig().await;
    rig.start().await;

    rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let approved = rig.notification_with("is approved").await;
    assert!(approved.starts_with("✅✅ example\n"), "{approved}");
    assert!(
        approved.contains("\nPR: https://github.example.com/octo/example/pull/1\n"),
        "{approved}"
    );

    rig.github.merged_by_a_human(1);
    let state = rig
        .item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let merged_notice = rig.notification_with("Status: 🟣 merged").await;
    assert!(merged_notice.starts_with("🟣 example\n"), "{merged_notice}");
    assert!(merged_notice.contains("Status: 🟣 merged"), "{merged_notice}");
    assert!(merged_notice.contains("Note: Pull request 1 of "), "{merged_notice}");
    assert!(merged_notice.contains("/pull/1"), "{merged_notice}");
    assert!(merged_notice.contains("1.1"), "{merged_notice}");

    rig.stop().await.unwrap();
    rig.start().await;
    let finished = rig.notification_with("is finished").await;
    rig.stop().await.unwrap();

    let merged_notifications: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|n| n.starts_with("🟣 example\n"))
        .collect();
    assert_eq!(
        merged_notifications.len(),
        1,
        "human merged notification was repeated after restart: {merged_notifications:?}"
    );

    let ItemPhase::Done { completion } = phase_of(&state, "1.1") else {
        panic!("item 1.1 is not done");
    };
    assert!(matches!(completion, Completion::Merged { .. }));
    assert!(finished.contains("is finished"), "{finished}");
}

#[tokio::test]
async fn a_merge_that_github_refuses_is_told_to_the_human_once_and_is_not_tried_again() {
    let mut rig = approving_rig().await;
    rig.github.answer_merges(MergeAnswer::Refuse(403));
    rig.start().await;

    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let notice = rig.notification_with("could not be merged").await;
    let state = rig
        .item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert!(notice.starts_with("❌ example\n"), "{notice}");
    assert!(notice.contains("Note: Pull request 1 of "), "{notice}");
    assert!(notice.contains("Pull Request is not mergeable"), "{notice}");
    assert!(matches!(phase_of(&state, "1.1"), ItemPhase::Approved { .. }));
    assert_eq!(
        rig.github.calls("PUT", &format!("/repos/{SLUG}/pulls/1/merge")).len(),
        1
    );
    let told: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("could not be merged"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
}

#[tokio::test]
async fn an_approved_pull_request_that_the_human_merged_after_a_refusal_completes_the_item() {
    let mut rig = approving_rig().await;
    rig.github.answer_merges(MergeAnswer::Refuse(403));
    rig.start().await;

    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.notification_with("could not be merged").await;
    rig.github.merged_by_a_human(1);
    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    assert_eq!(
        rig.github.calls("PUT", &format!("/repos/{SLUG}/pulls/1/merge")).len(),
        1
    );
}

#[tokio::test]
async fn a_pull_request_the_human_closed_without_merging_is_told_once_and_the_item_waits() {
    let mut rig = approving_rig().await;
    rig.github.answer_merges(MergeAnswer::Refuse(403));
    rig.start().await;

    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let merge_failed = rig.notification_with("could not be merged").await;
    assert!(merge_failed.starts_with("❌ example\n"), "{merge_failed}");
    assert!(merge_failed.contains("\nStatus: ❌ not merged\n"), "{merge_failed}");
    assert!(merge_failed.contains("Note: Pull request 1 of "), "{merge_failed}");

    rig.github.closed_by_a_human(1);
    let notice = rig.notification_with("was closed").await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert!(notice.starts_with("🚫 example\n"), "{notice}");
    assert!(notice.contains("\nStatus: 🚫 pull request closed\n"), "{notice}");
    assert!(notice.contains("Note: Pull request 1 of "), "{notice}");
    assert!(
        notice.contains("pull request #1") || notice.contains("Pull request 1"),
        "{notice}"
    );
    assert!(matches!(phase_of(&rig.state(), "1.1"), ItemPhase::Approved { .. }));
}

// ---- a team with a coordinator ---------------------------------------------------------------------------------

/// A rig with a coordinator that sleeps until its member is done and then integrates (and, when it is asked for a fix
/// pass, works on its own branch), a member that does its item, and two reviewers.
async fn team_rig(reviewer: &'static str) -> Rig {
    Rig::new(
        &[
            investigator("inv-lead", "sleep,integrate,fix-work"),
            normal("claude-1", "work"),
            investigator("inv-r1", reviewer),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await
}

// Rule: the coordinator's first prompt holds the items of its team in full; a member's holds its own item only.
#[tokio::test]
async fn the_coordinator_is_given_the_items_of_its_team_in_its_first_prompt() {
    let mut rig = team_rig(APPROVING).await;
    rig.start().await;

    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    let lead = rig.prompt(&tasks[0], 1).await;
    let member = rig.prompt(&tasks[1], 1).await;
    rig.stop().await.unwrap();

    assert!(lead.contains("## The items of your team"), "{lead}");
    assert!(lead.contains("### Item 1.1 — The first item ("), "{lead}");
    assert!(lead.contains("Do the first thing in the repository."), "{lead}");
    assert!(lead.contains("the first thing works"), "{lead}");
    assert!(lead.contains("run the first thing"), "{lead}");
    assert!(!member.contains("## The items of your team"), "{member}");
    assert!(member.contains("## Your item: 1.1 — The first item"), "{member}");
}

#[tokio::test]
async fn the_branch_of_the_coordinator_that_integrated_the_members_work_is_published_reviewed_and_merged() {
    let mut rig = team_rig(APPROVING).await;
    rig.start().await;

    let (team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    let state = rig
        .item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.notification_with("is finished").await;
    rig.stop().await.unwrap();

    let ItemPhase::Done {
        completion: Completion::Merged { pr, .. },
    } = phase_of(&state, "1.1")
    else {
        panic!("item 1.1 was not merged");
    };
    let coordinator_branch = format!("agents/inv-lead/{}", tasks[0]);
    assert_eq!(pr.branch.as_str(), coordinator_branch);
    let created = rig.github.calls("POST", &format!("/repos/{SLUG}/pulls"));
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].json()["head"], coordinator_branch);
    // What the member did is in the main branch of the remote, through the coordinator's merge.
    let member_branch = format!("agents/claude-1/{}-1.1", tasks[1]);
    let part = std::process::Command::new("git")
        .args(["merge-base", "--is-ancestor", &member_branch, &rig.remote_tip("main")])
        .current_dir(&rig.repo)
        .status()
        .unwrap();
    assert!(part.success());
    let reviewers: Vec<_> = state
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .map(|member| member.agent().name().to_owned())
        .collect();
    assert_eq!(reviewers.len(), 2);
    assert!(reviewers.iter().all(|name| name.starts_with("inv-r")), "{reviewers:?}");
}

/// A team whose coordinator does `lead` and whose member does its item, with two approving reviewers.
async fn unjoined_rig(lead: &'static str) -> Rig {
    Rig::new(
        &[
            investigator("inv-lead", lead),
            normal("claude-1", "work"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await
}

// Rule: a pull request is opened for the finished items whose branches the lead's branch contains. A lead that is done
// with a gate that passed and a branch that contains none of them is not left waiting in silence: it is told which
// branches are missing, and its branch is published once it has merged them.
#[tokio::test]
async fn a_coordinator_that_did_not_merge_its_members_branch_is_told_which_and_is_published_when_it_has() {
    let mut rig = unjoined_rig("sleep,work,integrate").await;
    rig.start().await;

    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let prompt = rig.prompt(&tasks[0], 3).await;
    rig.stop().await.unwrap();

    let member_branch = format!("agents/claude-1/{}-1.1", tasks[1]);
    assert!(prompt.contains("YOUR WORK IS NOT PUBLISHED"), "{prompt}");
    assert!(prompt.contains("sent back 1 of 3"), "{prompt}");
    assert!(prompt.contains(&format!("item 1.1: `{member_branch}`")), "{prompt}");
    assert!(prompt.contains("git merge"), "{prompt}");
    assert_eq!(rig.github.calls("POST", &format!("/repos/{SLUG}/pulls")).len(), 1);
}

// Rule: after three such send-backs the human is told once, with the branches that are missing.
#[tokio::test]
async fn a_coordinator_that_never_merges_its_members_branch_is_sent_back_three_times_and_then_the_human_is_told_once() {
    let mut rig = unjoined_rig("sleep,work").await;
    rig.start().await;

    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    let notice = rig.notification_with("could not be published").await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    let member_branch = format!("agents/claude-1/{}-1.1", tasks[1]);
    assert!(notice.contains("\nStatus: 📕 not published\n"), "{notice}");
    assert!(notice.contains(&member_branch), "{notice}");
    assert!(notice.contains("sent back 3 times"), "{notice}");
    // The sleep, the work, and the three runs it was sent back for.
    assert_eq!(rig.runs(&tasks[0]), 5);
    let told: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("could not be published"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(rig.github.calls("POST", &format!("/repos/{SLUG}/pulls")).len(), 0);
}

#[tokio::test]
async fn a_fix_pass_of_a_team_goes_to_its_coordinator_which_has_the_integrated_branch() {
    let mut rig = team_rig(CHANGES_ONCE).await;
    rig.start().await;

    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    let prompt = rig.prompt(&tasks[0], 3).await;
    let state = rig
        .item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    assert!(prompt.contains("THE REVIEWERS ASKED FOR CHANGES"), "{prompt}");
    assert!(prompt.contains(&format!("agents/inv-lead/{}", tasks[0])), "{prompt}");
    assert!(
        prompt.contains("1. [MAJOR] TDD-2 src/lib.rs:7 — the case is untested"),
        "{prompt}"
    );
    assert_eq!(rig.github.calls("POST", &format!("/repos/{SLUG}/pulls")).len(), 1);
    assert_eq!(rig.github.comments(1).len(), 2);
    let progress = state.teams()[0].item("1.1".parse().unwrap()).unwrap();
    assert_eq!(progress.fix_passes().len(), 1);
}

// ---- what goes wrong -------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_review_that_cannot_be_posted_still_counts_and_its_report_is_kept() {
    let mut rig = approving_rig().await;
    rig.github.refuse_reviews(422);
    rig.start().await;

    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    assert_eq!(rig.github.reviews(1), Vec::<serde_json::Value>::new());
    assert_eq!(
        rig.github.calls("PUT", &format!("/repos/{SLUG}/pulls/1/merge")).len(),
        1
    );
    for member in state.team(&team).unwrap().reviewers() {
        let number = agent_core::state::PrNumber::new(std::num::NonZeroU32::MIN);
        assert!(rig.home.review_report_file(member.task(), number, 0).exists());
    }
}

#[tokio::test]
async fn a_branch_that_cannot_be_pushed_is_told_once_and_published_when_the_remote_is_back_after_a_restart() {
    let mut rig = approving_rig().await;
    let hidden = rig.origin.with_file_name("hidden.git");
    git(
        &rig.repo,
        &["remote", "set-url", "--push", "origin", hidden.to_str().unwrap()],
    );
    rig.start().await;

    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let notice = rig.notification_with("could not be published").await;
    rig.stop().await.unwrap();
    git(
        &rig.repo,
        &["remote", "set-url", "--push", "origin", rig.origin.to_str().unwrap()],
    );
    rig.start().await;
    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();

    assert!(notice.contains("item 1.1"), "{notice}");
    let told: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("could not be published"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(rig.github.calls("POST", &format!("/repos/{SLUG}/pulls")).len(), 1);
    assert!(rig.state().team(&team).is_some());
}

// ---- what the subscribers see ----------------------------------------------------------------------------------

use agent_core::protocol::{EventKind, Frame, Request, RequestId, SubscribeRequest};

/// The events of a subscription to every team, read until the ones a test waits for are in.
struct Subscription {
    reader: tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>,
    _writer: tokio::net::unix::OwnedWriteHalf,
}

impl Subscription {
    async fn to(rig: &Rig) -> Self {
        let (read, mut writer) = tokio::net::UnixStream::connect(rig.home.socket_file())
            .await
            .unwrap()
            .into_split();
        let mut reader = tokio::io::BufReader::new(read);
        let line = Request::new(
            RequestId(1),
            Client::Cli,
            Command::Subscribe(SubscribeRequest { team: None }),
        )
        .to_line()
        .unwrap();
        crate::lines::write_line(&mut writer, &line).await.unwrap();
        let first = crate::lines::read_line(&mut reader, 1 << 24).await.unwrap().unwrap();
        assert!(
            matches!(Frame::from_line(&first).unwrap(), Frame::Response(_)),
            "{first}"
        );
        Self {
            reader,
            _writer: writer,
        }
    }

    /// Reads events until `wanted` of them satisfy `pick`, and returns what it picked.
    async fn collect<T>(&mut self, wanted: usize, pick: impl Fn(&EventKind) -> Option<T>) -> Vec<T> {
        let mut found = Vec::new();
        while found.len() < wanted {
            let line = tokio::time::timeout(super::rig::PATIENCE, crate::lines::read_line(&mut self.reader, 1 << 24))
                .await
                .expect("timed out waiting for events")
                .unwrap()
                .expect("the connection ended while waiting for events");
            if let Frame::Event(event) = Frame::from_line(&line).unwrap()
                && let Some(picked) = pick(&event.event)
            {
                found.push(picked);
            }
        }
        found
    }
}

#[tokio::test]
async fn the_subscribers_see_the_pull_request_opened_the_reviews_come_in_and_the_item_merged() {
    let mut rig = approving_rig().await;
    rig.start().await;
    let mut events = Subscription::to(&rig).await;

    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let opened = events
        .collect(1, |kind| match kind {
            EventKind::PullRequestOpened { item, pr, .. } => Some((item.to_string(), pr.get().get())),
            _ => None,
        })
        .await;
    let verdicts = events
        .collect(2, |kind| match kind {
            EventKind::ReviewSubmitted { reviewer, verdict, .. } => Some((reviewer.as_str().to_owned(), *verdict)),
            _ => None,
        })
        .await;
    let statuses = events
        .collect(1, |kind| match kind {
            EventKind::ItemStatus { status, .. } if *status == agent_core::status::ItemStatus::Done => Some(*status),
            _ => None,
        })
        .await;
    rig.stop().await.unwrap();

    assert_eq!(opened, [("1.1".to_owned(), 1)]);
    let mut names: Vec<_> = verdicts.iter().map(|(name, _)| name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["inv-r1", "inv-r2"]);
    assert!(
        verdicts
            .iter()
            .all(|(_, verdict)| *verdict == agent_core::status::ReviewVerdict::Approve)
    );
    assert_eq!(statuses.len(), 1);
}

// ---- the reviewers are few ---------------------------------------------------------------------------------------

#[tokio::test]
async fn a_pull_request_waits_for_two_free_investigators_while_other_reviews_keep_them_busy() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            normal("claude-2", "work"),
            investigator("inv-r1", SILENT),
            investigator("inv-r2", SILENT),
            investigator("inv-r3", SILENT),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    let (first, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.state_where("the first pull request to have its reviews asked", |state| {
        state
            .team(&first)
            .and_then(|found| found.item("1.1".parse().unwrap()))
            .is_some_and(
                |progress| matches!(progress.phase(), ItemPhase::InReview { reviews, .. } if reviews.len() == 2),
            )
    })
    .await;
    let (second, _) = rig.run(&["claude-2"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .state_where("the second pull request to be open", |state| {
            state
                .team(&second)
                .and_then(|found| found.item("1.1".parse().unwrap()))
                .is_some_and(|progress| matches!(progress.phase(), ItemPhase::InReview { .. }))
        })
        .await;
    looked_again(&rig).await;
    let state_later = rig.state();
    rig.stop().await.unwrap();

    for state in [&state, &state_later] {
        let found = state.team(&second).unwrap();
        let ItemPhase::InReview { reviews, .. } = found.item("1.1".parse().unwrap()).unwrap().phase().clone() else {
            panic!("the item of the second team is not in review");
        };
        assert_eq!(reviews, []);
        assert_eq!(found.reviewers().len(), 0);
    }
    assert_eq!(rig.github.calls("POST", &format!("/repos/{SLUG}/pulls")).len(), 2);
}

#[tokio::test]
async fn a_branch_that_moved_after_the_gate_passed_is_not_published_with_that_gate() {
    let mut rig = Rig::new(
        &[
            // The second run, the fix pass, commits and records no gate: the record is of the commit before.
            normal("claude-1", "work,fix-commit"),
            investigator("inv-r1", CHANGES_ONCE),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.prompt(&tasks[0], 2).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    let branch = format!("agents/claude-1/{}-1.1", tasks[0]);
    rig.wait_for("the fix to be committed", || {
        git(&rig.repo, &["rev-parse", &branch]) != rig.remote_tip(&branch)
    })
    .await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert_eq!(rig.github.comments(1).len(), 1);
    assert!(rig.github.comments(1)[0].starts_with("<!-- agent-findings -->"));
    assert!(matches!(phase_of(&rig.state(), "1.1"), ItemPhase::Fixing { .. }));
    assert_ne!(git(&rig.repo, &["rev-parse", &branch]), rig.remote_tip(&branch));
}

// ---- the settings --------------------------------------------------------------------------------------------------

#[tokio::test]
async fn without_a_github_token_no_pull_request_is_opened_and_the_item_stays_where_it_is() {
    let mut rig = solo_rig().await;
    rig.remove_token();
    rig.start().await;

    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    assert_eq!(rig.github.requests(), []);
    assert!(matches!(phase_of(&rig.state(), "1.1"), ItemPhase::InProgress { .. }));
    assert_eq!(rig.state().teams()[0].reviewers().len(), 0);
}

#[tokio::test]
async fn an_api_address_that_would_send_the_token_in_the_clear_is_refused_when_the_daemon_starts() {
    let mut rig = solo_rig().await;
    rig.set_api_base("http://github.example.com/api/v3");

    let refused = rig.start_refused().await;

    assert!(
        matches!(
            &refused,
            crate::daemon::DaemonError::Pulls(super::super::PullsError::ApiBase(
                agent_runtime::github::InvalidApiBase::InsecureHost { .. }
            ))
        ),
        "{refused:?}"
    );
}

#[tokio::test]
async fn standing_item_notice_survives_restart_and_names_the_last_failed_run() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,work"),
            normal("claude-1", "fail"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    rig.status_is(&tasks[1], TaskStatus::Failed).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    let notice = rig.notification_with("waits with item 1.1 behind failed member").await;
    let state = rig.state();
    let member = state
        .team(&team)
        .unwrap()
        .crew()
        .roster()
        .into_iter()
        .find(|(_, member)| member.task() == &tasks[1])
        .unwrap()
        .1;
    let agent_core::state::RunState::Ended { at, end } = member.runs().last().unwrap().state() else {
        panic!("the failed member's run ended");
    };
    assert!(matches!(
        end,
        agent_core::state::RunEnd::Reported {
            outcome: agent_core::status::RunOutcome::Failed
        }
    ));
    assert!(
        notice.contains(&format!("its last run ended at {at} with: STATUS: FAILED")),
        "{notice}"
    );
    rig.stop().await.unwrap();
    rig.start().await;
    looked_again(&rig).await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();
    let notices: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("waits with item 1.1 behind failed member"))
        .collect();
    assert_eq!(notices, vec![notice]);
}

#[tokio::test]
async fn standing_item_recovery_distinguishes_failed_runs_with_the_same_timestamp() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,done"),
            normal("claude-1", "fail,fail"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    rig.status_is(&tasks[1], TaskStatus::Failed).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    let first_notice = rig.notification_with("waits with item 1.1 behind failed member").await;
    let ended_at = |state: &agent_core::state::State| {
        let roster = state.team(&team).unwrap().crew().roster();
        let member = roster.iter().find(|(_, member)| member.task() == &tasks[1]).unwrap().1;
        let agent_core::state::RunState::Ended { at, .. } = member.runs().last().unwrap().state() else {
            panic!("the member's run ended");
        };
        at.to_string()
    };
    let first_at = ended_at(&rig.state());

    rig.resume(&tasks[1]).await;
    rig.status_is(&tasks[1], TaskStatus::Failed).await;
    rig.wait_for("the second failure was announced", || {
        rig.notifications()
            .iter()
            .filter(|text| text.contains("behind failed member"))
            .count()
            == 2
    })
    .await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    let second_at = ended_at(&rig.state());
    rig.stop().await.unwrap();

    // Reproduce equal clock readings and recovery before delivery of the second failure's notice.
    for entry in std::fs::read_dir(rig.home.notifications_dir()).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        if text == first_notice {
            std::fs::write(&path, text.replace(&first_at, &second_at)).unwrap();
        } else if text.contains("behind failed member") {
            std::fs::remove_file(&path).unwrap();
        }
    }
    rig.start().await;
    looked_again(&rig).await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    let notices: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("behind failed member"))
        .collect();
    assert_eq!(notices.len(), 2, "{notices:?}");
}

#[tokio::test]
async fn standing_item_notice_keeps_the_failed_members_last_run_detail() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,done"),
            normal("claude-1", "fail"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    rig.wake_sleeping_teams();
    rig.start().await;
    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    rig.status_is(&tasks[1], TaskStatus::Failed).await;
    let notice = rig.notification_with("waits with item 1.1 behind failed member").await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();
    assert!(notice.contains("its last run ended at "), "{notice}");
    assert!(notice.contains("STATUS: FAILED"), "{notice}");
    let notices: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("behind failed member"))
        .collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
}

#[tokio::test]
async fn standing_item_notices_are_deduplicated_separately_for_each_item() {
    /// Independent items can both stand behind failed members in the same round.
    const ITEMS: &str =
        "Build the things.\n\n1. First\n[ ] 1.1 One\n    Do one.\n\n2. Second\n[ ] 2.1 Two\n    Do two.\n";
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,done"),
            normal("claude-1", "fail"),
            normal("claude-2", "fail"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        6,
        true,
    )
    .await;
    rig.wake_sleeping_teams();
    rig.start().await;
    let (_, tasks) = rig
        .run(
            &["inv-lead", "claude-1", "claude-2"],
            ITEMS,
            MergeMode::Autopilot,
            Some("inv-lead"),
        )
        .await;
    rig.status_is(&tasks[1], TaskStatus::Failed).await;
    rig.status_is(&tasks[2], TaskStatus::Failed).await;
    rig.notification_with("waits with item 1.1 behind failed member").await;
    rig.notification_with("waits with item 2.1 behind failed member").await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();
    let notices: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("behind failed member"))
        .collect();
    assert_eq!(notices.len(), 2, "{notices:?}");
}

#[tokio::test]
async fn malformed_findings_are_returned_then_numbered_fixed_and_resolved() {
    let bad_then_major = "done:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [HIGH] ERR-3 src/lib.rs:7 — broken → fix\\n   CHECK: read src/lib.rs,done:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] ERR-3 src/lib.rs:7 — broken → fix\\n   CHECK: read src/lib.rs,done:VERDICT: APPROVE\\nFINDING 1: RESOLVED";
    let peer = "done:VERDICT: APPROVE,done:VERDICT: APPROVE\\nFINDING 1: RESOLVED";
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-work"),
            investigator("inv-r1", bad_then_major),
            investigator("inv-r2", peer),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .state_where("resolved findings and merge", |state| {
            state
                .team(&team)
                .and_then(|team| team.item("1.1".parse().unwrap()))
                .is_some_and(|item| matches!(item.phase(), ItemPhase::Done { .. }))
        })
        .await;
    let fix = rig.prompt(&tasks[0], 2).await;
    assert!(
        state
            .team(&team)
            .unwrap()
            .item("1.1".parse().unwrap())
            .unwrap()
            .findings()
            .is_some(),
        "new pull requests keep findings"
    );
    let reviewer = state
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .find(|member| member.agent().name() == "inv-r1")
        .unwrap();
    let correction = rig.prompt(reviewer.task(), 2).await;
    let ledger = state
        .team(&team)
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap()
        .findings()
        .unwrap();
    assert_eq!(ledger.entries().len(), 1);
    assert_eq!(ledger.entries()[0].number.get(), 1);
    assert_eq!(ledger.entries()[0].status, agent_core::state::FindingStatus::Resolved);
    assert!(fix.contains("1. [MAJOR] ERR-3 src/lib.rs:7"), "{fix}");
    assert!(correction.contains("line 3"), "{correction}");
    assert_eq!(
        rig.github
            .calls("PATCH", &format!("/repos/{SLUG}/issues/comments/1"))
            .len(),
        1
    );
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn an_open_minor_finding_does_not_prevent_merging_and_stays_in_the_table() {
    let minor = "done:VERDICT: APPROVE\\nFINDINGS\\n1. [MINOR] DOC-3 src/lib.rs:7 — wording → clarify\\n   CHECK: read src/lib.rs";
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", minor),
            investigator("inv-r2", APPROVING),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .state_where("merged with minor", |state| {
            state
                .team(&team)
                .and_then(|team| team.item("1.1".parse().unwrap()))
                .is_some_and(|item| matches!(item.phase(), ItemPhase::Done { .. }))
        })
        .await;
    let ledger = state
        .team(&team)
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap()
        .findings();
    assert!(
        ledger.is_some_and(|ledger| ledger.entries().len() == 1
            && ledger.entries()[0].status == agent_core::state::FindingStatus::Open)
    );
    let tables: Vec<_> = rig
        .github
        .comments(1)
        .into_iter()
        .filter(|body| body.contains("agent-findings"))
        .collect();
    assert_eq!(tables.len(), 1);
    assert!(tables[0].contains("MINOR") && tables[0].contains("open"));
    rig.stop().await.unwrap();
}

/// A held fake reviewer starts with a real adapter-generated MCP file.
async fn held_review_mcp(rig: &Rig, task: &agent_core::ids::TaskId, pass: u32) -> serde_json::Value {
    let tree = rig.worktree(task);
    rig.wait_for("held reviewer ready", || {
        tree.join(format!(".fake-review-ready-{pass}")).is_file()
    })
    .await;
    let args = std::fs::read_to_string(tree.join(format!(".fake-args-{pass}"))).unwrap();
    let path = args.lines().skip_while(|line| *line != "--mcp-config").nth(1).unwrap();
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Sends an encoded report to a held fake reviewer.
fn release_review(rig: &Rig, task: &agent_core::ids::TaskId, pass: u32, report: &str) {
    std::fs::write(
        rig.worktree(task).join(format!(".fake-review-result-{pass}")),
        format!("{report}\n"),
    )
    .unwrap();
}

#[tokio::test]
async fn independent_three_review_pass_holds_reports_and_has_no_bus() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "held-review"),
            investigator("inv-r2", "held-review"),
            investigator("inv-r3", "held-review"),
        ],
        5,
        false,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        config.replace("[review]", "[review]\nmin_first_full_reviews = 3"),
    )
    .unwrap();
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let state = rig
        .state_where("three reviews asked", |state| {
            state
                .team(&team)
                .and_then(|team| team.item("1.1".parse().unwrap()))
                .is_some_and(|item| matches!(item.phase(), ItemPhase::InReview { reviews, .. } if reviews.len() >= 2))
        })
        .await;
    let ItemPhase::InReview { reviews, .. } = state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap().phase()
    else {
        panic!("review phase")
    };
    assert_eq!(reviews.len(), 3);
    for review in reviews {
        let mcp = held_review_mcp(&rig, &review.task, 1).await;
        assert_eq!(mcp["mcpServers"].get("agentbus"), None);
        let prompt = rig.prompt(&review.task, 1).await;
        assert!(prompt.contains("Read no other review"), "{prompt}");
    }
    // Finish in reverse request order; publication must still follow request order.
    for (index, review) in reviews.iter().rev().enumerate() {
        release_review(
            &rig,
            &review.task,
            1,
            "VERDICT: APPROVE\\nFINDINGS\\n1. [MINOR] DOC-3 src/lib.rs:1 — wording → clarify\\n   CHECK: read src/lib.rs:1",
        );
        rig.state_where("verdict recorded", |state| {
            state
                .team(&team)
                .and_then(|team| team.item("1.1".parse().unwrap()))
                .is_some_and(|item| match item.phase() {
                    ItemPhase::InReview { reviews, .. } => {
                        reviews
                            .iter()
                            .filter(|r| matches!(r.outcome, ReviewOutcome::Submitted { .. }))
                            .count()
                            == index + 1
                    }
                    ItemPhase::Approved { .. } => index == 2,
                    _ => false,
                })
        })
        .await;
        looked_again(&rig).await;
        if index < 2 {
            assert_eq!(rig.github.reviews(1), Vec::<serde_json::Value>::new());
            assert_eq!(rig.github.comments(1), Vec::<String>::new());
            assert_eq!(rig.runs(&tasks[0]), 1);
        }
    }
    rig.wait_for("all reports published", || {
        rig.github.reviews(1).len() == 3 && rig.github.comments(1).len() == 1
    })
    .await;
    let published = rig.github.reviews(1);
    for (review, body) in reviews.iter().zip(published) {
        assert!(body["body"].as_str().unwrap().contains(review.reviewer.as_str()));
    }
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn later_pass_reviewers_keep_the_bus_and_publish_without_waiting_for_peers() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-work"),
            investigator("inv-r1", "held-review"),
            investigator("inv-r2", "held-review"),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let state = rig
        .state_where("first pass", |state| {
            state
                .team(&team)
                .and_then(|team| team.item("1.1".parse().unwrap()))
                .is_some_and(|item| matches!(item.phase(), ItemPhase::InReview { reviews, .. } if reviews.len() == 2))
        })
        .await;
    let ItemPhase::InReview { reviews, .. } = state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap().phase()
    else {
        panic!("review phase")
    };
    for (index, review) in reviews.iter().enumerate() {
        held_review_mcp(&rig, &review.task, 1).await;
        let report = if index == 0 {
            "VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] ERR-3 src/lib.rs:1 — broken → fix\\n   CHECK: read src/lib.rs:1"
        } else {
            "VERDICT: APPROVE"
        };
        release_review(&rig, &review.task, 1, report);
    }
    for review in reviews {
        let mcp = held_review_mcp(&rig, &review.task, 2).await;
        assert!(mcp["mcpServers"].get("agentbus").is_some());
        let prompt = rig.prompt(&review.task, 2).await;
        assert!(!prompt.contains("Read no other review"), "{prompt}");
        assert!(prompt.contains("1. [MAJOR] ERR-3 src/lib.rs:1"), "{prompt}");
    }
    release_review(&rig, &reviews[0].task, 2, "VERDICT: APPROVE\\nFINDING 1: RESOLVED");
    rig.wait_for("later report published immediately", || {
        rig.github.reviews(1).len() == 3
    })
    .await;
    rig.state_where("one peer still pending", |state| {
        state
            .team(&team)
            .and_then(|team| team.item("1.1".parse().unwrap()))
            .is_some_and(|item| {
                matches!(item.phase(), ItemPhase::InReview { reviews: current, .. }
                    if current.iter().filter(|r| matches!(r.outcome, ReviewOutcome::Pending)).count() == 1)
            })
    })
    .await;
    release_review(&rig, &reviews[1].task, 2, "VERDICT: APPROVE\\nFINDING 1: RESOLVED");
    rig.item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn the_humans_answer_renews_the_entire_configured_fix_budget() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-work,fix-work,ask,fix-work,fix-work,ask"),
            investigator("inv-r1", CHANGES),
            investigator("inv-r2", APPROVING),
        ],
        2,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    let first = rig.kept_prompt(&tasks[0], 4);
    accept(&rig, &tasks[0], 1).await;
    rig.prompt(&tasks[0], 6).await;
    rig.stop().await.unwrap();
    let state = rig.state();
    let item = state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap();
    assert_eq!(item.fix_passes().len(), 4);
    assert_eq!(item.findings().unwrap().verification().unwrap().extra_fix_passes, 2);
    assert!(first.contains("2 more fix passes"), "{first}");
}

#[tokio::test]
async fn answering_with_zero_fix_allowance_resumes_answers_without_granting_a_fix() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,ask,done"),
            investigator("inv-r1", CHANGES),
            investigator("inv-r2", APPROVING),
        ],
        0,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    accept(&rig, &tasks[0], 1).await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();
    let state = rig.state();
    let team = state.team(&team).unwrap();
    let lead = team.find(&tasks[0]).unwrap().1;
    assert_eq!(lead.runs().len(), 3);
    assert_eq!(team.item("1.1".parse().unwrap()).unwrap().fix_passes().len(), 0);
}

#[tokio::test]
async fn a_zero_fix_allowance_does_not_restart_the_lead_again_after_its_answer_was_delivered() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,ask,done,done,done,done"),
            investigator("inv-r1", CHANGES),
            investigator("inv-r2", APPROVING),
        ],
        0,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    accept(&rig, &tasks[0], 1).await;
    let lead = tasks[0].clone();
    rig.state_where("the answered lead ran again", |state| {
        state.teams().iter().any(|team| {
            team.find(&lead).is_some_and(|(_, member)| {
                member.runs().len() >= 3
                    && member
                        .runs()
                        .iter()
                        .all(|run| matches!(run.state(), agent_core::state::RunState::Ended { .. }))
            })
        })
    })
    .await;
    for _ in 0..5 {
        looked_again(&rig).await;
    }
    rig.stop().await.unwrap();
    let state = rig.state();
    let team = state.team(&team).unwrap();
    let lead = team.find(&tasks[0]).unwrap().1;
    assert_eq!(lead.runs().len(), 3);
}

#[tokio::test]
async fn a_major_explanation_is_verified_and_merges_without_another_code_commit() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,done:FINDING 1: EXPLAINED — units are explicit"),
            investigator("inv-r1", "done:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TYP-3 work-1.txt:1 — units unclear → document units\\n   CHECK: read work-1.txt,done:VERDICT: APPROVE\\nFINDING 1: ACCEPTED — explicit contract"),
            investigator("inv-r2", "done:VERDICT: APPROVE,done:VERDICT: APPROVE\\nFINDING 1: ACCEPTED — explicit contract"),
        ], 5, false,
    ).await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.prompt(&tasks[0], 2).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    let recorded = rig
        .state()
        .team(&team)
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap()
        .findings()
        .unwrap()
        .disputes()
        .unwrap()
        .explanations
        .len();
    assert_eq!(recorded, 1);
    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();
    let state = rig.state();
    let ledger = state
        .team(&team)
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap()
        .findings()
        .unwrap();
    assert_eq!(
        ledger.entries()[0].finding.severity,
        agent_core::review_findings::Severity::Minor
    );
    assert_eq!(
        ledger
            .disputes()
            .unwrap()
            .explanations
            .values()
            .next()
            .unwrap()
            .votes
            .len(),
        2
    );
    assert_eq!(rig.github.reviews(1).len(), 4);
}

#[tokio::test]
async fn rejected_explanation_is_not_retried_and_fix_response_correction_does_not_add_a_pass() {
    use agent_core::history::{HistoryEvent, Record};
    use agent_runtime::history::Reader;
    let mut rig = Rig::new(&[
        normal("claude-1", "work,done:FINDING 1: EXPLAINED — explicit units,done:FINDING 1: EXPLAINED — try again,fix-work:1"),
        investigator("inv-r1", "done:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TYP-3 work-1.txt:1 — units → newtype\\n   CHECK: read signature,done:VERDICT: REQUEST_CHANGES\\nFINDING 1: REJECTED — parameters can be swapped,done:VERDICT: APPROVE\\nFINDING 1: RESOLVED"),
        investigator("inv-r2", "done:VERDICT: APPROVE,done:VERDICT: APPROVE\\nFINDING 1: ACCEPTED — clear names,done:VERDICT: APPROVE\\nFINDING 1: RESOLVED"),
    ], 5, false).await;
    rig.start().await;
    let (team_id, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();
    let state = rig.state();
    let team = state.team(&team_id).unwrap();
    let item = team.item("1.1".parse().unwrap()).unwrap();
    assert_eq!(item.fix_passes().len(), 2);
    assert_eq!(team.find(&tasks[0]).unwrap().1.runs().len(), 4);
    assert!(
        rig.kept_prompt(&tasks[0], 4)
            .contains("FIXED (explanation and second opinion are forbidden)")
    );
    assert!(rig.kept_prompt(&tasks[0], 3).contains("parameters can be swapped"));
    let records = Reader::open(&rig.home.history_file())
        .unwrap()
        .team_records(&team_id)
        .unwrap();
    let decisions: Vec<_> = records
        .into_iter()
        .filter_map(|r| match r.record {
            Record::Event(e) => match e.event {
                HistoryEvent::FindingExplained { .. } => Some("explained"),
                HistoryEvent::FindingAccepted { .. } => Some("accepted"),
                HistoryEvent::FindingRejected { .. } => Some("rejected"),
                _ => None,
            },
            _ => None,
        })
        .collect();
    let mut decisions = decisions;
    decisions.sort_unstable();
    assert_eq!(decisions, ["accepted", "explained", "rejected"]);
}

#[tokio::test]
async fn third_invalid_fix_response_notifies_human_and_holds_publication() {
    let mut rig = Rig::new(&[
        normal("claude-1", "work,done,done,done,sleep"),
        investigator("inv-r1", "done:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TYP-3 work-1.txt:1 — units unclear → name units\\n   CHECK: read work-1.txt"),
        investigator("inv-r2", "done:VERDICT: APPROVE"),
    ], 5, false).await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.wait_for("third correction decision", || {
        !rig.notifications().is_empty() || rig.runs(&tasks[0]) >= 5
    })
    .await;
    rig.stop().await.unwrap();
    let state = rig.state();
    let found = state.team(&team).unwrap();
    assert_eq!(found.find(&tasks[0]).unwrap().1.runs().len(), 4);
    let item = found.item("1.1".parse().unwrap()).unwrap();
    assert_eq!(item.findings().unwrap().disputes().unwrap().bounces, 3);
    assert_eq!(item.fix_passes().len(), 1);
    assert!(matches!(item.phase(), ItemPhase::Fixing { .. }));
    assert_eq!(rig.github.reviews(1).len(), 2);
    assert_eq!(rig.notifications().len(), 1);
    assert!(rig.notifications()[0].contains("\nStatus: ❓ needs your decision\n"));
}

#[tokio::test]
async fn description_publication_supplies_measured_sections_without_a_lead_file() {
    let mut rig = solo_rig().await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.item_where("1.1", "reviewing", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    rig.stop().await.unwrap();
    let body = &rig.github.pulls()[0].body;
    let head = rig.remote_tip(&format!("agents/claude-1/{}-1.1", tasks[0]));
    assert!(body.contains("## Size\n"), "{body}");
    assert!(body.contains(&format!("Commit: [`{head}`](")), "{body}");
    assert!(body.contains("The lead supplied no description."), "{body}");
}

#[tokio::test]
async fn description_publication_refreshes_a_file_only_change_and_strips_owned_sections() {
    let mut rig = solo_rig().await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.item_where("1.1", "reviewing", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    rig.stop().await.unwrap();
    let before = rig.github.pulls()[0].head.clone();
    std::fs::write(rig.home.task_dir(&tasks[0]).join("description.md"),
        "## What and why\n\nŻółć: file-only update.\n\n## Size\n\nInvented size.\n\n## Gate\n\nInvented gate.\n\n## Out of scope\n\nOther work.\n").unwrap();
    rig.start().await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();
    let pull = &rig.github.pulls()[0];
    assert_eq!(pull.head, before);
    assert!(pull.body.contains("Żółć: file-only update."), "{}", pull.body);
    assert!(!pull.body.contains("Invented"), "{}", pull.body);
    assert!(pull.body.contains("Other work."), "{}", pull.body);
    assert_eq!(pull.body.matches("## Size\n").count(), 1);
    assert_eq!(pull.body.matches("## Gate\n").count(), 1);
}

#[tokio::test]
async fn description_instructions_and_gate_provenance_reach_leads_reviewers_and_verifiers() {
    let mut rig = fixing_rig(5).await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let state = rig
        .item_where("1.1", "done", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();
    let initial = rig.kept_prompt(&tasks[0], 1);
    assert!(
        initial.contains(
            rig.home
                .task_dir(&tasks[0])
                .join("description-1.1.md")
                .to_str()
                .unwrap()
        ),
        "{initial}"
    );
    let team = &state.teams()[0];
    for reviewer in team.reviewers() {
        let count = rig.runs(reviewer.task());
        for run in 1..=count {
            let prompt = rig.kept_prompt(reviewer.task(), usize::try_from(run).unwrap());
            assert!(prompt.contains("## Harness gate at the reviewed commit"), "{prompt}");
            assert!(prompt.contains("Do not run the gate."), "{prompt}");
            assert!(
                !prompt.contains("Run the repository's gate with `agent gate`"),
                "{prompt}"
            );
        }
    }
}

#[tokio::test]
async fn standing_item_legacy_utc_notice_is_not_duplicated_after_restart_in_a_non_utc_zone() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep,work"),
            normal("claude-1", "fail"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    rig.status_is(&tasks[1], TaskStatus::Failed).await;
    rig.status_is(&tasks[0], TaskStatus::Waiting).await;
    let notice = rig.notification_with("waits with item 1.1 behind failed member").await;
    assert!(notice.contains("Z with: STATUS: FAILED"), "{notice}");
    rig.stop().await.unwrap();

    rig.set_zone(agent_core::local_time::Zone::Fixed(
        time::UtcOffset::from_hms(1, 0, 0).expect("valid"),
    ));
    rig.start().await;
    looked_again(&rig).await;
    looked_again(&rig).await;
    rig.stop().await.unwrap();

    let notices: Vec<_> = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("waits with item 1.1 behind failed member"))
        .collect();
    assert_eq!(notices, vec![notice]);
}

#[tokio::test]
async fn short_status_lists_every_failed_reviewer_from_fake_cli_runs() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "fail-tool"),
            investigator("inv-r2", "fail-tool"),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.state_where("both reviewers to fail", |state| {
        let reviewers = state.team(&team).unwrap().reviewers();
        reviewers.len() == 2 && reviewers.iter().all(|member| member.status() == TaskStatus::Failed)
    })
    .await;
    let mut shown = Vec::new();
    crate::commands::status::status_shown(
        &mut crate::client::Connection::connect(&rig.home.socket_file())
            .await
            .unwrap(),
        None,
        &crate::commands::status::Activity::new(
            rig.home.clone(),
            agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
        ),
        crate::commands::status::Detail::Short,
        &mut shown,
    )
    .await
    .unwrap();
    rig.stop().await.unwrap();

    let shown = String::from_utf8(shown).unwrap();
    let state = rig.state();
    let reviewers = state.team(&team).unwrap().reviewers();
    assert_eq!(reviewers.len(), 2);
    for reviewer in reviewers {
        assert_eq!(reviewer.status(), TaskStatus::Failed);
        assert!(
            shown
                .lines()
                .any(|line| line.contains(reviewer.task().as_str()) && line.contains("reviewer")),
            "{shown}"
        );
    }
    assert!(
        shown
            .lines()
            .any(|line| line.contains("tasks:") && line.contains("2 failed")),
        "{shown}"
    );
}

// Rule: the show of a round reads its lead task's stages.json and keeps the newest record of each stage and check.
#[tokio::test]
async fn the_show_of_a_round_carries_the_newest_stage_records_of_its_lead_task() {
    use agent_core::config::{AbsolutePath, StageName};
    use agent_core::ids::RoundId;
    use agent_core::protocol::Target;
    use agent_core::state::{StageCheckRecord, StageCheckResult};

    use crate::daemon::owner::fixture::Daemon;
    use crate::fixtures::{at, task, team_id, team_state};

    let mut state = team_state();
    let round: RoundId = "round-20261111-153001-q1w2".parse().unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .open_round(round.clone(), Some("1.1".parse().unwrap()), at(10))
        .unwrap();
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let log: AbsolutePath = daemon.home.root().join("stage.log").to_str().unwrap().parse().unwrap();
    let older = StageCheckRecord::new(
        StageName::BeforePrMerged,
        "build-pdf".parse().unwrap(),
        "1".repeat(40).parse().unwrap(),
        StageCheckResult::Failed {
            exit_code: std::num::NonZeroI32::new(1).unwrap(),
        },
        log.clone(),
        at(10),
    );
    let newer = StageCheckRecord::new(
        StageName::BeforePrMerged,
        "build-pdf".parse().unwrap(),
        "2".repeat(40).parse().unwrap(),
        StageCheckResult::Passed,
        log,
        at(20),
    );
    owner
        .parts
        .store
        .save_stage_records(&task(1), &[older, newer.clone()])
        .await
        .unwrap();

    let reply = owner.show(&Target::Round(round)).await.unwrap();

    let Reply::Round { round } = reply else {
        panic!("expected a round detail: {reply:?}");
    };
    assert_eq!(round.stages, vec![newer]);
}

// Rule: the status of an accepting team carries the outcome of its failed check from the lead task's stages.json.
#[tokio::test]
async fn the_status_of_an_accepting_team_carries_the_outcome_of_its_failed_check() {
    use agent_core::config::{AbsolutePath, StageName};
    use agent_core::protocol::AcceptanceSummary;
    use agent_core::state::{Acceptance, StageCheckOutcome, StageCheckRecord, StageCheckResult};

    use crate::daemon::owner::fixture::Daemon;
    use crate::fixtures::{at, team_id, team_state};

    let commit = "a".repeat(40).parse().unwrap();
    let mut state = team_state();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .record_acceptance(Acceptance::Failed {
            commit,
            checks: vec!["site-check".parse().unwrap()],
            since: at(10),
            next_look: at(70),
        });
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let lead = owner.lead_of(&team_id(0)).unwrap();
    let log: AbsolutePath = daemon
        .home
        .root()
        .join("site-check.log")
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let record = StageCheckRecord::new(
        StageName::BeforeTaskCloses,
        "site-check".parse().unwrap(),
        "a".repeat(40).parse().unwrap(),
        StageCheckResult::TimedOut,
        log,
        at(10),
    );
    owner
        .parts
        .store
        .save_stage_records(&lead.task, std::slice::from_ref(&record))
        .await
        .unwrap();

    let reply = owner.status(None).await.unwrap();

    let Reply::Teams { teams } = reply else {
        panic!("expected team summaries: {reply:?}");
    };
    let Some(AcceptanceSummary::Failed { checks, .. }) = &teams[0].acceptance else {
        panic!("expected a failed acceptance: {:?}", teams[0].acceptance);
    };
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].name.as_str(), "site-check");
    assert_eq!(checks[0].outcome, StageCheckOutcome::TimedOut);
}

#[tokio::test]
async fn the_status_reports_unavailable_outcomes_when_the_stage_records_of_an_accepting_team_are_corrupt() {
    use agent_core::protocol::AcceptanceSummary;
    use agent_core::state::Acceptance;

    use crate::daemon::owner::fixture::Daemon;
    use crate::fixtures::{at, team_id, team_state};

    let mut state = team_state();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .record_acceptance(Acceptance::Failed {
            commit: "a".repeat(40).parse().unwrap(),
            checks: vec!["site-check".parse().unwrap()],
            since: at(10),
            next_look: at(70),
        });
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let lead = owner.lead_of(&team_id(0)).unwrap();
    std::fs::create_dir_all(daemon.home.records_dir(&lead.task)).unwrap();
    std::fs::write(daemon.home.stages_file(&lead.task), "not json").unwrap();

    let reply = owner.status(None).await.unwrap();

    let Reply::Teams { teams } = reply else {
        panic!("expected team summaries: {reply:?}");
    };
    let Some(AcceptanceSummary::Failed { checks, .. }) = &teams[0].acceptance else {
        panic!("expected a failed acceptance: {:?}", teams[0].acceptance);
    };
    assert!(checks.is_empty(), "{checks:?}");
}

#[tokio::test]
async fn the_show_of_a_round_fails_when_its_stage_records_are_corrupt() {
    use agent_core::ids::RoundId;
    use agent_core::protocol::{FailureKind, Target};

    use crate::daemon::owner::fixture::Daemon;
    use crate::fixtures::{at, team_id, team_state};

    let mut state = team_state();
    let round: RoundId = "round-20261111-153001-q1w2".parse().unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .open_round(round.clone(), Some("1.1".parse().unwrap()), at(10))
        .unwrap();
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let lead = owner.lead_of(&team_id(0)).unwrap();
    std::fs::create_dir_all(daemon.home.records_dir(&lead.task)).unwrap();
    std::fs::write(daemon.home.stages_file(&lead.task), "not json").unwrap();

    let error = owner.show(&Target::Round(round)).await.unwrap_err();

    assert_eq!(error.kind, FailureKind::Internal);
    assert!(error.message.contains("stage records"), "{error:?}");
}

#[tokio::test]
async fn the_show_of_a_round_fails_when_its_checks_record_is_corrupt() {
    use agent_core::ids::RoundId;
    use agent_core::protocol::{FailureKind, Target};

    use crate::daemon::owner::fixture::Daemon;
    use crate::fixtures::{at, team_id, team_state};

    let mut state = team_state();
    let round: RoundId = "round-20261111-153001-q1w2".parse().unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .open_round(round.clone(), Some("1.1".parse().unwrap()), at(10))
        .unwrap();
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let lead = owner.lead_of(&team_id(0)).unwrap();
    std::fs::create_dir_all(daemon.home.records_dir(&lead.task)).unwrap();
    std::fs::write(daemon.home.checks_file(&lead.task), "not json").unwrap();

    let error = owner.show(&Target::Round(round)).await.unwrap_err();

    assert_eq!(error.kind, FailureKind::Internal);
    assert!(error.message.contains("checks record"), "{error:?}");
}

#[tokio::test]
async fn the_show_of_a_round_gives_the_non_human_allowances_of_its_checks_record() {
    use agent_core::decide::checks::Subject;
    use agent_core::decide::control::DecidedBy;
    use agent_core::ids::RoundId;
    use agent_core::protocol::{Reply, Target};
    use agent_core::state::{ChecksRecord, SubjectDecidedBy};

    use crate::daemon::owner::fixture::Daemon;
    use crate::fixtures::{at, team_id, team_state};

    let mut state = team_state();
    let round: RoundId = "round-20261111-153001-q1w2".parse().unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .open_round(round.clone(), Some("1.1".parse().unwrap()), at(10))
        .unwrap();
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let lead = owner.lead_of(&team_id(0)).unwrap();
    let decider = DecidedBy::Supervisor {
        name: "alpha".parse().unwrap(),
    };
    let mut record = ChecksRecord::default();
    record.allow(&["1.1".parse().unwrap()], &[Subject::NoTests], decider.clone());
    std::fs::create_dir_all(daemon.home.records_dir(&lead.task)).unwrap();
    std::fs::write(
        daemon.home.checks_file(&lead.task),
        serde_json::to_string_pretty(&record).unwrap(),
    )
    .unwrap();

    let reply = owner.show(&Target::Round(round)).await.unwrap();

    let Reply::Round { round: detail } = reply else {
        panic!("not a round: {reply:?}");
    };
    assert_eq!(
        detail.allowed_by,
        vec![SubjectDecidedBy {
            subject: Subject::NoTests,
            by: decider,
        }]
    );
}

#[tokio::test]
async fn the_show_of_a_round_keeps_each_check_and_the_newest_when_records_arrive_newest_first() {
    use agent_core::config::{AbsolutePath, StageName};
    use agent_core::ids::RoundId;
    use agent_core::protocol::Target;
    use agent_core::state::{StageCheckRecord, StageCheckResult};

    use crate::daemon::owner::fixture::Daemon;
    use crate::fixtures::{at, task, team_id, team_state};

    let mut state = team_state();
    let round: RoundId = "round-20261111-153001-q1w2".parse().unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .open_round(round.clone(), Some("1.1".parse().unwrap()), at(10))
        .unwrap();
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let log: AbsolutePath = daemon.home.root().join("stage.log").to_str().unwrap().parse().unwrap();
    let newest_build = StageCheckRecord::new(
        StageName::BeforePrMerged,
        "build-pdf".parse().unwrap(),
        "2".repeat(40).parse().unwrap(),
        StageCheckResult::Passed,
        log.clone(),
        at(30),
    );
    let site = StageCheckRecord::new(
        StageName::BeforePrMerged,
        "site".parse().unwrap(),
        "1".repeat(40).parse().unwrap(),
        StageCheckResult::Failed {
            exit_code: std::num::NonZeroI32::new(1).unwrap(),
        },
        log.clone(),
        at(20),
    );
    let older_build = StageCheckRecord::new(
        StageName::BeforePrMerged,
        "build-pdf".parse().unwrap(),
        "1".repeat(40).parse().unwrap(),
        StageCheckResult::Failed {
            exit_code: std::num::NonZeroI32::new(1).unwrap(),
        },
        log,
        at(10),
    );
    owner
        .parts
        .store
        .save_stage_records(&task(1), &[newest_build.clone(), site.clone(), older_build])
        .await
        .unwrap();

    let reply = owner.show(&Target::Round(round)).await.unwrap();

    let Reply::Round { round } = reply else {
        panic!("expected a round detail: {reply:?}");
    };
    assert_eq!(round.stages, vec![newest_build, site]);
}
