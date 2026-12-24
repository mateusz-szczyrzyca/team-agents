//! `[repo.stages]` agent checks (`kind = "agent"`): the owner asks a pool worker to judge the checklist at the stage
//! commit and records its verdict as a stage check, so the stage acts as it does for a command check.
//!
//! A worker that answers anything but `PASS` / `FAIL` — or whose run fails or times out — is given once more to a
//! worker of another provider; a second such answer is `failed` with exit code 2. With no pool worker the check fails
//! at once (exit code 2, `no pool worker is configured`). The worker's checkout is its own and is thrown away.

use std::fmt::Write as _;
use std::str::FromStr;

use agent_core::config::{AbsolutePath, Program, StageName};
use agent_core::ids::TaskId;
use agent_core::state::{ItemPhase, MergeMode, StageCheckOutcome, StageCheckRecord};
use agent_runtime::agentbus::AgentBus;

use super::rig::{ONE, PATIENCE, Rig, investigator, normal};

/// A pool worker of the configuration: its name, its CLI, its model and the actions of its stand-in.
struct Worker {
    /// The agent's name.
    name: &'static str,
    /// Its CLI, which decides how its output is read.
    cli: &'static str,
    /// Its model, `None` for the CLI's default.
    model: Option<&'static str>,
    /// The actions of its stand-in runs, comma separated.
    scenario: &'static str,
}

/// A worker that runs the `claude` stand-in.
fn claude_worker(name: &'static str, scenario: &'static str) -> Worker {
    Worker {
        name,
        cli: "claude",
        model: None,
        scenario,
    }
}

/// A worker of another provider, whose stand-in answers with `OpenCode`'s records.
fn opencode_worker(name: &'static str, model: &'static str, scenario: &'static str) -> Worker {
    Worker {
        name,
        cli: "opencode",
        model: Some(model),
        scenario,
    }
}

/// Adds `workers` to the rig's configuration under `[agents.*]` and `[tiers] workers`.
fn add_workers(rig: &Rig, workers: &[Worker]) {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/team-cli.sh");
    let bus = super::super::fixture::agentbus_binary();
    let mut text = std::fs::read_to_string(rig.home.config_file()).unwrap();
    let mut names = Vec::new();
    for worker in workers {
        let args = format!(
            "\"--scenario\", \"{}\", \"--as\", \"{}\", \"--home\", \"{}\", \"--bus-bin\", \"{}\", \"--bus-dir\", \"{}/bus\"",
            // A backslash of a scenario is the script's, not an escape of the TOML file.
            worker.scenario.replace('\\', "\\\\"),
            worker.name,
            rig.home.root().display(),
            bus.display(),
            rig.home.root().display()
        );
        let model = worker
            .model
            .map_or(String::new(), |model| format!("model = \"{model}\"\n"));
        writeln!(
            text,
            "[agents.{}]\ncli = \"{}\"\n{model}args = [{args}]",
            worker.name, worker.cli
        )
        .unwrap();
        names.push(format!("\"{}\"", worker.name));
    }
    text = text.replace("[tiers]\n", &format!("[tiers]\nworkers = [{}]\n", names.join(", ")));
    if workers.iter().any(|worker| worker.cli == "opencode") {
        text = text.replace(
            "[binaries]\n",
            &format!("[binaries]\nopencode = \"{}\"\n", script.display()),
        );
    }
    std::fs::write(rig.home.config_file(), text).unwrap();
}

/// Writes the rules file with one agent check `name` of `stage`, and the checklist `file` with `text` beside it.
fn write_agent_check(rig: &Rig, stage: StageName, name: &str, file: &str, text: &str) {
    rig.write_rules(&format!(
        "[repo.stages]\n{} = [{{ name = {name:?}, kind = \"agent\", checklist = {file:?} }}]\n",
        stage.as_str()
    ));
    let dir = rig.home.rules_dir().join("example");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(file), text).unwrap();
}

/// The rig of a round whose lead finishes one item and whose two reviewers approve it, with the bus the pool needs.
async fn agent_rig(lead_scenario: &'static str) -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", lead_scenario),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        true,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig
}

/// The `sha` of every request that asked GitHub to merge a pull request, in the order they came.
fn merged_shas(rig: &Rig) -> Vec<String> {
    rig.github
        .requests()
        .iter()
        .filter(|request| request.method == "PUT" && request.target.ends_with("/merge"))
        .map(|request| {
            let body: serde_json::Value = serde_json::from_str(&request.body).unwrap();
            body["sha"].as_str().unwrap().to_owned()
        })
        .collect()
}

