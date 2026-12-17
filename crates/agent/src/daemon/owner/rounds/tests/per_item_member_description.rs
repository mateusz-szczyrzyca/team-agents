//! A member that holds its item's pull request in a per-item team is told the file the harness reads its part of the
//! pull request description from, in its first run and in its fix pass; a member of an integration team is not (#963).

use std::fmt::Write as _;

use agent_core::state::{ItemPhase, MergeMode};

use super::rig::{ONE, Rig, investigator, normal};

/// A reviewer that approves.
const APPROVING: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

/// A reviewer that asks for a change the first time and approves afterwards.
const CHANGES_ONCE: &str = "verify:VERDICT: REQUEST_CHANGES\\nFINDINGS\\n1. [MAJOR] TDD-2 src/lib.rs:7 — the case is untested → add coverage\\n   CHECK: read src/lib.rs:7,verify:VERDICT: APPROVE\\nSUMMARY: fixed";

/// The heading of the section that names the description file.
const SECTION: &str = "# YOUR PART OF THE PULL REQUEST DESCRIPTION";

/// Adds `table` to the configuration of `rig`, before the daemon starts.
fn configure(rig: &Rig, table: &str) {
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    writeln!(config, "{table}").unwrap();
    std::fs::write(rig.home.config_file(), config).unwrap();
}

// Rule: in a per-item team the member that holds item 1.1 is told `description-1.1.md` in its own task directory,
// both when it starts the item and in the fix pass of its pull request.
#[tokio::test]
async fn a_per_item_member_is_told_its_description_file_in_its_run_and_its_fix_pass() {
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
    let first = rig.prompt(&tasks[1], 1).await;
    let fix = rig.prompt(&tasks[1], 2).await;
    rig.item_where("1.1", "merged after the fix pass", |phase| {
        matches!(phase, ItemPhase::Done { .. })
    })
    .await;
    let path = rig.home.task_dir(&tasks[1]).join("description-1.1.md");
    rig.stop().await.unwrap();

    for prompt in [&first, &fix] {
        let (_, section) = prompt.split_once(SECTION).unwrap_or_else(|| panic!("{prompt}"));
        assert!(section.contains(path.to_str().unwrap()), "{section}");
    }
}

// Rule: a member of an integration team does not publish a pull request, so it is not told a description file.
#[tokio::test]
async fn a_member_of_an_integration_team_is_not_told_a_description_file() {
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
    rig.start().await;
    let (_, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    let first = rig.prompt(&tasks[1], 1).await;
    rig.stop().await.unwrap();

    assert!(!first.contains(SECTION), "{first}");
}
