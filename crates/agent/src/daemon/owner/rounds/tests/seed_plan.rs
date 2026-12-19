//! Task-authored worker steps reach the worktree before the first fake CLI runs.

use agent_core::state::{MergeMode, PlanKeeping};
use agent_core::status::TaskStatus;

use super::rig::{Rig, git, investigator, normal};

/// The two steps supplied by the task author, including a dependency.
const LIST: &str = "Seed the work.\n\n1. Work\n[ ] 1.1 Add events\n    Worker steps:\n    - W1 Write żółć\n      Files: docs/log.md\n      Check: grep -q worker_step_given docs/log.md\n    - W2 Write keys\n      Files: config/agents.example.toml\n      Check: grep -q steps_per_task config/agents.example.toml\n      After: W1\n";

/// The exact initial plan the CLI must see.
const SEEDED: &str = "Item 1.1: Add events. Add your own stages after stage 1.\n\n1. Worker steps\n[ ] 1.1 Write żółć\n    Files: docs/log.md\n    Check: grep -q worker_step_given docs/log.md\n    By: worker\n[ ] 1.2 Write keys\n    Files: config/agents.example.toml\n    Check: grep -q steps_per_task config/agents.example.toml\n    By: worker\n    After: 1.1\n";

/// Records the plan observed by each real fake-CLI process, even when it is absent.
const OBSERVE: &str = r#"set -eu
out="$(dirname "$0")/observed"
if test -f "$out"; then out="$out-again"; fi
if test -f .agent/plan.md; then cp .agent/plan.md "$out"; else printf 'missing' > "$out"; fi
"#;

/// Runs a failing fake so no completed-plan policy or publication affects these launch assertions.
async fn rig() -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "script-failed-tool:observe,script-failed-tool:observe"),
            investigator("inv-r1", "done"),
            investigator("inv-r2", "done"),
        ],
        5,
        false,
    )
    .await;
    std::fs::create_dir_all(rig.home.root().join("fake-scripts")).unwrap();
    std::fs::write(rig.home.root().join("fake-scripts/observe.sh"), OBSERVE).unwrap();
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        format!("{config}\n[replacement]\nnew_sessions = 0\nmode = \"off\"\n"),
    )
    .unwrap();
    rig
}

#[tokio::test]
async fn first_cli_sees_seeded_steps_and_later_run_does_not_reseed_missing_plan() {
    let mut rig = rig().await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], LIST, MergeMode::NoMerge, None).await;
    let task = &tasks[0];
    let observed = rig.home.root().join("fake-scripts/observed");
    rig.wait_for("first CLI observation", || observed.exists()).await;
    let actual = std::fs::read_to_string(observed).unwrap();
    // Stop before asserting so the daemon is always joined, including on the RED run.
    rig.state_where("failed first run", |s| {
        s.find_task(task).unwrap().member.status() == TaskStatus::Failed
    })
    .await;
    rig.stop().await.unwrap();
    assert_eq!(actual, SEEDED);
    let state = rig.state();
    let steps = state
        .find_task(task)
        .unwrap()
        .member
        .plan()
        .map(PlanKeeping::seeded_steps)
        .unwrap();
    assert_eq!(
        steps
            .iter()
            .map(|s| (s.id.to_string(), s.title.as_str()))
            .collect::<Vec<_>>(),
        vec![("1.1".into(), "Write żółć"), ("1.2".into(), "Write keys")]
    );
    std::fs::remove_file(rig.worktree(task).join(".agent/plan.md")).unwrap();
    rig.start().await;
    rig.resume(task).await;
    let again = rig.home.root().join("fake-scripts/observed-again");
    rig.wait_for("second CLI observation", || again.exists()).await;
    rig.state_where("failed second run", |s| {
        s.find_task(task).unwrap().member.runs().len() == 2
            && s.find_task(task).unwrap().member.status() == TaskStatus::Failed
    })
    .await;
    rig.stop().await.unwrap();
    assert_eq!(std::fs::read_to_string(again).unwrap(), "missing");
    assert_eq!(
        rig.state()
            .find_task(task)
            .unwrap()
            .member
            .plan()
            .unwrap()
            .seeded_steps()
            .len(),
        2
    );
}

