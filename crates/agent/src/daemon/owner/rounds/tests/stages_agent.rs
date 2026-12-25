//! `[repo.stages]` agent checks (`kind = "agent"`): the owner asks a pool worker to judge the checklist at the stage
//! commit and records its verdict as a stage check, so the stage acts as it does for a command check.
//!
//! A worker that answers anything but `PASS` / `FAIL` — or whose run fails or times out — is given once more to a
//! worker of another provider; a second such answer is `failed` with exit code 2. With no pool worker the check fails
//! at once (exit code 2, `no pool worker is configured`). The worker's checkout is its own and is thrown away.

use std::fmt::Write as _;
use std::num::NonZeroU32;
use std::str::FromStr;

use agent_core::config::{AbsolutePath, Program, StageName};
use agent_core::ids::TaskId;
use agent_core::protocol::{AnswerInput, AnswerList, AnswerRequest, Client, Command, Reply};
use agent_core::questions::Verdict;
use agent_core::state::Acceptance;
use agent_core::state::{ItemPhase, MergeMode, StageCheckOutcome, StageCheckRecord};
use agent_runtime::agentbus::{AgentBus, DelegationStatus};
use agent_runtime::history::Reader;

use super::rig::{ONE, PATIENCE, Rig, investigator, normal};
use crate::client::Connection;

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

