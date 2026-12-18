//! Regression coverage for completed fix passes that supplied no commit.

use super::rig::{ONE, Rig, investigator, normal};
use agent_core::state::{ItemPhase, MergeMode};

/// A first-pass finding followed by acceptance of the committed fix.
const CHANGES: &str = "verify:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/lib.rs:7 — the case is untested → add coverage\\n   CHECK: read src/lib.rs:7,verify:VERDICT: APPROVE\\nSUMMARY: fixed";
/// A reviewer with no additional findings.
const APPROVE: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

#[tokio::test]
async fn a_claimed_fix_without_a_commit_is_returned_and_the_corrected_commit_is_verified() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-done,fix-work"),
            investigator("inv-r1", CHANGES),
            investigator("inv-r2", APPROVE),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let correction = rig.prompt(&tasks[0], 3).await;
    rig.item_where("1.1", "merged after the correction", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    rig.stop().await.unwrap();

    assert!(correction.contains("FIXED needs a commit"), "{correction}");
    assert!(correction.contains("agent gate"), "{correction}");
    assert_eq!(rig.runs(&tasks[0]), 3);
    assert_eq!(rig.github.reviews(1).len(), 4);
}

#[tokio::test]
async fn repeated_uncommitted_fixes_send_one_notice_naming_the_round_and_recovery_command() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-done"),
            investigator("inv-r1", CHANGES),
            investigator("inv-r2", APPROVE),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let notice = rig.notification_with("FIXED needs a commit").await;
    for _ in 0..3 {
        let reply = crate::client::Connection::connect(&rig.home.socket_file())
            .await
            .unwrap()
            .request(
                agent_core::protocol::Client::Cli,
                agent_core::protocol::Command::Status(agent_core::protocol::StatusRequest { target: None }),
            )
            .await
            .unwrap();
        assert!(matches!(reply, agent_core::protocol::Reply::Teams { .. }));
    }
    rig.stop().await.unwrap();
    let state = rig.state();
    let round = state.team(&team).unwrap().rounds().last().unwrap();
    assert!(notice.contains(round.id().as_str()), "{notice}");
    assert!(notice.contains(&format!("agent say {}", tasks[0])), "{notice}");
    assert_eq!(
        rig.notifications()
            .iter()
            .filter(|n| n.contains("FIXED needs a commit"))
            .count(),
        1
    );
    assert_eq!(rig.runs(&tasks[0]), 5);
    assert_eq!(rig.github.reviews(1).len(), 2);
}

#[tokio::test]
async fn an_exhausted_handover_reports_its_human_wait_in_the_round_detail() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-done"),
            investigator("inv-r1", CHANGES),
            investigator("inv-r2", APPROVE),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.notification_with("FIXED needs a commit").await;
    let round = rig.state().team(&team).unwrap().rounds().last().unwrap().id().clone();
    // The wait began when the round went idle: the end of the latest run of the tasks of the round.
    let began = {
        let state = rig.state();
        let found = state.team(&team).unwrap();
        let tasks = found
            .members_in(&round)
            .into_iter()
            .map(|(_, member)| member)
            .chain(found.crew().roster().into_iter().map(|(_, member)| member));
        tasks
            .flat_map(agent_core::state::Member::runs)
            .filter_map(|run| match run.state() {
                agent_core::state::RunState::Ended { at, .. } => Some(*at),
                agent_core::state::RunState::Running => None,
            })
            .max()
            .unwrap()
    };
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            agent_core::protocol::Client::Cli,
            agent_core::protocol::Command::Show(agent_core::protocol::ShowRequest {
                target: agent_core::protocol::Target::Round(round),
            }),
        )
        .await
        .unwrap();
    rig.stop().await.unwrap();
    let agent_core::protocol::Reply::Round { round } = reply else {
        panic!("expected round detail");
    };
    let value = serde_json::to_value(round).unwrap();
    assert_eq!(
        value.get("waiting").and_then(serde_json::Value::as_str),
        Some(format!(
            "an answer of the human, owed by the human since {}",
            agent_core::local_time::Zone::Utc.stamp(began)
        ))
        .as_deref()
    );
}

