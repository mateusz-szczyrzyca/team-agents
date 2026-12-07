//! A per-item coordinator that holds no item skips plan step checks at the end of its run; when its branch has commits
//! ahead of the base, the daemon tells it on the bus and logs the event.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use agent_core::log::{LogEntry, LogEvent};

use super::rig::{ONE, Rig, investigator, normal};

/// A reviewer that approves every pull request.
const APPROVING: &str = "done:VERDICT: APPROVE\\nSUMMARY: fine";

/// Returns the bus messages sent by `agentbus` to `recipient`, oldest first.
fn bus_messages_to(rig: &Rig, recipient: &str) -> Vec<String> {
    let text = std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl")).unwrap_or_default();
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|message| message["from"] == "agentbus" && message["to"] == recipient)
        .map(|message| message["text"].as_str().unwrap().to_owned())
        .collect()
}

/// Returns the daemon log entries of `event`, oldest first.
fn log_entries(rig: &Rig, event: LogEvent) -> Vec<LogEntry> {
    agent_runtime::history::Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event() == event)
        .collect()
}

// Rule: a per-item coordinator that holds no item skips plan step checks; when its branch has commits ahead of the
// base, the daemon posts a bus message and logs coordinator_work_unpublished.
/// Runs the commits-ahead scenario, checks it, and records the event in `observed` for the log-coverage tests.
pub(super) async fn record_coordinator_work_unpublished(observed: &mut BTreeSet<LogEvent>) {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "script:coord-commit"),
            normal("claude-1", "sleep"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    writeln!(config, "publication = \"per-item\"").unwrap();
    std::fs::write(rig.home.config_file(), config).unwrap();
    let scripts_dir = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts_dir).unwrap();
    std::fs::write(
        scripts_dir.join("coord-commit.sh"),
        "set -eu\n\
         mkdir -p .agent\n\
         printf 'Do one.\\n\\n1. Work\\n[x] 1.1 Write it\\n    Check: run the gate\\n' > .agent/plan.md\n\
         echo coord > coord.txt\n\
         git add coord.txt\n\
         export GIT_AUTHOR_NAME=Fake GIT_AUTHOR_EMAIL=fake@example.com GIT_COMMITTER_NAME=Fake GIT_COMMITTER_EMAIL=fake@example.com\n\
         git -c commit.gpgsign=false commit -q -m 'Coordinator work'\n",
    )
    .unwrap();
    rig.start().await;

    let (team, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            ONE,
            agent_core::state::MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;

    // Wait for the coordinator's run to end (it does script:coord-commit which ends DONE).
    let state = rig
        .state_where("the coordinator's first run to end", |state| {
            state
                .find_task(&tasks[0])
                .is_some_and(|found| found.member.runs().len() == 1 && found.member.current_run().is_none())
        })
        .await;

    let coordinator = state.find_task(&tasks[0]).unwrap();
    rig.stop().await.unwrap();
    // The bus and the history are read after the daemon has stopped: its writes are not all visible before that.
    let bus_for_lead = bus_messages_to(&rig, "inv-lead");
    let logs = log_entries(&rig, LogEvent::CoordinatorWorkUnpublished);

    // The coordinator has no plan send-back: plan checks were skipped.
    let keeping = coordinator.member.plan();
    assert!(
        keeping.is_none_or(|p| p.sent_back() == 0),
        "the coordinator must not be sent back for plan checks: {keeping:?}"
    );
    // No new run was started: exactly one run.
    assert_eq!(
        coordinator.member.runs().len(),
        1,
        "the coordinator must not get a new run from plan step checks"
    );
    // No running plan check was left behind.
    assert!(
        coordinator.member.plan_running_check().is_none(),
        "the coordinator must not have a running plan check"
    );
    // One bus message tells the coordinator of its unpublished work.
    let unpublished_messages: Vec<_> = bus_for_lead
        .iter()
        .filter(|text| text.contains("commit") && text.contains("reach no pull request"))
        .collect();
    assert_eq!(
        unpublished_messages.len(),
        1,
        "expected 1 CoordinatorWorkUnpublished bus message, saw {bus_for_lead:#?}"
    );
    // One log row records the event.
    assert_eq!(
        logs.len(),
        1,
        "expected 1 coordinator_work_unpublished log row, saw {logs:#?}"
    );
    let log_entry = &logs[0];
    assert_eq!(log_entry.level(), agent_core::log::LogLevel::Warn);
    assert_eq!(log_entry.team(), Some(&team));
    assert_eq!(log_entry.task(), Some(&tasks[0]));
    assert!(
        log_entry.fields().get("ahead").is_some_and(|v| v.as_str() == Some("1")),
        "ahead field must be 1: {:#?}",
        log_entry.fields()
    );
    observed.insert(LogEvent::CoordinatorWorkUnpublished);
}

