//! The rules file of a repository drives the checklist before the review: `[workers] checklist_minutes` of
//! `rules/example.toml` is read for a team on that repository, not the value of `agents.toml`.

use agent_core::config::{AbsolutePath, Program};
use agent_core::state::{ItemPhase, MergeMode};
use agent_runtime::agentbus::AgentBus;
use std::str::FromStr;

use super::rig::{ONE, Rig, git, investigator, normal};

/// The member's script: it commits code and its test in one commit, and records no gate of its own.
const BOTH: &str = "echo 'fn a() {}' > src/a.txt\ngit add src/a.txt\necho case > tests/new.txt\ngit add tests/new.txt\n\
commit -m 'Add code and its test' -m 'Test-First: not possible — stand-in'\n";

/// A rig whose `agents.toml` turns the checklist on at fifteen minutes and whose rules file for the repository
/// holds `rules` in full.
async fn rig_of(rules: &str) -> Rig {
    let rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "script:both,done:Fixed,sleep"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        true,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    let config = config.replace(
        "[tiers]\n",
        "[agents.glm-1]\ncli = \"claude\"\n[tiers]\nworkers = [\"glm-1\"]\n",
    );
    std::fs::write(
        rig.home.config_file(),
        format!(
            "{config}publication = \"per-item\"\n[repos.example.checks]\ntest_paths = [\"tests/\"]\ncode_paths = [\"src/\"]\n\
worker_checklist = \"docs/review-checklist.md\"\n[workers]\nchecklist_minutes = 15\n"
        ),
    )
    .unwrap();
    std::fs::create_dir_all(rig.home.root().join("rules")).unwrap();
    std::fs::write(rig.home.root().join("rules/example.toml"), rules).unwrap();
    for (name, text) in [
        ("tests/existing.txt", "a\nb\nc\n"),
        ("src/code.txt", "code\n"),
        (
            "docs/review-checklist.md",
            "# Checklist before the review\n\n1. A config key has its docs.\n",
        ),
    ] {
        let file = rig.repo.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    git(&rig.repo, &["add", "-A"]);
    git(&rig.repo, &["commit", "-q", "-m", "Seed checklist inputs"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(
        scripts.join("both.sh"),
        format!("set -eu\ncommit() {{ git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q \"$@\"; }}\n{BOTH}"),
    )
    .unwrap();
    rig
}

/// The bus of the rig's home, as the daemon runs it.
fn bus(rig: &Rig) -> AgentBus {
    AgentBus::new(
        Program::from_str(crate::daemon::owner::fixture::agentbus_binary().to_str().unwrap()).unwrap(),
        AbsolutePath::from_str(rig.home.root().to_str().unwrap()).unwrap(),
    )
}

// Rule: with `[workers] checklist_minutes = 0` in the repository's rules file no checklist is asked, although the
// global configuration still holds the waiting fifteen minutes.
#[tokio::test]
async fn the_checklist_minutes_of_the_rules_file_turn_the_wait_off() {
    let mut rig = rig_of("[workers]\nchecklist_minutes = 0\n").await;
    rig.start().await;
    let (_, _tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::NoMerge, Some("inv-lead"))
        .await;
    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;

    let entries = bus(&rig).helper_list(true).await.unwrap();
    assert!(
        entries.is_empty(),
        "the rules file of the repository, not agents.toml, decides the checklist wait: {entries:?}"
    );
    rig.stop().await.unwrap();
}