/// Waits until a worker has taken the stage-check request on the bus.
async fn wait_for_taken_stage_request(rig: &Rig) {
    let bus = bus(rig);
    tokio::time::timeout(PATIENCE, async {
        loop {
            let taken = bus
                .helper_list(true)
                .await
                .unwrap_or_default()
                .into_iter()
                .any(|entry| entry.request.starts_with("Stage check ") && entry.status == DelegationStatus::Running);
            if taken {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a stage-check request taken by a worker");
}

/// Writes the rules `stages` and, after them, `[workers]` with the lines `workers`; `file` is the checklist `text`.
fn write_stage_rules(rig: &Rig, stages: &str, workers: &str, file: &str, text: &str) {
    rig.write_rules(&format!("{stages}\n[workers]\n{workers}\n"));
    let dir = rig.home.rules_dir().join("example");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(file), text).unwrap();
}

/// The stage records of `task` as they are saved.
fn read_records(rig: &Rig, task: &TaskId) -> Vec<StageCheckRecord> {
    serde_json::from_slice(&std::fs::read(rig.home.stages_file(task)).unwrap()).unwrap()
}

/// Waits until `task` has an open question `number` and returns its text.
async fn wait_for_question(rig: &Rig, task: &TaskId, number: u32) -> String {
    let path = rig.home.questions_file(task, NonZeroU32::new(number).unwrap());
    rig.wait_for(&format!("question {number} of {task}"), || path.exists())
        .await;
    std::fs::read_to_string(&path).unwrap()
}

/// Answers question `number` of `task` with `text` through the socket, as `agent answer` does.
async fn answer(rig: &Rig, task: &TaskId, number: u32, text: &str) {
    let answers = AnswerList::try_from(vec![AnswerInput {
        question: NonZeroU32::MIN,
        verdict: Verdict::from_text(text).unwrap().unwrap(),
    }])
    .unwrap();
    let reply = Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Answer(AnswerRequest {
                task: task.clone(),
                number: NonZeroU32::new(number).unwrap(),
                answers,
            }),
        )
        .await
        .unwrap();
    assert!(matches!(reply, Reply::Applied { .. }), "{reply:?}");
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

/// An agent check in `after_pr_published` is judged by a real pool worker right after the pull request is opened and its
/// `PASS` lets the merge proceed, as it does in `before_pr_merged`.
#[tokio::test]
async fn an_agent_check_after_the_publish_records_passed() {
    let mut rig = agent_rig("work").await;
    add_workers(&rig, &[claude_worker("w-claude", "done:PASS\\nAll points hold.")]);
    write_agent_check(
        &rig,
        StageName::AfterPrPublished,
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

    assert_eq!(records[0].stage, StageName::AfterPrPublished, "{records:?}");
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed, "{records:?}");
    assert_eq!(records[0].exit_code, Some(0));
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

/// An agent check in `after_pr_merged` records its worker's `PASS` after the merge: the request and the worker's
/// checkout are built from the stage's repository, not from the lead's worktree, which is gone by then.
#[tokio::test]
async fn an_agent_check_after_the_merge_records_passed() {
    let mut rig = agent_rig("work").await;
    add_workers(&rig, &[claude_worker("w-claude", "done:PASS\\nAll points hold.")]);
    write_agent_check(
        &rig,
        StageName::AfterPrMerged,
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

    assert_eq!(records[0].stage, StageName::AfterPrMerged, "{records:?}");
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed, "{records:?}");
    assert_eq!(records[0].exit_code, Some(0));
    assert!(report.contains("All points hold."), "{report}");
}

/// An agent check in `before_task_closes` is judged by a real pool worker after the merge, when every round is
/// closed: the outside-round admission exempts it, and its `PASS` lets the team be accepted.
#[tokio::test]
async fn an_agent_check_before_task_closes_records_passed() {
    let mut rig = agent_rig("work").await;
    add_workers(&rig, &[claude_worker("w-claude", "done:PASS\\nAll points hold.")]);
    write_agent_check(
        &rig,
        StageName::BeforeTaskCloses,
        "judge",
        "cl.md",
        "does the changelog read?\n",
    );
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    rig.state_where("the team to be accepted by its closing checks", |state| {
        state
            .team(&team)
            .and_then(|found| found.acceptance())
            .is_some_and(|acceptance| matches!(acceptance, Acceptance::Accepted { .. }))
    })
    .await;
    let records = stage_records(&rig, &lead, 1).await;
    let report = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    rig.stop().await.unwrap();

    assert_eq!(records[0].stage, StageName::BeforeTaskCloses, "{records:?}");
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed, "{records:?}");
    assert_eq!(records[0].exit_code, Some(0));
    assert!(report.contains("All points hold."), "{report}");
}

/// The worker checks out the stage commit, not the requester worktree's HEAD: while the reviewers hold the approved
/// pull request, the lead worktree gets an extra local commit that is not on the pull request, so the stage commit and
/// the requester HEAD differ.
#[tokio::test]
async fn the_worker_checkout_is_at_the_stage_commit() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "hold-done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "hold-done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        true,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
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

    let worktree = rig.worktree(&lead);
    rig.wait_for("the reviewers to start before the lead's worktree moves", || {
        std::fs::read_dir(rig.home.worktrees_dir().join("example")).is_ok_and(|entries| {
            entries.flatten().any(|entry| {
                let path = entry.path();
                path != worktree && path.join(".fake-runs").exists()
            })
        })
    })
    .await;
    std::fs::write(worktree.join("local-only.txt"), "not on the pull request\n").unwrap();
    super::rig::git(&worktree, &["add", "local-only.txt"]);
    super::rig::git(&worktree, &["commit", "-m", "Local commit after the gate"]);
    let requester_head = super::rig::git(&worktree, &["rev-parse", "HEAD"]);
    std::fs::write(rig.home.root().join("fake-continue"), "").unwrap();

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let head = std::fs::read_to_string(rig.home.root().join("worker-head-w-claude.txt")).unwrap();
    rig.stop().await.unwrap();

    assert_eq!(records[0].stage, StageName::BeforePrMerged, "{records:?}");
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed, "{records:?}");
    assert_ne!(records[0].commit.as_str(), requester_head, "{records:?}");
    assert_eq!(
        head.trim(),
        records[0].commit.as_str(),
        "the worker checks out the stage commit, not the requester's HEAD"
    );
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

/// A worker whose run ends without a verdict — `STATUS: FAILED` — is `StageRunEnding::Failed`: it goes once more to a
/// worker of another provider, whose `PASS` is the record.
#[tokio::test]
async fn a_worker_that_fails_is_given_to_another_provider() {
    let mut rig = agent_rig("work").await;
    add_workers(
        &rig,
        &[
            claude_worker("w-claude", "fail"),
            opencode_worker(
                "w-or",
                "openrouter/qwen",
                "opencode-done:PASS\\nThe second worker passed.",
            ),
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
    assert!(report.contains("The second worker passed."), "{report}");
}

/// A worker that ends without a `STATUS` line at all is `StageRunEnding::Failed` too: it is given once more to a worker
/// of another provider, not returned to the pool or delivered to the lead as an ordinary result.
#[tokio::test]
async fn a_worker_without_a_status_is_given_to_another_provider() {
    let mut rig = agent_rig("work").await;
    add_workers(
        &rig,
        &[
            claude_worker("w-claude", "nostatus"),
            opencode_worker("w-or", "openrouter/qwen", "opencode-done:PASS\\nAfter no status."),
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
    assert!(report.contains("After no status."), "{report}");
}

/// A worker that runs past `[workers] seconds` is stopped and its run is `StageRunEnding::TimedOut`: it goes once more
/// to a worker of another provider, whose `PASS` is the record.
#[tokio::test]
async fn a_worker_that_runs_out_of_time_is_given_to_another_provider() {
    let mut rig = agent_rig("work").await;
    add_workers(
        &rig,
        &[
            claude_worker("w-claude", "hold"),
            opencode_worker("w-or", "openrouter/qwen", "opencode-done:PASS\\nAfter the timeout."),
        ],
    );
    write_stage_rules(
        &rig,
        "[repo.stages]\nbefore_pr_merged = [{ name = \"judge\", kind = \"agent\", checklist = \"cl.md\" }]\n",
        "seconds = 86400",
        "cl.md",
        "does the changelog read?\n",
    );
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    // The rig's clock ticks on every reading, so a short limit can stop the second worker before it starts under
    // load. The first worker is held until it is running, then the clock is pushed past the day-long limit; the
    // second worker keeps that limit, which it cannot reach.
    wait_for_taken_stage_request(&rig).await;
    rig.advance_history_days(1);

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let report = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    rig.stop().await.unwrap();

    assert_eq!(records[0].outcome, StageCheckOutcome::Passed, "{records:?}");
    assert_eq!(records[0].exit_code, Some(0));
    assert!(report.contains("After the timeout."), "{report}");
}

/// A stage-check request no worker takes within `[workers] wait_seconds` is recorded `failed` with exit code 2, naming
/// the wait: the `stage_agent_wait_expired` path. The one worker holds the first check, so the second waits.
#[tokio::test]
async fn a_stage_check_nobody_takes_is_failed_after_wait_seconds() {
    let mut rig = agent_rig("work,sleep").await;
    add_workers(&rig, &[claude_worker("w-claude", "hold")]);
    write_stage_rules(
        &rig,
        "[repo.stages]\nbefore_pr_merged = [\n  { name = \"first\", kind = \"agent\", checklist = \"cl.md\" },\n  \
         { name = \"second\", kind = \"agent\", checklist = \"cl.md\" },\n]\n",
        "wait_seconds = 1",
        "cl.md",
        "does the changelog read?\n",
    );
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    let records = stage_records(&rig, &lead, 1).await;
    let report = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    rig.stop().await.unwrap();

    assert_eq!(records[0].outcome, StageCheckOutcome::Failed, "{records:?}");
    assert_eq!(records[0].exit_code, Some(2));
    assert!(report.contains("wait_seconds"), "{report}");
}

/// A request nobody takes within `[workers] wait_seconds` is retried once with another provider when one is configured:
/// both workers hold their checks, so the third check waits out the limit twice and its report names both attempts.
#[tokio::test]
async fn a_stage_check_nobody_takes_goes_to_another_provider_once() {
    let mut rig = agent_rig("work").await;
    add_workers(
        &rig,
        &[
            claude_worker("w-claude", "hold-done:PASS\\nFirst held."),
            opencode_worker("w-or", "openrouter/qwen", "opencode-hold"),
        ],
    );
    write_stage_rules(
        &rig,
        "[repo.stages]\nbefore_pr_merged = [\n  { name = \"first\", kind = \"agent\", checklist = \"cl.md\" },\n  \
         { name = \"second\", kind = \"agent\", checklist = \"cl.md\" },\n  \
         { name = \"third\", kind = \"agent\", checklist = \"cl.md\" },\n]\n",
        "wait_seconds = 1",
        "cl.md",
        "does the changelog read?\n",
    );
    rig.start().await;
    let (_, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    let records = stage_records(&rig, &lead, 1).await;
    let report = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    rig.stop().await.unwrap();

    assert_eq!(records[0].check.as_str(), "third", "{records:?}");
    assert_eq!(records[0].outcome, StageCheckOutcome::Failed, "{records:?}");
    assert_eq!(records[0].exit_code, Some(2));
    assert!(report.contains("--- second attempt ---"), "{report}");
    assert!(
        report.contains("no pool worker took the request within [workers] wait_seconds"),
        "{report}"
    );
}

/// Answering `a` to a failed `before_task_closes` acceptance asks its failed agent check again at the same commit, as
/// it does a command check: `RunAgain::Failed` must rerun the worker, not settle from the stale `Failed` record. The
/// second worker run passes because the home's first `fail-first` run is over.
#[tokio::test]
async fn answering_a_asks_a_failed_agent_check_again_at_the_same_commit() {
    let mut rig = agent_rig("work,sleep").await;
    add_workers(
        &rig,
        &[claude_worker("w-claude", "fail-first:PASS\\nThe retry passes.")],
    );
    write_stage_rules(
        &rig,
        "[repo.stages]\nretry_minutes = 1\nbefore_task_closes = [{ name = \"judge\", kind = \"agent\", checklist = \"cl.md\" }]\n",
        "",
        "cl.md",
        "does the changelog read?\n",
    );
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;
    let lead = tasks[0].clone();

    wait_for_question(&rig, &lead, 1).await;
    let base_tip = rig.remote_tip("main");
    let failed = read_records(&rig, &lead);
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0].outcome, StageCheckOutcome::Failed, "{failed:?}");
    assert_eq!(failed[0].commit.as_str(), base_tip);

    answer(&rig, &lead, 1, "a").await;
    rig.state_where("the team to be accepted by its checks after the retry", |state| {
        state
            .team(&team)
            .and_then(|found| found.acceptance())
            .is_some_and(|acceptance| matches!(acceptance, Acceptance::Accepted { .. }))
    })
    .await;
    let records = read_records(&rig, &lead);
    rig.stop().await.unwrap();

    let at_tip: Vec<&StageCheckRecord> = records
        .iter()
        .filter(|record| record.commit.as_str() == base_tip && record.check.as_str() == "judge")
        .collect();
    assert_eq!(
        at_tip.len(),
        1,
        "the retry replaces the record at the commit: {records:?}"
    );
    assert_eq!(at_tip[0].outcome, StageCheckOutcome::Passed, "{records:?}");
}

/// A pool worker with no known CLI is not used to pick the retry after `[workers] wait_seconds`: the helper returns
/// `None` (and logs the unknown worker) instead of making up a CLI.
#[tokio::test]
async fn a_wait_expired_retry_skips_a_worker_without_a_known_cli() {
    let daemon = crate::daemon::owner::fixture::Daemon::new(&crate::daemon::owner::fixture::pair_state(), None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let unknown: agent_core::ids::AgentName = "ghost".parse().unwrap();
    let request = agent_runtime::agentbus::RequestId::new(std::num::NonZeroU64::new(1).unwrap());
    let chosen = owner.wait_expired_retry_cli(
        &crate::fixtures::team_id(0),
        &crate::fixtures::task(1),
        request,
        &unknown,
    );
    assert_eq!(chosen, None);
}

/// A restart drops the unanswered request of the earlier daemon: the pending it left names no request the new daemon
/// asked, so `drop_stage_orphan` closes it without a record and the new worker's `PASS` is recorded instead.
#[tokio::test]
async fn an_answer_of_an_earlier_daemon_is_dropped_without_a_record() {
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

    // The worker holds its answer: the request and its pending are there, unanswered, when the daemon is stopped.
    wait_for_stage_request(&rig).await;
    rig.stop().await.unwrap();
    std::fs::write(rig.home.root().join("fake-continue"), "").unwrap();
    rig.start().await;

    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;
    let records = stage_records(&rig, &lead, 1).await;
    let dropped = Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .iter()
        .any(|row| row.message() == "an answer for an agent stage check of an earlier daemon is ignored");
    rig.stop().await.unwrap();

    assert_eq!(records[0].outcome, StageCheckOutcome::Passed, "{records:?}");
    assert!(dropped, "the earlier daemon's answer must be dropped without a record");
}