#[tokio::test]
async fn coordinator_without_item_and_commits_ahead_is_told_of_unpublished_work() {
    record_coordinator_work_unpublished(&mut BTreeSet::new()).await;
}

// Rule: a per-item coordinator without an item whose branch has no commits ahead of the base gets no bus message
// and no log record.
#[tokio::test]
async fn coordinator_without_item_and_no_commits_ahead_gets_no_message() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "plan-done:coord-plan"),
            normal("claude-1", "sleep"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    writeln!(config, "publication = \"per-item\"").unwrap();
    std::fs::write(rig.home.config_file(), config).unwrap();
    let plans_dir = rig.home.root().join("fake-plans");
    std::fs::create_dir_all(&plans_dir).unwrap();
    std::fs::write(
        plans_dir.join("coord-plan.md"),
        "Do one.\n\n1. Work\n[x] 1.1 Write it\n    Check: run the gate\n",
    )
    .unwrap();
    rig.start().await;

    let (team, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            ONE,
            agent_core::state::MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;

    // Wait for the coordinator's run to end (plan-done ends DONE).
    let state = rig
        .state_where("the coordinator's first run to end", |state| {
            state
                .find_task(&tasks[0])
                .is_some_and(|found| found.member.runs().len() == 1 && found.member.current_run().is_none())
        })
        .await;

    let coordinator = state.find_task(&tasks[0]).unwrap();
    rig.stop().await.unwrap();
    // The bus and the history are read after the daemon has stopped: its writes are not all visible before that.
    let bus_for_lead = bus_messages_to(&rig, "inv-lead");
    let logs = log_entries(&rig, LogEvent::CoordinatorWorkUnpublished);

    // The coordinator has no plan send-back: plan checks were skipped.
    let keeping = coordinator.member.plan();
    assert!(
        keeping.is_none_or(|p| p.sent_back() == 0),
        "the coordinator must not be sent back for plan checks: {keeping:?}"
    );
    // No running plan check.
    assert!(coordinator.member.plan_running_check().is_none());
    // No bus message tells of unpublished work.
    let unpublished_messages: Vec<_> = bus_for_lead
        .iter()
        .filter(|text| text.contains("reach no pull request"))
        .collect();
    assert!(
        unpublished_messages.is_empty(),
        "expected no CoordinatorWorkUnpublished message, saw {bus_for_lead:#?}"
    );
    // No log row.
    assert!(
        logs.is_empty(),
        "expected no coordinator_work_unpublished log row, saw {logs:#?}"
    );

    // The team is used implicitly through the state lookups above.
    let _ = &team;
}

// Rule: a per-item coordinator that holds an item has its plan steps judged normally.
#[tokio::test]
async fn coordinator_with_item_has_plan_steps_judged_normally() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "script:coord-commit"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    // A per-item team: the solo coordinator holds the item, so its plan steps are judged as before.
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    writeln!(config, "publication = \"per-item\"").unwrap();
    std::fs::write(rig.home.config_file(), config).unwrap();
    let scripts_dir = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts_dir).unwrap();
    std::fs::write(
        scripts_dir.join("coord-commit.sh"),
        "set -eu\n\
         mkdir -p .agent\n\
         printf 'Do one.\\n\\n1. Work\\n[x] 1.1 Write it\\n    Check: run the gate\\n' > .agent/plan.md\n\
         echo coord > coord.txt\n\
         git add coord.txt\n\
         export GIT_AUTHOR_NAME=Fake GIT_AUTHOR_EMAIL=fake@example.com GIT_COMMITTER_NAME=Fake GIT_COMMITTER_EMAIL=fake@example.com\n\
         git -c commit.gpgsign=false commit -q -m 'Coordinator work'\n",
    )
    .unwrap();
    rig.start().await;

    let (_team, tasks) = rig
        .run(
            &["claude-1"],
            ONE,
            agent_core::state::MergeMode::NoMerge,
            Some("claude-1"),
        )
        .await;

    // Wait for the run to end and for the item to progress.
    let state = rig
        .state_where("the member's item is in progress and the run ended", |state| {
            state
                .find_task(&tasks[0])
                .is_some_and(|found| !found.member.runs().is_empty() && found.member.current_run().is_none())
        })
        .await;

    let member = state.find_task(&tasks[0]).unwrap();
    let logs = log_entries(&rig, LogEvent::CoordinatorWorkUnpublished);
    rig.stop().await.unwrap();

    // A solo coordinator that holds an item must NOT get the early return: plan steps are judged.
    // The plan was kept and steps were judged (the gate check pass/fail was assessed).
    let keeping = member.member.plan();
    assert!(
        keeping.is_some(),
        "a member with an item must have plan keeping: {keeping:?}"
    );
    // No coordinator-work-unpublished log: this is not an itemless coordinator.
    assert!(
        logs.is_empty(),
        "expected no coordinator_work_unpublished log row for a coordinator with an item"
    );
}

