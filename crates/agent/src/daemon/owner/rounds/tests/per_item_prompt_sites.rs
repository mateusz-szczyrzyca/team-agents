//! The texts a daemon of a per-item team sends are the per-item ones, and those of an integration team the old ones:
//! the choice is made from the team's mode at each place that renders a text of an agent, so each place is run here
//! through the daemon, not through the helper that renders.

use std::fmt::Write as _;

use agent_core::state::{ItemPhase, MergeMode};
use agent_core::status::TaskStatus;

use super::rig::{ONE, Rig, investigator, normal};

/// A reviewer that approves.
const APPROVING: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

/// A reviewer that asks for a change the first time and approves afterwards.
const CHANGES_ONCE: &str = "verify:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/lib.rs:7 — the case is untested → add coverage\\n   CHECK: read src/lib.rs:7,verify:VERDICT: APPROVE\\nSUMMARY: fixed";

/// Adds `table` to the configuration of `rig`, before the daemon starts.
fn configure(rig: &Rig, table: &str) {
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    writeln!(config, "{table}").unwrap();
    std::fs::write(rig.home.config_file(), config).unwrap();
}

/// The messages the bus kept for `recipient`, as text.
fn bus_to(rig: &Rig, recipient: &str) -> Vec<String> {
    let text = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap_or_default();
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|message| message["from"] == "agentbus" && message["to"] == recipient)
        .map(|message| message["text"].as_str().unwrap().to_owned())
        .collect()
}

/// The texts the bus of `rig` keeps, every file of its directory read as text: the messages are kept whole there.
fn bus_texts(rig: &Rig) -> String {
    let mut texts = String::new();
    let mut dirs = vec![rig.home.root().join("bus")];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else if let Ok(text) = std::fs::read_to_string(&path) {
                texts.push_str(&text);
            }
        }
    }
    texts
}

// Rule: a member of a per-item team whose pull request gets findings is told to fix the pull request on its own
// branch, not to merge an integration branch.
#[tokio::test]
async fn a_per_item_member_is_told_to_fix_its_own_pull_request_in_its_fix_pass() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "work,fix-work"),
            investigator("inv-r1", CHANGES_ONCE),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    configure(&rig, "publication = \"per-item\"");
    rig.start().await;
    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;

    let prompt = rig.prompt(&tasks[1], 2).await;
    rig.item_where("1.1", "merged after the fix pass", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    rig.stop().await.unwrap();

    assert!(
        prompt.contains("Your item's pull request is open on your branch"),
        "{prompt}"
    );
    assert!(!prompt.contains("Your coordinator publishes"), "{prompt}");
}

// Rule: the coordinator of a per-item team is told that a member finished with the per-item text, and the coordinator of
// an integration team with the old one.
#[tokio::test]
async fn the_notice_of_a_finished_member_follows_the_mode_of_the_team() {
    let mut texts = Vec::new();
    for per_item in [true, false] {
        let mut rig = Rig::new(
            &[
                investigator("inv-lead", "sleep"),
                normal("claude-1", "work"),
                investigator("inv-r1", APPROVING),
                investigator("inv-r2", APPROVING),
            ],
            5,
            true,
        )
        .await;
        if per_item {
            configure(&rig, "publication = \"per-item\"");
        }
        rig.start().await;
        rig.run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
            .await;
        rig.wait_for("the coordinator was told that the member finished", || {
            bus_to(&rig, "inv-lead")
                .iter()
                .any(|text| text.contains("reported DONE"))
        })
        .await;
        let told = bus_to(&rig, "inv-lead");
        rig.stop().await.unwrap();
        texts.push(told.into_iter().find(|text| text.contains("reported DONE")).unwrap());
    }

    assert!(
        texts[0].contains("The harness makes the item's own branch"),
        "{}",
        texts[0]
    );
    assert!(!texts[0].contains("Integrate it"), "{}", texts[0]);
    assert!(texts[1].contains("Integrate it"), "{}", texts[1]);
    assert!(
        !texts[1].contains("The harness makes the item's own branch"),
        "{}",
        texts[1]
    );
}