#[tokio::test]
async fn first_cli_keeps_an_existing_plan_byte_for_byte() {
    let mut rig = rig().await;
    let original = "Keep my plan.\n\n1. Own stage\n[>] 1.3 Existing title\n";
    std::fs::create_dir_all(rig.repo.join(".agent")).unwrap();
    std::fs::write(rig.repo.join(".agent/plan.md"), original).unwrap();
    git(&rig.repo, &["add", ".agent/plan.md"]);
    git(&rig.repo, &["commit", "-qm", "Keep an existing plan"]);
    git(&rig.repo, &["push", "-q", "origin", "main"]);
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], LIST, MergeMode::NoMerge, None).await;
    let observed = rig.home.root().join("fake-scripts/observed");
    rig.wait_for("existing plan observation", || observed.exists()).await;
    rig.state_where("failed existing-plan run", |s| {
        s.find_task(&tasks[0]).unwrap().member.status() == TaskStatus::Failed
    })
    .await;
    rig.stop().await.unwrap();
    assert_eq!(std::fs::read_to_string(observed).unwrap(), original);
    assert_eq!(
        std::fs::read_to_string(rig.worktree(&tasks[0]).join(".agent/plan.md")).unwrap(),
        original
    );
    assert_eq!(
        rig.state()
            .find_task(&tasks[0])
            .unwrap()
            .member
            .plan()
            .unwrap()
            .seeded_steps(),
        []
    );
}

/// Provokes both new events through first-run preparation, with their durable scope and fields.
pub(in crate::daemon::owner) async fn record_seed_plan_events(
    observed: &mut std::collections::BTreeSet<agent_core::log::LogEvent>,
) {
    use agent_core::log::LogLevel;
    use agent_runtime::history::Reader;

    for malformed in [false, true] {
        let mut rig = rig().await;
        let list = if malformed {
            LIST.replace("Check: grep -q worker_step_given docs/log.md", "Check: reviewer")
        } else {
            LIST.to_owned()
        };
        rig.start().await;
        let (team, tasks) = rig.run(&["claude-1"], &list, MergeMode::NoMerge, None).await;
        let task = &tasks[0];
        rig.status_is(task, TaskStatus::Failed).await;
        rig.stop().await.unwrap();
        let expected = if malformed {
            "worker_steps_unread"
        } else {
            "plan_seeded"
        };
        let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
        let matching: Vec<_> = logs.iter().filter(|log| log.event().as_str() == expected).collect();
        assert_eq!(matching.len(), 1, "{expected}: {logs:?}");
        let row = matching[0];
        assert_eq!(row.level(), if malformed { LogLevel::Warn } else { LogLevel::Info });
        assert_eq!(row.team(), Some(&team));
        assert_eq!(row.task(), Some(task));
        assert_eq!(row.fields()["item"], "1.1");
        if malformed {
            assert_eq!(
                std::fs::read_to_string(rig.home.root().join("fake-scripts/observed")).unwrap(),
                "missing"
            );
            assert!(!rig.worktree(task).join(".agent/plan.md").exists());
            assert!(row.fields()["error"].as_str().unwrap().contains("line 8"));
        } else {
            assert_eq!(row.fields()["steps"], 2);
        }
        observed.insert(row.event());
    }
}

#[tokio::test]
async fn first_run_records_seeded_or_unread_steps_with_their_scope() {
    let mut observed = std::collections::BTreeSet::new();
    record_seed_plan_events(&mut observed).await;
    assert_eq!(observed.len(), 2);
}

/// Moves a stopped fixture's member between item rounds without publishing either item.
async fn select_seed_item(
    rig: &Rig,
    task: &agent_core::ids::TaskId,
    item: &str,
) -> Result<(), agent_runtime::store::StoreError> {
    use agent_core::state::{ItemPhase, RoundEnd, Timestamp};

    let store = super::rig::open_store(rig).await;
    let mut state = store.load().await?;
    let found = state.find_task(task).unwrap();
    let team_id = found.team.id().clone();
    let old = found.team.open_rounds().next().unwrap();
    let old_id = old.id().clone();
    let old_item = old.item().unwrap();
    let ItemPhase::InProgress { branch, .. } = found.team.item(old_item).unwrap().phase() else {
        panic!("fixture item must be in progress");
    };
    let branch = branch.clone();
    let target = item.parse().unwrap();
    let existing = found.team.round_of(target).map(|round| round.id().clone());
    let at = Timestamp::now(rig.clock_of()).unwrap();
    let mut team = state.team_mut(&team_id).unwrap();
    team.close_round(&old_id, at, RoundEnd::Abandoned).unwrap();
    team.advance_item(old_item, ItemPhase::Pending).unwrap();
    if existing.is_none() {
        team.open_round("round-20261207-000001-seed".parse().unwrap(), Some(target), at)
            .unwrap();
    }
    team.advance_item(
        target,
        ItemPhase::InProgress {
            assignee: "claude-1".parse().unwrap(),
            branch,
        },
    )
    .unwrap();
    if let Some(id) = existing {
        team.reopen_round(&id, at).unwrap();
    }
    store.save(&state).await?;
    Ok(())
}