/// Waits until `task` has at least `count` saved stage records and returns them.
async fn stage_records(rig: &Rig, task: &TaskId, count: usize) -> Vec<StageCheckRecord> {
    rig.wait_for(&format!("{count} stage record(s) of {task}"), || {
        std::fs::read(rig.home.stages_file(task))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<StageCheckRecord>>(&bytes).ok())
            .is_some_and(|records| records.len() >= count)
    })
    .await;
    serde_json::from_slice(&std::fs::read(rig.home.stages_file(task)).unwrap()).unwrap()
}

/// The bus of the rig's home, as the daemon runs it.
fn bus(rig: &Rig) -> AgentBus {
    AgentBus::new(
        Program::from_str(super::super::fixture::agentbus_binary().to_str().unwrap()).unwrap(),
        AbsolutePath::from_str(rig.home.root().to_str().unwrap()).unwrap(),
    )
}

/// Waits until the bus holds a stage-check request, as the owner made it.
async fn wait_for_stage_request(rig: &Rig) {
    let bus = bus(rig);
    tokio::time::timeout(PATIENCE, async {
        loop {
            let held = bus
                .helper_list(true)
                .await
                .unwrap_or_default()
                .into_iter()
                .any(|entry| entry.request.starts_with("Stage check "));
            if held {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a stage-check request on the bus");
}

/// A `PASS` answer records `passed` (exit code 0), the report reaches `stage-<n>.log`, and the pull request merges.
#[tokio::test]
async fn an_agent_check_that_passes_records_passed_and_merges() {
    let mut rig = agent_rig("work").await;
    add_workers(&rig, &[claude_worker("w-claude", "done:PASS\\nAll points hold.")]);
    write_agent_check(
        &rig,
        StageName::BeforePrMerged,
        "judge",
        "cl.md",
        "does the changelog read?\n",
    );
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let merged = merged_shas(&rig);
    let report = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    rig.stop().await.unwrap();

    assert_eq!(records[0].outcome, StageCheckOutcome::Passed, "{records:?}");
    assert_eq!(records[0].exit_code, Some(0));
    assert_eq!(merged.len(), 1, "{merged:?}");
    assert!(report.contains("All points hold."), "{report}");
}

/// A `FAIL` answer records `failed` (exit code 1), the merge stops, and the lead gets the reason in a fix pass.
#[tokio::test]
async fn an_agent_check_that_fails_sends_a_fix_pass_with_its_reason() {
    let mut rig = agent_rig("work,sleep").await;
    add_workers(
        &rig,
        &[claude_worker(
            "w-claude",
            "done:FAIL: missing changelog entry\\nPoint 1 failed.",
        )],
    );
    write_agent_check(
        &rig,
        StageName::BeforePrMerged,
        "judge",
        "cl.md",
        "does the changelog read?\n",
    );
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "fixing", |phase| matches!(phase, ItemPhase::Fixing { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let prompt = rig.prompt(&lead, 2).await;
    let merged = rig.github.pulls()[0].merged;
    let report = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    rig.stop().await.unwrap();

    assert_eq!(records[0].outcome, StageCheckOutcome::Failed, "{records:?}");
    assert_eq!(records[0].exit_code, Some(1));
    assert!(!merged, "a failed agent check must not merge");
    assert!(report.contains("missing changelog entry"), "{report}");
    assert!(prompt.contains("missing changelog entry"), "{prompt}");
}

/// An unclear answer is given once more to a worker of another provider, whose `PASS` is the recorded verdict.
#[tokio::test]
async fn an_unclear_answer_goes_to_another_provider_once() {
    let mut rig = agent_rig("work").await;
    add_workers(
        &rig,
        &[
            claude_worker("w-claude", "done:looks fine to me"),
            opencode_worker("w-or", "openrouter/qwen", "opencode-done:PASS\\nVerified."),
        ],
    );
    write_agent_check(
        &rig,
        StageName::BeforePrMerged,
        "judge",
        "cl.md",
        "does the changelog read?\n",
    );
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let report = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    rig.stop().await.unwrap();

    assert_eq!(records[0].outcome, StageCheckOutcome::Passed, "{records:?}");
    assert_eq!(records[0].exit_code, Some(0));
    assert!(report.contains("Verified."), "{report}");
}

/// Two unclear answers record `failed` with exit code 2, and `stage-<n>.log` holds both reports.
#[tokio::test]
async fn two_unclear_answers_record_failed_with_exit_code_2() {
    let mut rig = agent_rig("work,sleep").await;
    add_workers(
        &rig,
        &[
            claude_worker("w-claude", "done:first unclear answer"),
            opencode_worker("w-or", "openrouter/qwen", "opencode-done:second unclear answer"),
        ],
    );
    write_agent_check(
        &rig,
        StageName::BeforePrMerged,
        "judge",
        "cl.md",
        "does the changelog read?\n",
    );
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "fixing", |phase| matches!(phase, ItemPhase::Fixing { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let merged = rig.github.pulls()[0].merged;
    let report = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    rig.stop().await.unwrap();

    assert_eq!(records[0].outcome, StageCheckOutcome::Failed, "{records:?}");
    assert_eq!(records[0].exit_code, Some(2));
    assert!(!merged, "two unclear answers must not merge");
    assert!(report.contains("first unclear answer"), "{report}");
    assert!(report.contains("second unclear answer"), "{report}");
}

/// The worker checks out the stage commit: the commit it judges is the one the record names.
#[tokio::test]
async fn the_worker_checkout_is_at_the_stage_commit() {
    let mut rig = agent_rig("work").await;
    add_workers(&rig, &[claude_worker("w-claude", "record-head-done:PASS\\nChecked.")]);
    write_agent_check(
        &rig,
        StageName::BeforePrMerged,
        "judge",
        "cl.md",
        "does the changelog read?\n",
    );
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let merged = merged_shas(&rig);
    let head = std::fs::read_to_string(rig.home.root().join("worker-head-w-claude.txt")).unwrap();
    rig.stop().await.unwrap();

    assert_eq!(records[0].commit.as_str(), merged[0], "{records:?}");
    assert_eq!(head.trim(), merged[0], "the worker checks out the stage commit");
}

/// With no pool worker the check fails at once: `failed`, exit code 2, `no pool worker is configured`.
#[tokio::test]
async fn an_agent_check_without_workers_fails_at_once() {
    let mut rig = agent_rig("work,sleep").await;
    write_agent_check(
        &rig,
        StageName::BeforePrMerged,
        "judge",
        "cl.md",
        "does the changelog read?\n",
    );
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "fixing", |phase| matches!(phase, ItemPhase::Fixing { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let report = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    rig.stop().await.unwrap();

    assert_eq!(records[0].outcome, StageCheckOutcome::Failed, "{records:?}");
    assert_eq!(records[0].exit_code, Some(2));
    assert!(report.contains("no pool worker is configured"), "{report}");
}

/// A restart asks a missing agent check again and records the answer of the new worker.
#[tokio::test]
async fn a_restart_asks_a_missing_agent_check_again() {
    let mut rig = agent_rig("work").await;
    add_workers(&rig, &[claude_worker("w-claude", "hold-done:PASS\\nAfter restart.")]);
    write_agent_check(
        &rig,
        StageName::BeforePrMerged,
        "judge",
        "cl.md",
        "does the changelog read?\n",
    );
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    // The worker holds its answer: the request is on the bus, unanswered, when the daemon is stopped.
    wait_for_stage_request(&rig).await;
    rig.stop().await.unwrap();
    std::fs::write(rig.home.root().join("fake-continue"), "").unwrap();
    rig.start().await;

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    rig.stop().await.unwrap();

    assert_eq!(records[0].outcome, StageCheckOutcome::Passed, "{records:?}");
    assert_eq!(records[0].exit_code, Some(0));
}

/// A repository without an agent check runs its stages as before: the command check decides, no pool worker is asked.
#[tokio::test]
async fn a_repository_without_agent_checks_runs_its_stages_as_before() {
    let mut rig = agent_rig("work").await;
    add_workers(&rig, &[claude_worker("w-claude", "done:PASS\\nNot asked.")]);
    rig.write_rules("[repo.stages]\nbefore_pr_merged = [{ name = \"check\", run = [\"sh\", \"-c\", \"exit 0\"] }]\n");
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let merged = merged_shas(&rig);
    rig.stop().await.unwrap();

    assert_eq!(records[0].outcome, StageCheckOutcome::Passed, "{records:?}");
    assert_eq!(records[0].exit_code, Some(0));
    assert_eq!(merged.len(), 1, "{merged:?}");
}