/// The first run of a coordinator: a plan whose one step checks `false`, a command that fails in its worktree, and
/// one commit on its branch.
const FAILING_PLAN_COMMIT: &str = "set -eu\n\
     mkdir -p .agent\n\
     printf 'Do one.\\n\\n1. Work\\n[x] 1.1 Write it\\n    For: R1\\n    Check: false\\n' > .agent/plan.md\n\
     echo coord > coord.txt\n\
     git add coord.txt\n\
     export GIT_AUTHOR_NAME=Fake GIT_AUTHOR_EMAIL=fake@example.com GIT_COMMITTER_NAME=Fake GIT_COMMITTER_EMAIL=fake@example.com\n\
     git -c commit.gpgsign=false commit -q -m 'Coordinator work'\n";

/// A run that changes nothing: the branch keeps the tip of the run before it.
const NOTHING: &str = "set -eu\n";

/// Writes the stand-in CLI script `name` of `rig` with `body`.
fn write_script(rig: &Rig, name: &str, body: &str) {
    let dir = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{name}.sh")), body).unwrap();
}

/// Lets the plan of `rig` send a failing step back: the rig disables send-backs by default (`bounces = 0`).
fn allow_bounces(rig: &Rig) {
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        config.replace("[plan]\nbounces = 0\n", "[plan]\nbounces = 3\n"),
    )
    .unwrap();
}

/// Makes an idle team of `rig` end quickly, so that a test can wait for its removal: the judgement of a run's
/// end has finished by then, and nothing that comes later can still start a run.
fn remove_idle_team_fast(rig: &Rig) {
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        config.replace(
            "[plan]\nbounces = 3\n",
            "[plan]\nbounces = 3\n[limits]\nidle_team_minutes = 1\n",
        ),
    )
    .unwrap();
}

/// Makes the team of `rig` a per-item team.
fn make_per_item(rig: &Rig) {
    let mut config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    writeln!(config, "publication = \"per-item\"").unwrap();
    std::fs::write(rig.home.config_file(), config).unwrap();
}