/// Resumes one failed run and joins the fixture before returning the bytes the CLI saw.
async fn observe_seed_resume(rig: &mut Rig, task: &agent_core::ids::TaskId, runs: usize) -> std::io::Result<String> {
    let observation = rig.home.root().join("fake-scripts/observed-again");
    if observation.exists() {
        std::fs::remove_file(&observation)?;
    }
    rig.start().await;
    rig.resume(task).await;
    rig.state_where("failed seed continuation", |state| {
        let member = state.find_task(task).unwrap().member;
        member.runs().len() == runs && member.status() == TaskStatus::Failed
    })
    .await;
    rig.stop().await.unwrap();
    std::fs::read_to_string(observation)
}

#[tokio::test]
async fn second_item_replaces_the_previous_items_plan_before_its_first_cli() {
    let mut rig = rig().await;
    let list = format!(
        "{LIST}[ ] 1.2 Second item\n    Worker steps:\n    - W1 Second worker\n      Files: second.md\n      Check: exists second.md\n"
    );
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], &list, MergeMode::NoMerge, None).await;
    let task = &tasks[0];
    rig.status_is(task, TaskStatus::Failed).await;
    rig.stop().await.unwrap();
    select_seed_item(&rig, task, "1.2").await.unwrap();
    let actual = observe_seed_resume(&mut rig, task, 2).await.unwrap();
    assert_eq!(
        actual,
        "Item 1.2: Second item. Add your own stages after stage 1.\n\n1. Worker steps\n[ ] 1.1 Second worker\n    Files: second.md\n    Check: exists second.md\n    By: worker\n"
    );
    assert_eq!(
        rig.state()
            .find_task(task)
            .unwrap()
            .member
            .plan()
            .unwrap()
            .seeded_steps()
            .iter()
            .map(|step| step.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Second worker"]
    );

    // Return to a previously visited item, keeping the holder's own plan byte for byte.
    let original = "Keep the first item's fix plan.\n\n1. Fix\n[>] 1.1 Żółć\n";
    std::fs::write(rig.worktree(task).join(".agent/plan.md"), original).unwrap();
    select_seed_item(&rig, task, "1.1").await.unwrap();
    assert_eq!(observe_seed_resume(&mut rig, task, 3).await.unwrap(), original);
}

#[tokio::test]
async fn returning_to_an_earlier_item_does_not_recreate_its_missing_plan() {
    let mut rig = rig().await;
    let list = format!("{LIST}[ ] 1.2 Second item\n    No worker block.\n");
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], &list, MergeMode::NoMerge, None).await;
    let task = &tasks[0];
    rig.status_is(task, TaskStatus::Failed).await;
    rig.stop().await.unwrap();
    select_seed_item(&rig, task, "1.2").await.unwrap();
    assert_eq!(observe_seed_resume(&mut rig, task, 2).await.unwrap(), SEEDED);
    std::fs::remove_file(rig.worktree(task).join(".agent/plan.md")).unwrap();
    select_seed_item(&rig, task, "1.1").await.unwrap();
    assert_eq!(observe_seed_resume(&mut rig, task, 3).await.unwrap(), "missing");
}