/// The first reviewer: one finding, then the acceptance of the lead's explanation of it.
const EXPLAINED_REVIEWS_1: &str = "done:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/lib.rs:7 — the case is untested → add coverage\\n   CHECK: read src/lib.rs:7,done:VERDICT: APPROVE\\nFINDING 1: ACCEPTED — the case is covered";
/// The second reviewer: approval, then the acceptance of the explanation.
const EXPLAINED_REVIEWS_2: &str =
    "done:VERDICT: APPROVE,done:VERDICT: APPROVE\\nFINDING 1: ACCEPTED — the case is covered";

#[tokio::test]
async fn a_lead_sent_back_for_a_fix_without_a_commit_may_explain_instead_and_the_review_goes_on() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-done,fix-explain"),
            investigator("inv-r1", EXPLAINED_REVIEWS_1),
            investigator("inv-r2", EXPLAINED_REVIEWS_2),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let correction = rig.prompt(&tasks[0], 3).await;
    rig.item_where("1.1", "merged after the explanation", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    rig.stop().await.unwrap();

    assert!(correction.contains("FIXED needs a commit"), "{correction}");
    assert_eq!(rig.runs(&tasks[0]), 3);
    assert!(!rig.home.questions_file(&tasks[0], std::num::NonZeroU32::MIN).exists());
}

#[tokio::test]
async fn a_lead_held_for_the_human_after_its_send_backs_keeps_the_answer_of_its_pass_taken() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-done"),
            investigator("inv-r1", CHANGES),
            investigator("inv-r2", APPROVE),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.notification_with("FIXED needs a commit").await;
    rig.stop().await.unwrap();

    let state = rig.state();
    let answered = state
        .team(&team)
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap()
        .findings()
        .unwrap()
        .disputes()
        .unwrap()
        .answered_pass;
    assert_eq!(rig.runs(&tasks[0]), 5);
    assert_ne!(
        answered, 0,
        "a lead with no run left to read a new answer must not be asked for one"
    );
}

/// Writes the fake CLI script `name` with `body` in the task directory's `$task_dir` variable.
fn write_script(rig: &Rig, name: &str, body: &str) {
    let directory = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&directory).unwrap();
    let text = format!(
        "set -eu\ntask_dir='{}/tasks/'\"$(basename \"$PWD\")\"\n{body}\n",
        rig.home.root().display()
    );
    std::fs::write(directory.join(format!("{name}.sh")), text).unwrap();
}

// Rule: an unchanged tip with a FIXED finding enters verification when the lead changed the item's description in the
// fix pass; the new description is published and the verifiers are asked without a send-back.
#[tokio::test]
async fn a_fixed_finding_with_a_changed_description_enters_verification() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-script:change-description"),
            investigator("inv-r1", CHANGES),
            investigator("inv-r2", APPROVE),
        ],
        5,
        false,
    )
    .await;
    write_script(
        &rig,
        "change-description",
        r#"printf 'Fixes #201 — rewritten in the fix pass\n' > "$task_dir/description-1.1.md"
touch -t 210001010000.00 "$task_dir/description-1.1.md""#,
    );
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.state_where("the item to merge or the lead to be sent back", |state| {
        state.team(&team).is_some_and(|team| {
            team.item("1.1".parse().unwrap())
                .is_some_and(|item| matches!(item.phase(), ItemPhase::Done { .. }))
                || team.find(&tasks[0]).is_some_and(|(_, member)| member.runs().len() >= 3)
        })
    })
    .await;
    rig.stop().await.unwrap();

    assert_eq!(
        rig.runs(&tasks[0]),
        2,
        "the lead was sent back although the description changed"
    );
    assert_eq!(
        rig.github.reviews(1).len(),
        4,
        "the verifiers were asked to judge the FIXED finding"
    );
    let body = &rig.github.pulls()[0].body;
    assert!(
        body.contains("rewritten in the fix pass"),
        "the changed description is published before verification: {body}"
    );
}

