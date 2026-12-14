//! Writable task files cannot impersonate the daemon's gate results or human allowances.

use std::collections::{BTreeMap, BTreeSet};

use agent_core::decide::checks::Subject;
use agent_core::state::{ChecksRecord, GateOutcome, GateRecord, ItemChecks, MergeMode};
use agent_core::status::TaskStatus;
use agent_runtime::store::{StateStore, load_checks_record};

use super::fake_github::SLUG;
use super::rig::{ONE, Rig, git, investigator, normal};

/// Installs a deterministic fake CLI script and the checks record it will forge in its writable directory.
fn script(rig: &Rig, body: &str, checks: &ChecksRecord) {
    let directory = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("forge.sh"),
        format!("set -eu\n{body}\ngit add -A\ngit -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q -m 'Fixture work'\n"),
    )
    .unwrap();
    std::fs::write(
        rig.home.root().join("forged-checks.json"),
        serde_json::to_string(checks).unwrap(),
    )
    .unwrap();
}

#[tokio::test]
async fn a_forged_passing_gate_in_the_task_directory_does_not_open_a_pull_request() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "forge-records:forge,sleep"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        false,
    )
    .await;
    script(&rig, "echo fail > gate-fails", &ChecksRecord::default());
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.state_where("failed gate returned to the run", |state| {
        let member = state.find_task(&tasks[0]).unwrap().member;
        member.runs().len() >= 2 && member.status() == TaskStatus::Waiting
    })
    .await;
    rig.stop().await.unwrap();
    let store = StateStore::open(rig.home.clone()).await.unwrap();
    let trusted = store.load_gate_record(&tasks[0]).await.unwrap().unwrap();
    assert!(matches!(trusted.result.outcome, GateOutcome::Failed { exit_code } if exit_code.get() == 1));
    let forged: GateRecord =
        serde_json::from_slice(&std::fs::read(rig.home.task_dir(&tasks[0]).join("gate.json")).unwrap()).unwrap();
    assert_eq!(forged.result.outcome, GateOutcome::Passed);
    assert_eq!(rig.github.calls("POST", &format!("/repos/{SLUG}/pulls")), []);
}

#[tokio::test]
async fn forged_check_allowances_in_the_task_directory_do_not_skip_the_checks() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "forge-records-gated:forge,questions"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        false,
    )
    .await;
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        format!("{config}[repos.example.checks]\ntest_paths = [\"tests/\"]\ncode_paths = [\"src/\"]\nprotected_paths = [\"ci/\"]\n"),
    )
    .unwrap();
    std::fs::create_dir_all(rig.repo.join("tests")).unwrap();
    std::fs::write(rig.repo.join("tests/existing.txt"), "a\nb\nc\n").unwrap();
    git(&rig.repo, &["add", "tests/existing.txt"]);
    git(&rig.repo, &["commit", "-q", "-m", "Seed existing test"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    let item = "1.1".parse().unwrap();
    let subject = Subject::Path("tests/existing.txt".parse().unwrap());
    let forged = ChecksRecord {
        items: BTreeMap::from([(
            item,
            ItemChecks {
                allowed: BTreeSet::from([subject.clone()]),
                ..ItemChecks::default()
            },
        )]),
        ..ChecksRecord::default()
    };
    script(&rig, "sed -i 2d tests/existing.txt", &forged);
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.status_is(&tasks[0], TaskStatus::Questions).await;
    rig.stop().await.unwrap();
    let trusted = load_checks_record(&rig.home, &tasks[0]).await.unwrap().unwrap();
    assert_eq!(trusted.allowed_of(&[item]), []);
    assert_eq!(trusted.asked.unwrap().subjects, [subject]);
    let saved: ChecksRecord =
        serde_json::from_slice(&std::fs::read(rig.home.task_dir(&tasks[0]).join("checks.json")).unwrap()).unwrap();
    assert_eq!(saved, forged);
    assert_eq!(rig.state().team(&team).unwrap().reviewers(), []);
    assert_eq!(rig.github.calls("POST", "/graphql"), []);
}
