//! A member or a solo task whose plan does not read is told on the bus at the first checkpoint that finds it, once for
//! each text of the plan. The member's work is a script of the stand-in CLI that writes
//! plans and commits as the test says, one step at a time.

use agent_core::history::{CheckpointCause, CheckpointJob, HistoryEvent, Record};
use agent_core::ids::TeamId;
use agent_core::log::{LogEntry, LogEvent};
use agent_core::state::MergeMode;
use agent_runtime::history::Reader;

use super::rig::{ONE, Rig, investigator, normal};

/// A plan whose check names an absolute path: it does not read.
const UNREADABLE: &str = "Do the item.\n\n1. Work\n[ ] 1.1 Write it\n    For: R1\n    Check: exists /tmp/x\n";

/// The same plan with another absolute path: another text that does not read.
const UNREADABLE_OTHER: &str = "Do the item.\n\n1. Work\n[ ] 1.1 Write it\n    For: R1\n    Check: exists /tmp/y\n";

/// A plan that reads.
const READABLE: &str = "Do the item.\n\n1. Work\n[ ] 1.1 Write it\n    For: R1\n    Check: exists docs/guide.md\n";

/// What the message of the harness starts with, whatever the error of the parser was.
const TOLD: &str = "does not read:";

/// A reviewer that approves.
const APPROVING: &str = "verify:VERDICT: APPROVE\\nSUMMARY: fine";

/// The stand-in CLI of `claude-1`: the script `plan`, which writes the plans of the tests and commits after each, and
/// waits for the file `go<n>` before its step `n`. Returns the directory of the files it waits for and writes.
fn plan_script(rig: &Rig) -> std::path::PathBuf {
    let signals = rig.home.root().join("signals");
    std::fs::create_dir_all(&signals).unwrap();
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    let step = |number: u32, plan: Option<&str>| {
        let write = plan.map_or_else(String::new, |plan| {
            format!("mkdir -p .agent\ncat > .agent/plan.md <<'PLAN'\n{plan}PLAN\n")
        });
        format!("wait_for go{number}\n{write}g commit -q --allow-empty -m step{number}\ntouch \"$sig/step{number}\"\n")
    };
    let text = format!(
        "set -eu\n\
         sig='{}'\n\
         g() {{ git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false \"$@\"; }}\n\
         wait_for() {{ while [ ! -e \"$sig/$1\" ]; do sleep 0.05; done; }}\n\
         {}{}{}{}{}wait_for finish\n",
        signals.display(),
        step(1, Some(UNREADABLE)),
        step(2, None),
        step(3, Some(UNREADABLE_OTHER)),
        step(4, Some(READABLE)),
        step(5, Some(UNREADABLE)),
    );
    std::fs::write(scripts.join("plan.sh"), text).unwrap();
    signals
}

/// A rig with the lead `inv-lead`, which sleeps, and the member `claude-1`, whose work is the script `plan`.
async fn team_rig() -> Rig {
    Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "script:plan"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await
}

/// The commits that have a checkpoint of their own in the history of `team`: the checkpoints are written after the
/// content is read, so the message for a plan is on the bus when its commit is listed here.
fn checkpointed(rig: &Rig, team: &TeamId) -> usize {
    let reader = Reader::open(&rig.home.history_file()).unwrap();
    reader
        .team_records(team)
        .unwrap()
        .into_iter()
        .filter(|stored| {
            matches!(
                &stored.record,
                Record::Event(event) if matches!(
                    &event.event,
                    HistoryEvent::Checkpoint { job: CheckpointJob::Item, cause: CheckpointCause::Commit, .. }
                )
            )
        })
        .count()
}

/// The messages of the harness about an unreadable plan that the bus holds, a line each.
fn told(rig: &Rig) -> Vec<String> {
    std::fs::read_to_string(rig.home.root().join("bus/messages.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains(TOLD))
        .map(str::to_owned)
        .collect()
}

/// The records of the daemon's log of the event `event`.
fn records(rig: &Rig, event: LogEvent) -> Vec<LogEntry> {
    Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event() == event)
        .collect()
}

/// Lets the script do its step `number` and waits until the history has the checkpoint of its commit: the `n`th.
async fn step(rig: &Rig, team: &TeamId, signals: &std::path::Path, number: usize) {
    std::fs::write(signals.join(format!("go{number}")), "").unwrap();
    rig.wait_for(&format!("the checkpoint of step {number}"), || {
        checkpointed(rig, team) >= number
    })
    .await;
}

/// Produces the event through the real checkpoint of a member whose plan does not read, with its level and ids checked,
/// and records it in `observed` for the log-coverage tests.
pub(super) async fn record_plan_unreadable_told(observed: &mut std::collections::BTreeSet<LogEvent>) {
    let mut rig = team_rig().await;
    let signals = plan_script(&rig);
    rig.start().await;
    let (team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    step(&rig, &team, &signals, 1).await;
    std::fs::write(signals.join("finish"), "").unwrap();
    rig.stop().await.unwrap();
    let records = records(&rig, LogEvent::PlanUnreadableTold);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].level(), LogEvent::PlanUnreadableTold.level());
    assert_eq!(records[0].task(), Some(&tasks[1]));
    observed.insert(LogEvent::PlanUnreadableTold);
}