// Rule: a per-item coordinator that holds no item is not judged: its failing plan check starts no fix run and runs no
// command or inline check, so nothing is recorded under tasks/<task>/checks/.
#[tokio::test]
async fn coordinator_without_item_is_not_judged_by_a_failing_check() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "script:coord-fail"),
            normal("claude-1", "sleep"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    make_per_item(&rig);
    write_script(&rig, "coord-fail", FAILING_PLAN_COMMIT);
    allow_bounces(&rig);
    remove_idle_team_fast(&rig);
    rig.start().await;

    let (_team, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            ONE,
            agent_core::state::MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;
    // The team is removed once it is idle, which is after the judgement of the coordinator's run end.
    rig.state_where("the idle team to be removed", |state| state.teams().is_empty())
        .await;
    rig.stop().await.unwrap();

    // The removal of the team deletes tasks/<task>/, checks/ included: the history is what outlives it.
    let history = agent_runtime::history::Reader::open(&rig.home.history_file()).unwrap();
    let judgements = history.step_judgements(&tasks[0]).unwrap();
    assert!(
        judgements.is_empty(),
        "no step of an itemless coordinator may be judged: {judgements:#?}"
    );
}

// Rule: a per-item coordinator that holds its item has its failing plan check judged: it is sent back to fix it.
#[tokio::test]
async fn coordinator_holding_an_item_has_its_failing_step_judged() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "script:coord-fail,script:nothing"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    make_per_item(&rig);
    write_script(&rig, "coord-fail", FAILING_PLAN_COMMIT);
    write_script(&rig, "nothing", NOTHING);
    allow_bounces(&rig);
    rig.start().await;

    let (_team, tasks) = rig
        .run(
            &["claude-1"],
            ONE,
            agent_core::state::MergeMode::NoMerge,
            Some("claude-1"),
        )
        .await;
    // The judgement of the failing step follows the run's end: wait until it sent the holder back or started a new run.
    let state = rig
        .state_where("the holder's failing step is judged", |state| {
            state.find_task(&tasks[0]).is_some_and(|found| {
                found.member.plan().is_some_and(|p| p.sent_back() >= 1) || found.member.runs().len() >= 2
            })
        })
        .await;
    rig.stop().await.unwrap();

    let holder = state.find_task(&tasks[0]).unwrap();
    assert!(
        holder.member.plan().is_some_and(|p| p.sent_back() >= 1) || holder.member.runs().len() >= 2,
        "the holder of an item must be judged: runs {}, plan {:?}, state {:?}",
        holder.member.runs().len(),
        holder.member.plan(),
        holder.member.current_run().is_none()
    );
}

// Rule: a second run end at the same tip of the coordinator's branch tells it nothing more and logs nothing more.
#[tokio::test]
async fn second_run_end_at_the_same_tip_is_not_told_again() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "script:coord-commit,script:nothing"),
            normal("claude-1", "sleep"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    make_per_item(&rig);
    write_script(&rig, "coord-commit", FAILING_PLAN_COMMIT);
    write_script(&rig, "nothing", NOTHING);
    rig.start().await;

    let (_team, tasks) = rig
        .run(
            &["inv-lead", "claude-1"],
            ONE,
            agent_core::state::MergeMode::NoMerge,
            Some("inv-lead"),
        )
        .await;
    rig.state_where("the coordinator's second run to end", |state| {
        state
            .find_task(&tasks[0])
            .is_some_and(|found| found.member.runs().len() == 2 && found.member.current_run().is_none())
    })
    .await;
    rig.stop().await.unwrap();

    let bus_for_lead = bus_messages_to(&rig, "inv-lead");
    let logs = log_entries(&rig, LogEvent::CoordinatorWorkUnpublished);
    let notices = bus_for_lead
        .iter()
        .filter(|text| text.contains("reach no pull request"))
        .count();
    assert_eq!(notices, 1, "the same tip is told once, saw {bus_for_lead:#?}");
    assert_eq!(logs.len(), 1, "the same tip is logged once, saw {logs:#?}");
}