#[tokio::test]
async fn fix_pass_of_the_same_item_keeps_its_plan_byte_for_byte() {
    let mut rig = rig().await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], LIST, MergeMode::NoMerge, None).await;
    let task = &tasks[0];
    rig.status_is(task, TaskStatus::Failed).await;
    rig.stop().await.unwrap();
    // Persist an actual fix phase while retaining the original run and round.
    let store = super::rig::open_store(&rig).await;
    let mut state = store.load().await.unwrap();
    let found = state.find_task(task).unwrap();
    let team_id = found.team.id().clone();
    let item = "1.1".parse().unwrap();
    let agent_core::state::ItemPhase::InProgress { assignee, branch } = found.team.item(item).unwrap().phase().clone()
    else {
        panic!("first run must be assigned");
    };
    git(&rig.worktree(task), &["push", "-q", "origin", branch.as_str()]);
    let pr = agent_core::state::PullRequest {
        number: agent_core::state::PrNumber::new(
            std::num::NonZeroU32::new(rig.github.foreign_pull(branch.as_str())).unwrap(),
        ),
        branch: branch.clone(),
        opened_at: agent_core::state::Timestamp::now(rig.clock_of()).unwrap(),
    };
    let mut team = state.team_mut(&team_id).unwrap();
    team.advance_item(
        item,
        agent_core::state::ItemPhase::InReview {
            pr: pr.clone(),
            reviews: vec![agent_core::state::Review {
                reviewer: "inv-r1".parse().unwrap(),
                task: "task-20261207-000001-seed".parse().unwrap(),
                requested_at: pr.opened_at,
                outcome: agent_core::state::ReviewOutcome::Submitted {
                    verdict: agent_core::status::ReviewVerdict::RequestChanges,
                    at: pr.opened_at,
                },
            }],
        },
    )
    .unwrap();
    team.advance_item(item, agent_core::state::ItemPhase::Fixing { assignee, branch, pr })
        .unwrap();
    store.save(&state).await.unwrap();
    drop(store);
    let original = "Keep my fix plan.\n\n1. Fix\n[>] 1.1 Żółć\n";
    std::fs::write(rig.worktree(task).join(".agent/plan.md"), original).unwrap();
    assert_eq!(observe_seed_resume(&mut rig, task, 2).await.unwrap(), original);
}

#[tokio::test]
async fn first_item_after_an_unscoped_run_seeds_only_a_missing_plan() {
    use agent_core::log::LogEvent;
    use agent_runtime::history::Reader;

    for existing in [
        None,
        Some("Keep this first-item plan.\n\n1. Work\n[>] 1.1 Holder's stage\n"),
    ] {
        let mut rig = rig().await;
        rig.start().await;
        let (team, tasks) = rig.run(&["claude-1"], LIST, MergeMode::NoMerge, None).await;
        let task = &tasks[0];
        rig.status_is(task, TaskStatus::Failed).await;
        rig.stop().await.unwrap();

        // Restore the persisted state of a member whose earlier run had no assigned item.
        let store = super::rig::open_store(&rig).await;
        let mut value = serde_json::to_value(store.load().await.unwrap()).unwrap();
        let member = &mut value["teams"][0]["crew"]["member"];
        assert_eq!(member["task"], task.as_str());
        member["runs"][0]["rounds"] = serde_json::json!([]);
        member["plan"] = serde_json::to_value(PlanKeeping::new()).unwrap();
        let state: agent_core::state::State = serde_json::from_value(value).unwrap();
        let prior = state.find_task(task).unwrap().member;
        assert_eq!(prior.runs().len(), 1);
        assert_eq!(prior.runs()[0].rounds(), []);
        assert_eq!(prior.plan().unwrap().seeded_steps(), []);
        store.save(&state).await.unwrap();
        drop(store);

        let plan = rig.worktree(task).join(".agent/plan.md");
        match existing {
            Some(text) => std::fs::write(&plan, text).unwrap(),
            None => std::fs::remove_file(&plan).unwrap(),
        }
        let actual = observe_seed_resume(&mut rig, task, 2).await.unwrap();
        assert_eq!(actual, existing.unwrap_or(SEEDED));
        let state = rig.state();
        let steps = state.find_task(task).unwrap().member.plan().unwrap().seeded_steps();
        let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
        let seeded: Vec<_> = logs.iter().filter(|row| row.event() == LogEvent::PlanSeeded).collect();
        if existing.is_some() {
            assert_eq!(steps, []);
            assert_eq!(seeded.len(), 1);
        } else {
            assert_eq!(
                steps.iter().map(|step| step.title.as_str()).collect::<Vec<_>>(),
                vec!["Write żółć", "Write keys"]
            );
            assert_eq!(seeded.len(), 2);
            let row = seeded.last().unwrap();
            assert_eq!(row.team(), Some(&team));
            assert_eq!(row.task(), Some(task));
            assert_eq!(row.fields()["item"], "1.1");
            assert_eq!(row.fields()["steps"], 2);
        }
    }
}

