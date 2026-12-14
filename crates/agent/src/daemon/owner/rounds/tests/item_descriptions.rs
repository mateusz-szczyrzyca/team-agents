//! A lead's publications keep separate contributions, with a legacy fallback.

use agent_core::state::{ItemPhase, MergeMode};

use super::rig::{ONE, Rig, investigator, normal};

/// Sequential items produce two publications from the same lead task.
const ITEMS: &str = "Build things.\n\n2. Second\n[ ] 2.1 Second item\n\n3. Third\nDepends on: 2\n[ ] 3.1 Third item\n";

/// Both reviewers approve each publication so the next item can start.
const APPROVE: &str = "done:VERDICT: APPROVE\\nSUMMARY: fine";

/// Install a fake lead action that writes task files and makes distinct work on each item branch.
fn description_script(rig: &Rig, files: &str) {
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    let text = format!(
        "set -eu\ntask_dir='{}/tasks/'\"$(basename \"$PWD\")\"\n{files}\nbranch=$(git symbolic-ref --short HEAD)\nprintf '%s\\n' \"$branch\" > item-work.txt\ngit add item-work.txt\ngit -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false commit -q -m 'Do the item'\n",
        rig.home.root().display()
    );
    std::fs::write(scripts.join("descriptions.sh"), text).unwrap();
}

#[tokio::test]
async fn two_prs_of_one_lead_are_published_with_their_own_descriptions() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "script:descriptions,script:descriptions,hold"),
            investigator("inv-r1", APPROVE),
            investigator("inv-r2", APPROVE),
        ],
        3,
        false,
    )
    .await;
    description_script(
        &rig,
        "printf 'Fixes #201\\n' > \"$task_dir/description-2.1.md\"\nprintf 'Fixes #301\\n' > \"$task_dir/description-3.1.md\"\nprintf 'Legacy contribution\\n' > \"$task_dir/description.md\"",
    );
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ITEMS, MergeMode::Autopilot, None).await;
    rig.item_where("3.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    rig.stop().await.unwrap();
    let pulls = rig.github.pulls();
    assert_eq!(pulls.len(), 2);
    for (item, own, other) in [("2.1", "Fixes #201", "Fixes #301"), ("3.1", "Fixes #301", "Fixes #201")] {
        let head = format!("agents/claude-1/{}-{item}", tasks[0]);
        let pull = pulls.iter().find(|pull| pull.head == head).unwrap();
        assert!(pull.body.contains(own), "{}", pull.body);
        assert!(!pull.body.contains(other), "{}", pull.body);
        assert!(!pull.body.contains("Legacy contribution"), "{}", pull.body);
    }
}

#[tokio::test]
async fn a_task_with_only_description_md_still_publishes_it() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "script:descriptions,hold"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        3,
        false,
    )
    .await;
    description_script(&rig, "printf 'Fixes #305\\n' > \"$task_dir/description.md\"");
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    rig.stop().await.unwrap();
    assert!(rig.github.pulls()[0].body.contains("Fixes #305"));
    let prompt = rig.kept_prompt(&tasks[0], 1);
    let (_, instruction) = prompt
        .split_once("# YOUR PART OF THE PULL REQUEST DESCRIPTION\n")
        .unwrap();
    let instruction = instruction.replace(&rig.home.task_dir(&tasks[0]).display().to_string(), "<task-dir>");
    assert_eq!(
        instruction.trim(),
        include_str!("../../../../../tests/golden/item-description.txt").trim()
    );
}

#[tokio::test]
async fn an_empty_item_description_does_not_publish_the_legacy_file() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "script:descriptions,hold"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        3,
        false,
    )
    .await;
    description_script(
        &rig,
        "printf '' > \"$task_dir/description-1.1.md\"\nprintf 'Old contribution\\n' > \"$task_dir/description.md\"",
    );
    rig.start().await;
    rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    rig.item_where("1.1", "in review", |phase| matches!(phase, ItemPhase::InReview { .. }))
        .await;
    rig.stop().await.unwrap();
    let pulls = rig.github.pulls();
    let body = &pulls[0].body;
    assert!(body.contains("The lead supplied no description."), "{body}");
    assert!(!body.contains("Old contribution"), "{body}");
}

#[tokio::test]
async fn a_live_run_rewriting_its_description_reaches_no_publication() {
    let daemon = crate::daemon::owner::fixture::Daemon::new(&crate::fixtures::solo_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let records = daemon.home.records_dir(&crate::fixtures::task(1));
    std::fs::create_dir_all(&records).unwrap();
    std::fs::write(records.join("description.md"), "taken at the last run end").unwrap();
    let live = daemon.home.task_dir(&crate::fixtures::task(1));
    std::fs::create_dir_all(&live).unwrap();
    std::fs::write(live.join("description.md"), "rewritten by the live run").unwrap();
    let text = owner
        .lead_description_of(&crate::fixtures::task(1), None)
        .await
        .unwrap();
    assert!(text.contains("taken at the last run end"), "{text}");
    assert!(!text.contains("rewritten by the live run"), "{text}");
}

#[tokio::test]
async fn an_unreadable_description_without_a_copy_is_reported_by_publication() {
    let daemon = crate::daemon::owner::fixture::Daemon::new(&crate::fixtures::solo_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let live = daemon.home.task_dir(&crate::fixtures::task(1));
    std::fs::create_dir_all(&live).unwrap();
    std::fs::write(live.join("description.md"), [0xff_u8, 0xfe]).unwrap();
    let error = owner
        .lead_description_of(&crate::fixtures::task(1), None)
        .await
        .expect_err("a refused description is reported, not published as empty");
    assert!(matches!(
        error,
        crate::daemon::owner::rounds::PublishError::Description { .. }
    ));
}

#[tokio::test]
async fn a_baseline_description_taken_at_startup_is_the_one_publication_reads() {
    let daemon = crate::daemon::owner::fixture::Daemon::new(&crate::fixtures::solo_state(), None);
    let live = daemon.home.task_dir(&crate::fixtures::task(1));
    std::fs::create_dir_all(&live).unwrap();
    std::fs::write(live.join("description.md"), "baseline run text").unwrap();
    {
        let store = agent_runtime::store::StateStore::open(daemon.home.clone())
            .await
            .unwrap();
        store.migrate_records().await.unwrap();
    }
    let (owner, _sinks) = daemon.bare_owner().await;
    let text = owner
        .lead_description_of(&crate::fixtures::task(1), None)
        .await
        .unwrap();
    assert!(text.contains("baseline run text"), "{text}");
}

#[tokio::test]
async fn a_symlinked_description_without_a_copy_is_reported_by_publication() {
    let daemon = crate::daemon::owner::fixture::Daemon::new(&crate::fixtures::solo_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let live = daemon.home.task_dir(&crate::fixtures::task(1));
    std::fs::create_dir_all(&live).unwrap();
    std::fs::write(live.join("elsewhere.md"), "readable target").unwrap();
    std::os::unix::fs::symlink(live.join("elsewhere.md"), live.join("description.md")).unwrap();
    let error = owner
        .lead_description_of(&crate::fixtures::task(1), None)
        .await
        .expect_err("a symbolic link is refused, so the PR is not published with an empty description");
    assert!(matches!(
        error,
        crate::daemon::owner::rounds::PublishError::Description { .. }
    ));
}