// Rule: in a per-item team the lead of a member that is gone is not given its work, and the member's task fails; in an
// integration team the lead is given the work with the old text.
#[tokio::test]
async fn the_briefing_of_a_lead_that_takes_a_gone_members_work_follows_the_mode_of_the_team() {
    let mut briefings = Vec::new();
    for per_item in [true, false] {
        let mut rig = Rig::new(
            &[
                investigator("inv-lead", "sleep,work"),
                normal("claude-1", "nostatus"),
                investigator("inv-r1", APPROVING),
                investigator("inv-r2", APPROVING),
            ],
            5,
            true,
        )
        .await;
        if per_item {
            configure(&rig, "publication = \"per-item\"");
        }
        configure(&rig, "[replacement]\nagents = [\"inv-lead\"]");
        rig.start().await;
        let (_, tasks) = rig
            .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
            .await;
        if per_item {
            // A per-item lead cannot write the member's worktree or publish its item, so the lead is not given the work
            // and the task fails as a task with no lead does (#756).
            rig.status_is(&tasks[1], TaskStatus::Failed).await;
            // The human is told that the member's task failed, with the task's name in the notice.
            let told = rig.notification_with("ended without a status").await;
            assert!(told.contains(&tasks[1].to_string()), "{told}");
            let prompt = bus_texts(&rig);
            rig.stop().await.unwrap();
            briefings.push(prompt);
            continue;
        }
        rig.wait_for("the lead was given the member's work", || {
            bus_texts(&rig).contains("WORK OF A MEMBER THAT IS GONE")
        })
        .await;
        let prompt = bus_texts(&rig);
        rig.stop().await.unwrap();
        briefings.push(prompt);
    }

    assert!(
        !briefings[0].contains("WORK OF A MEMBER THAT IS GONE"),
        "{}",
        briefings[0]
    );
    assert!(!briefings[0].contains("are yours to use"), "{}", briefings[0]);
    assert!(briefings[1].contains("are yours to use"), "{}", briefings[1]);
}

// Rule: the first prompts of the coordinator and of a member are composed with the role and the items text of the
// team's mode: the per-item ones in a per-item team, the old ones in an integration team.
#[tokio::test]
async fn the_first_prompts_of_a_coordinator_and_a_member_follow_the_mode_of_the_team() {
    let mut prompts = Vec::new();
    for per_item in [true, false] {
        let mut rig = Rig::new(
            &[
                investigator("inv-lead", "sleep"),
                normal("claude-1", "work"),
                investigator("inv-r1", APPROVING),
                investigator("inv-r2", APPROVING),
            ],
            5,
            true,
        )
        .await;
        if per_item {
            configure(&rig, "publication = \"per-item\"");
        }
        rig.start().await;
        let (_, tasks) = rig
            .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
            .await;
        let coordinator = rig.prompt(&tasks[0], 1).await;
        let member = rig.prompt(&tasks[1], 1).await;
        rig.stop().await.unwrap();
        prompts.push((coordinator, member));
    }
    let [
        (per_item_coordinator, per_item_member),
        (integration_coordinator, integration_member),
    ] = &prompts[..]
    else {
        panic!("one pair of prompts for each mode");
    };

    assert!(
        per_item_coordinator.contains("You plan, split, answer and delegate"),
        "{per_item_coordinator}"
    );
    assert!(
        per_item_coordinator.contains("you do not integrate that branch"),
        "{per_item_coordinator}"
    );
    assert!(
        !per_item_coordinator.contains("you integrate their branches"),
        "{per_item_coordinator}"
    );
    assert!(
        per_item_member.contains("The harness makes the item's own branch and pull request"),
        "{per_item_member}"
    );
    assert!(
        !per_item_member.contains("Do not touch the branches of the others."),
        "{per_item_member}"
    );

    assert!(
        integration_coordinator.contains("you integrate their branches"),
        "{integration_coordinator}"
    );
    assert!(
        !integration_coordinator.contains("you do not integrate that branch"),
        "{integration_coordinator}"
    );
    assert!(
        integration_member.contains("Do not touch the branches of the others."),
        "{integration_member}"
    );
    assert!(
        !integration_member.contains("The harness makes the item's own branch and pull request"),
        "{integration_member}"
    );
}