// Rule: a FIXED finding on an unchanged tip without a description change keeps today's send-back.
#[tokio::test]
async fn a_fixed_finding_without_a_description_change_is_sent_back() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-done,fix-work"),
            investigator("inv-r1", CHANGES),
            investigator("inv-r2", APPROVE),
        ],
        5,
        false,
    )
    .await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let correction = rig.prompt(&tasks[0], 3).await;
    rig.item_where("1.1", "merged after the correction", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    rig.stop().await.unwrap();

    assert!(correction.contains("FIXED needs a commit"), "{correction}");
    assert!(correction.contains("agent gate"), "{correction}");
    assert_eq!(rig.runs(&tasks[0]), 3);
}

// Rule: a description written before the judged fix run started does not count as changed in the pass.
#[tokio::test]
async fn a_description_changed_before_the_fix_run_does_not_count() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "script:old-description,fix-done,fix-work"),
            investigator("inv-r1", CHANGES),
            investigator("inv-r2", APPROVE),
        ],
        5,
        false,
    )
    .await;
    write_script(
        &rig,
        "old-description",
        r#"printf 'Fixes #201 — written before the fix pass\n' > "$task_dir/description-1.1.md"
touch -t 200001010000.00 "$task_dir/description-1.1.md"
echo 'run 1' > work-1.txt
git add work-1.txt
git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q -m 'Work before the fix pass'"#,
    );
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let correction = rig.prompt(&tasks[0], 3).await;
    rig.item_where("1.1", "merged after the correction", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    rig.stop().await.unwrap();

    assert!(correction.contains("FIXED needs a commit"), "{correction}");
    assert_eq!(rig.runs(&tasks[0]), 3);
}

// Rule: a description modified exactly when the judged fix run started counts as changed in the pass.
#[tokio::test]
async fn a_description_modified_exactly_when_the_fix_run_started_enters_verification() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work,fix-script:hold-fix"),
            investigator("inv-r1", CHANGES),
            investigator("inv-r2", APPROVE),
        ],
        5,
        false,
    )
    .await;
    write_script(
        &rig,
        "hold-fix",
        r#": > .fake-started-2
for _ in $(seq 1 3600); do
  [[ -f .fake-release-2 ]] && break
  sleep 0.05
done
[[ -f .fake-release-2 ]] || exit 65"#,
    );
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = rig.worktree(&tasks[0]);
    rig.wait_for("the fix pass run to start", || lead.join(".fake-started-2").exists())
        .await;
    let started = {
        let state = rig.state();
        let (_, member) = state.team(&team).unwrap().find(&tasks[0]).unwrap();
        member.runs().last().unwrap().started_at()
    };
    let path = rig.home.task_dir(&tasks[0]).join("description-1.1.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "Fixes #201 — rewritten in the fix pass\n").unwrap();
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_times(
        std::fs::FileTimes::new().set_modified(std::time::SystemTime::from(started.as_utc())),
    )
    .unwrap();
    std::fs::write(lead.join(".fake-release-2"), "").unwrap();
    rig.state_where("the item to merge or the lead to be sent back", |state| {
        state.team(&team).is_some_and(|team| {
            team.item("1.1".parse().unwrap())
                .is_some_and(|item| matches!(item.phase(), ItemPhase::Done { .. }))
                || team.find(&tasks[0]).is_some_and(|(_, member)| member.runs().len() >= 3)
        })
    })
    .await;
    rig.stop().await.unwrap();

    assert_eq!(
        rig.runs(&tasks[0]),
        2,
        "the lead was sent back although the description changed exactly at the run's start"
    );
    assert_eq!(
        rig.github.reviews(1).len(),
        4,
        "the verifiers were asked to judge the FIXED finding"
    );
    let body = &rig.github.pulls()[0].body;
    assert!(
        body.contains("rewritten in the fix pass"),
        "the changed description is published before verification: {body}"
    );
}