#[tokio::test]
async fn a_member_is_told_once_for_each_text_of_its_plan_that_does_not_read() {
    let mut rig = team_rig().await;
    let signals = plan_script(&rig);
    rig.start().await;
    let (team, tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;

    step(&rig, &team, &signals, 1).await;
    let first = told(&rig);
    assert_eq!(first.len(), 1, "{first:?}");
    assert!(first[0].contains("invalid path in Check: exists"), "{}", first[0]);
    assert!(first[0].contains("claude-1"), "{}", first[0]);
    let first_records = records(&rig, LogEvent::PlanUnreadableTold);
    assert_eq!(first_records.len(), 1, "{first_records:?}");
    assert_eq!(first_records[0].team(), None);
    assert_eq!(first_records[0].task(), Some(&tasks[1]));
    assert_eq!(
        serde_json::Value::Object(first_records[0].fields().clone().into_iter().collect()),
        serde_json::json!({"error": "line 6: invalid path in Check: exists"})
    );

    // The same text at the next checkpoint: nothing more.
    step(&rig, &team, &signals, 2).await;
    assert_eq!(told(&rig).len(), 1);

    // Another text that does not read: told again.
    step(&rig, &team, &signals, 3).await;
    assert_eq!(told(&rig).len(), 2);

    // A text that reads: nothing, and the record is dropped.
    step(&rig, &team, &signals, 4).await;
    assert_eq!(told(&rig).len(), 2);

    // The first text again, after a plan that read: told again.
    step(&rig, &team, &signals, 5).await;
    assert_eq!(told(&rig).len(), 3);
    // The history coalesces equal warnings into one row with a count: the three records have the same fields.
    let recorded: u64 = records(&rig, LogEvent::PlanUnreadableTold)
        .iter()
        .map(|entry| entry.count().get())
        .sum();
    assert_eq!(recorded, 3);

    std::fs::write(signals.join("finish"), "").unwrap();
    rig.stop().await.unwrap();
}

/// A rig with the solo task `claude-1`, whose work is the script `plan`, and two reviewers.
async fn solo_rig() -> Rig {
    Rig::new(
        &[
            normal("claude-1", "script:plan"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await
}

/// Whether the message `line` of the bus is bound to the solo task `task`, not to a team.
fn bound_to_solo(line: &str, task: &agent_core::ids::TaskId) -> bool {
    line.contains(&format!(r#""task":"{task}""#)) && !line.contains(r#""team":"#)
}

#[tokio::test]
async fn a_solo_task_with_a_plan_that_does_not_read_is_told_once_on_the_bus() {
    let mut rig = solo_rig().await;
    let signals = plan_script(&rig);
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    step(&rig, &team, &signals, 1).await;
    // The same broken text at the next checkpoint: nothing more.
    step(&rig, &team, &signals, 2).await;
    std::fs::write(signals.join("finish"), "").unwrap();
    rig.stop().await.unwrap();

    let messages = told(&rig);
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(bound_to_solo(&messages[0], &tasks[0]), "{}", messages[0]);
    assert!(messages[0].contains("invalid path in Check: exists"), "{}", messages[0]);
    let told_records = records(&rig, LogEvent::PlanUnreadableTold);
    assert_eq!(told_records.len(), 1, "{told_records:?}");
    assert_eq!(told_records[0].task(), Some(&tasks[0]));
}

#[tokio::test]
async fn a_solo_task_whose_broken_plan_changes_is_told_again() {
    let mut rig = solo_rig().await;
    let signals = plan_script(&rig);
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    step(&rig, &team, &signals, 1).await;
    step(&rig, &team, &signals, 2).await;
    // Another text that still does not read.
    step(&rig, &team, &signals, 3).await;
    std::fs::write(signals.join("finish"), "").unwrap();
    rig.stop().await.unwrap();

    let messages = told(&rig);
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert!(
        messages.iter().all(|line| bound_to_solo(line, &tasks[0])),
        "{messages:?}"
    );
    let recorded: u64 = records(&rig, LogEvent::PlanUnreadableTold)
        .iter()
        .map(|entry| entry.count().get())
        .sum();
    assert_eq!(recorded, 2);
}

#[tokio::test]
async fn a_solo_task_whose_plan_reads_is_told_nothing() {
    let mut rig = solo_rig().await;
    let signals = readable_script(&rig);
    rig.start().await;
    let (team, _tasks) = rig.run(&["claude-1"], ONE, MergeMode::Autopilot, None).await;

    step(&rig, &team, &signals, 1).await;
    std::fs::write(signals.join("finish"), "").unwrap();
    rig.stop().await.unwrap();

    assert_eq!(told(&rig), Vec::<String>::new());
    assert_eq!(records(&rig, LogEvent::PlanUnreadableTold).len(), 0);
}

/// The script `plan` of `claude-1` with one step: a plan that reads, committed after the file `go1`.
fn readable_script(rig: &Rig) -> std::path::PathBuf {
    let signals = rig.home.root().join("signals");
    std::fs::create_dir_all(&signals).unwrap();
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    let text = format!(
        "set -eu\n\
         sig='{}'\n\
         g() {{ git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false \"$@\"; }}\n\
         wait_for() {{ while [ ! -e \"$sig/$1\" ]; do sleep 0.05; done; }}\n\
         wait_for go1\nmkdir -p .agent\ncat > .agent/plan.md <<'PLAN'\n{READABLE}PLAN\n\
         g commit -q --allow-empty -m step1\ntouch \"$sig/step1\"\nwait_for finish\n",
        signals.display(),
    );
    std::fs::write(scripts.join("plan.sh"), text).unwrap();
    signals
}

/// The script `forget` of `claude-1`: the plan that does not read, a plan that reads, and the first text again, one
/// commit each, every step after the file `go<n>`.
fn forget_script(rig: &Rig) -> std::path::PathBuf {
    let signals = rig.home.root().join("signals");
    std::fs::create_dir_all(&signals).unwrap();
    let scripts = rig.home.root().join("fake-scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    let step = |number: u32, plan: &str| {
        format!(
            "wait_for go{number}\nmkdir -p .agent\ncat > .agent/plan.md <<'PLAN'\n{plan}PLAN\n\
             g commit -q --allow-empty -m step{number}\ntouch \"$sig/step{number}\"\n"
        )
    };
    let text = format!(
        "set -eu\n\
         sig='{}'\n\
         g() {{ git -c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false \"$@\"; }}\n\
         wait_for() {{ while [ ! -e \"$sig/$1\" ]; do sleep 0.05; done; }}\n\
         {}{}{}wait_for finish\n",
        signals.display(),
        step(1, UNREADABLE),
        step(2, READABLE),
        step(3, UNREADABLE),
    );
    std::fs::write(scripts.join("forget.sh"), text).unwrap();
    signals
}

#[tokio::test]
async fn a_text_that_was_told_is_told_again_after_a_plan_that_reads() {
    let mut rig = Rig::new(
        &[
            investigator("inv-lead", "sleep"),
            normal("claude-1", "script:forget"),
            investigator("inv-r1", APPROVING),
            investigator("inv-r2", APPROVING),
        ],
        5,
        true,
    )
    .await;
    let signals = forget_script(&rig);
    rig.start().await;
    let (team, _tasks) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;

    step(&rig, &team, &signals, 1).await;
    assert_eq!(told(&rig).len(), 1);

    // A plan that reads drops the record of the task.
    step(&rig, &team, &signals, 2).await;
    assert_eq!(told(&rig).len(), 1);

    // The very text that was told last, after the plan that read: told again, because its record is gone.
    step(&rig, &team, &signals, 3).await;
    assert_eq!(told(&rig).len(), 2);

    std::fs::write(signals.join("finish"), "").unwrap();
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn checkpoint_message_quotes_the_refused_path_and_its_rule() {
    let mut rig = team_rig().await;
    let signals = plan_script(&rig);
    rig.start().await;
    let (team, _) = rig
        .run(&["inv-lead", "claude-1"], ONE, MergeMode::Autopilot, Some("inv-lead"))
        .await;
    step(&rig, &team, &signals, 1).await;
    std::fs::write(signals.join("finish"), "").unwrap();
    rig.stop().await.unwrap();

    let messages = told(&rig);
    assert_eq!(messages.len(), 1, "{messages:?}");
    for detail in [
        "line 6: invalid path in Check: exists",
        r#"invalid repository path \"/tmp/x\""#,
        "relative to the root",
        r#"the line reads \"    Check: exists /tmp/x\""#,
    ] {
        assert!(messages[0].contains(detail), "missing {detail:?} in {}", messages[0]);
    }
    let logged = records(&rig, LogEvent::PlanUnreadableTold);
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!(
        serde_json::Value::Object(logged[0].fields().clone().into_iter().collect()),
        serde_json::json!({"error": "line 6: invalid path in Check: exists"})
    );
}