#[tokio::test]
async fn next_split_part_keeps_the_items_plan_byte_for_byte() {
    let mut rig = rig().await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], LIST, MergeMode::NoMerge, None).await;
    let task = &tasks[0];
    rig.status_is(task, TaskStatus::Failed).await;
    rig.stop().await.unwrap();
    let store = super::rig::open_store(&rig).await;
    let mut value = serde_json::to_value(store.load().await.unwrap()).unwrap();
    let parts = ["First part", "Second part"]
        .into_iter()
        .map(|title| agent_core::state::split::PartDefinition {
            title: title.into(),
            delivers: "A document".into(),
            checks: "Review the document".into(),
            depends_on: vec![],
        })
        .collect();
    let split = agent_core::state::split::SplitPlan::new("1.1".parse().unwrap(), parts).unwrap();
    value["teams"][0]["splits"] = serde_json::to_value(vec![split]).unwrap();
    let rounds = value["teams"][0]["rounds"].as_array_mut().unwrap();
    assert_eq!(rounds.len(), 1);
    rounds[0]["part"] = serde_json::json!({"status":"working", "key":"a"});
    let mut next = rounds[0].clone();
    next["id"] = serde_json::json!("round-20261207-000002-seed");
    next["part"]["key"] = serde_json::json!("b");
    rounds[0]["state"] = serde_json::json!({"status":"closed", "at":rounds[0]["opened_at"], "how":"abandoned"});
    rounds.push(next);
    let state: agent_core::state::State = serde_json::from_value(value).unwrap();
    let found = state.find_task(task).unwrap();
    let before = found.team.scopes_of(found.member.runs()[0].rounds());
    let now = found.team.scopes_of(&["round-20261207-000002-seed".parse().unwrap()]);
    assert_eq!(before[0].item, now[0].item);
    assert_eq!(before[0].part.unwrap().to_string(), "a");
    assert_eq!(now[0].part.unwrap().to_string(), "b");
    store.save(&state).await.unwrap();
    drop(store);
    let original = "Keep the item's own plan.\n\n1. Work\n[>] 1.1 Finish part b\n";
    std::fs::write(rig.worktree(task).join(".agent/plan.md"), original).unwrap();
    assert_eq!(observe_seed_resume(&mut rig, task, 2).await.unwrap(), original);
}

#[tokio::test]
async fn seeded_first_and_second_item_prompts_extend_the_worker_stage() {
    let mut rig = rig().await;
    let list = format!(
        "{LIST}[ ] 1.2 Second item\n    Worker steps:\n    - W1 Second worker\n      Files: second.md\n      Check: exists second.md\n"
    );
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], &list, MergeMode::NoMerge, None).await;
    let task = &tasks[0];
    rig.status_is(task, TaskStatus::Failed).await;
    rig.stop().await.unwrap();
    let first = rig.prompt(task, 1).await;
    select_seed_item(&rig, task, "1.2").await.unwrap();
    observe_seed_resume(&mut rig, task, 2).await.unwrap();
    let second = rig.prompt(task, 2).await;
    // Check the later item first because it includes the new-item reset instructions.
    for (prompt, item) in [(second, "1.2"), (first, "1.1")] {
        assert!(!prompt.contains("Write `.agent/plan.md` anew"), "{prompt}");
        let notice = format!(
            "The harness seeded `.agent/plan.md` for item {item}. Keep stage `1. Worker steps` and its step IDs. Add your own stages after stage 1."
        );
        assert!(prompt.contains(&notice), "{prompt}");
    }
}

/// The worker-step records the owner keeps per task, keyed by step numbers that every item's plan reuses.
const WORKER_RECORDS: [&str; 4] = [
    "worker-steps.json",
    "worker-step-claims.json",
    "worker-step-notices.json",
    "worker-step-returns.json",
];

/// Leaves records of the previous plan's step 1.1 as a task of the live installation had them (#679).
fn write_worker_records(rig: &Rig, task: &agent_core::ids::TaskId) {
    let directory = rig.home.records_dir(task);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("worker-steps.json"),
        r#"{"steps":{"1.1":{"state":"handed_back","at":"2026-12-07T05:18:55Z","why":"no_worker"}}}"#,
    )
    .unwrap();
    std::fs::write(directory.join("worker-step-claims.json"), "[]").unwrap();
    std::fs::write(directory.join("worker-step-notices.json"), "{}").unwrap();
    std::fs::write(
        directory.join("worker-step-returns.json"),
        r#"{"notices":{"1.1":{"at":"2026-12-07T05:18:55Z","delivery":"sent","reason":"no worker was free for 30 minutes (last answer: unrated_result)","why":"no_worker"}}}"#,
    )
    .unwrap();
}

/// Names the worker-step records still present in the task's directory.
fn worker_records_left(rig: &Rig, task: &agent_core::ids::TaskId) -> Vec<&'static str> {
    let directory = rig.home.records_dir(task);
    WORKER_RECORDS
        .into_iter()
        .filter(|name| directory.join(name).exists())
        .collect()
}

/// Reads the refusal record that pins a plan text.
fn worker_refusals(rig: &Rig, task: &agent_core::ids::TaskId) -> agent_core::decide::worker_steps::RefusedSteps {
    let text = std::fs::read_to_string(rig.home.records_dir(task).join("worker-step-refusals.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn next_item_starts_without_the_previous_items_worker_step_records() {
    let mut rig = rig().await;
    let list = format!("{LIST}[ ] 1.2 Second item\n    No worker block.\n");
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], &list, MergeMode::NoMerge, None).await;
    let task = &tasks[0];
    rig.status_is(task, TaskStatus::Failed).await;
    rig.stop().await.unwrap();
    write_worker_records(&rig, task);
    select_seed_item(&rig, task, "1.2").await.unwrap();
    // Item 1.2 has no worker block, so the holder still sees the previous item's plan when its run starts.
    assert_eq!(observe_seed_resume(&mut rig, task, 2).await.unwrap(), SEEDED);
    assert_eq!(worker_records_left(&rig, task), Vec::<&str>::new());
    let refused = worker_refusals(&rig, task);
    assert_eq!(refused.plan, SEEDED);
    assert_eq!(
        refused.steps.iter().map(ToString::to_string).collect::<Vec<_>>(),
        vec!["1.1", "1.2"]
    );
}

#[tokio::test]
async fn returning_to_an_earlier_item_forgets_the_later_items_worker_step_records() {
    let mut rig = rig().await;
    let list = format!("{LIST}[ ] 1.2 Second item\n    No worker block.\n");
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], &list, MergeMode::NoMerge, None).await;
    let task = &tasks[0];
    rig.status_is(task, TaskStatus::Failed).await;
    rig.stop().await.unwrap();
    select_seed_item(&rig, task, "1.2").await.unwrap();
    observe_seed_resume(&mut rig, task, 2).await.unwrap();
    write_worker_records(&rig, task);
    select_seed_item(&rig, task, "1.1").await.unwrap();
    observe_seed_resume(&mut rig, task, 3).await.unwrap();
    assert_eq!(worker_records_left(&rig, task), Vec::<&str>::new());
}

#[tokio::test]
async fn another_run_of_the_same_item_keeps_its_worker_step_records() {
    let mut rig = rig().await;
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], LIST, MergeMode::NoMerge, None).await;
    let task = &tasks[0];
    rig.status_is(task, TaskStatus::Failed).await;
    rig.stop().await.unwrap();
    write_worker_records(&rig, task);
    observe_seed_resume(&mut rig, task, 2).await.unwrap();
    assert_eq!(worker_records_left(&rig, task), WORKER_RECORDS.to_vec());
    assert!(!rig.home.records_dir(task).join("worker-step-refusals.json").exists());
}

#[tokio::test]
async fn next_item_keeps_the_highest_request_of_the_previous_item_as_its_floor() {
    use agent_core::config::Program;
    use agent_runtime::agentbus::{AgentBus, Delegation};

    let mut rig = rig().await;
    let list = format!("{LIST}[ ] 1.2 Second item\n    No worker block.\n");
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], &list, MergeMode::NoMerge, None).await;
    let task = &tasks[0];
    rig.status_is(task, TaskStatus::Failed).await;
    rig.stop().await.unwrap();
    let bus = AgentBus::new(
        crate::daemon::owner::fixture::agentbus_binary()
            .to_str()
            .unwrap()
            .parse::<Program>()
            .unwrap(),
        rig.home.root().to_str().unwrap().parse().unwrap(),
    );
    let worktree = rig.worktree(task);
    let request = bus
        .delegate(&Delegation {
            team,
            requester: "claude-1".parse().unwrap(),
            task: task.clone(),
            repo: "example".parse().unwrap(),
            branch: "main".parse().unwrap(),
            worktree: worktree.to_str().unwrap().parse().unwrap(),
            dispatcher: "/bin/true".parse().unwrap(),
            request: "Look up the earlier item's facts".to_owned(),
            context: String::new(),
            step: None,
        })
        .await
        .unwrap();
    select_seed_item(&rig, task, "1.2").await.unwrap();
    observe_seed_resume(&mut rig, task, 2).await.unwrap();
    let text = std::fs::read_to_string(rig.home.records_dir(task).join("worker-step-floor.json")).unwrap();
    let floor: agent_core::decide::worker_steps::RequestFloor = serde_json::from_str(&text).unwrap();
    assert_eq!(floor.request.map(|id| id.0), Some(request.number()));
}
