//! The reminder of Serena of a run that ended, put on the bus by the daemon: the run's session reads the text of the
//! catalog at its next call of the bus, and the daemon logs that it was delivered. A reminder the bus refuses is logged
//! as undelivered and leaves the end of the run as it is.

use std::path::Path;
use std::str::FromStr;

use agent_core::config::{AbsolutePath, Language};
use agent_core::history::{AgentIdentity, MaxTextBytes, Record, RunStart, RunWhy};
use agent_core::ids::{BranchName, RunId, TaskId, TeamId};
use agent_core::kinds::{CliKind, Role, Tier};
use agent_core::prompt::{HarnessPrompt, Variables};
use agent_core::protocol::{Client, Command, Reply, StatusRequest};
use agent_core::state::{MergeMode, Timestamp};
use agent_runtime::clock::SharedClock;
use agent_runtime::harness_prompts::HarnessPrompts;
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Setup, TracingReporter};
use time::UtcDateTime;

use super::rig::{ONE, Rig, investigator, normal};

/// The name the harness sends its own messages to the bus with.
const BUS_SENDER: &str = "agentbus";

/// The count of searches of code a session is reminded at by default.
const SEARCHES: u64 = 40;

/// The text of the reminder of `searches` searches of code without Serena, as the catalog has it.
async fn reminder_text(searches: u64) -> String {
    let texts = HarnessPrompts::load(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        &Language::default(),
    )
    .await
    .unwrap();
    let values = Variables::new().with("count", searches.to_string()).unwrap();
    // The bus keeps the text of a message without its trailing line break.
    texts
        .render(HarnessPrompt::SerenaRemind, &values)
        .unwrap()
        .trim_end()
        .to_owned()
}

/// The texts of the chats the harness sent on the bus of `rig`, as its message log keeps them; none before the log is
/// there.
pub(super) fn chats_from_the_harness(rig: &Rig) -> Vec<String> {
    let file = rig.home.root().join("bus/messages.jsonl");
    let Ok(text) = std::fs::read_to_string(&file) else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|message| message["from"] == BUS_SENDER)
        .map(|message| message["text"].as_str().unwrap().to_owned())
        .collect()
}

/// Writes a reminder of `searches` searches of `task` into the history of `rig`, as the engine does while the last run of
/// `task` in the state goes on.
fn record_reminder(rig: &Rig, team: &TeamId, task: &TaskId, run: &RunId, searches: u64) {
    let db = HistoryDb::open(&rig.home.history_file(), MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: std::sync::Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    started.history.record(Record::Run(Box::new(RunStart {
        run: run.clone(),
        team: team.clone(),
        task: task.clone(),
        at: Timestamp::from_utc(UtcDateTime::from_unix_timestamp(1_763_978_400).unwrap()).unwrap(),
        agent: AgentIdentity {
            name: "claude-1".to_owned(),
            tier: Tier::Normal,
            cli: CliKind::Claude,
            model: None,
        },
        role: Role::Solo,
        rounds: Vec::new(),
        why: RunWhy::FirstRun,
        prompt: "Do the item.".to_owned(),
        worktree: AbsolutePath::from_str(rig.repo.to_str().unwrap()).unwrap(),
        branch: BranchName::from_str("main").unwrap(),
        session: None,
    })));
    started.history.serena_reminded(
        run,
        task,
        CliKind::Claude,
        searches,
        3,
        &SharedClock::new(rig.clock_of().clone()),
    );
    started.history.flush();
    started.writer.close().unwrap();
}

/// The run of `task` the state last started: the one whose end the daemon puts a reminder out for.
fn last_run(rig: &Rig, task: &TaskId) -> RunId {
    let state = agent_core::state::State::from_json(&std::fs::read_to_string(rig.home.state_file()).unwrap()).unwrap();
    state
        .find_task(task)
        .and_then(|found| found.member.runs().last().map(|last| last.id().clone()))
        .unwrap()
}

/// Waits until the daemon has looked at its teams after the run it is told of: its looks that run a turn of each team come
/// after the runs they reach, and a look of the team is what delivers the reminders of the runs that ended. The answer to a
/// status request comes between two turns of the daemon's loop, and the look is at the start of a turn.
async fn beyond_this_run(rig: &Rig) {
    for _ in 0..3 {
        let reply = crate::client::Connection::connect(&rig.home.socket_file())
            .await
            .unwrap()
            .request(Client::Cli, Command::Status(StatusRequest { target: None }))
            .await
            .unwrap();
        assert!(matches!(reply, Reply::Teams { .. }), "{reply:?}");
    }
}

/// Waits until the state says that the last run of `task` has ended.
async fn run_ended(rig: &Rig, task: &TaskId) {
    rig.state_where("the end of the last run", |state| {
        state
            .find_task(task)
            .and_then(|found| {
                found
                    .member
                    .runs()
                    .last()
                    .map(|last| matches!(last.state(), agent_core::state::RunState::Ended { .. }))
            })
            .unwrap_or(false)
    })
    .await;
}

/// A rig with a solo agent that does its item and two reviewers who say nothing; it has a bus.
async fn rig() -> Rig {
    Rig::new(
        &[
            normal("claude-1", "hold"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        true,
    )
    .await
}

/// Waits for the daemon to look at its teams after `task`'s run drawn at `before` entered the daemon's state: the answer to
/// a status request comes between two turns of its loop, and a look is at the start of a turn.
async fn a_look_after(rig: &Rig, before: std::time::SystemTime) {
    let deadline = std::time::Instant::now() + super::rig::PATIENCE;
    loop {
        let reply = crate::client::Connection::connect(&rig.home.socket_file())
            .await
            .unwrap()
            .request(Client::Cli, Command::Status(StatusRequest { target: None }))
            .await
            .unwrap();
        assert!(matches!(reply, Reply::Teams { .. }), "{reply:?}");
        let changed = std::fs::metadata(rig.home.state_file())
            .and_then(|meta| meta.modified())
            .is_ok_and(|later| later > before);
        if changed {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the daemon did not look at its teams"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn the_reminder_of_a_run_that_ended_is_a_chat_of_the_harness_on_the_bus() {
    let mut rig = rig().await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let task = tasks[0].clone();
    let expected = reminder_text(SEARCHES).await;

    rig.state_where("the first run of the task", |state| {
        state
            .find_task(&task)
            .is_some_and(|found| found.member.runs().last().is_some())
    })
    .await;
    let run = last_run(&rig, &task);
    let before = std::fs::metadata(rig.home.state_file())
        .and_then(|meta| meta.modified())
        .unwrap();
    record_reminder(&rig, &team, &task, &run, SEARCHES);
    a_look_after(&rig, before).await;

    // Signal the run to end so the daemon can record it as ended
    std::fs::write(rig.worktree(&task).join(".fake-continue"), "").unwrap();

    // Wait for the run to actually end
    run_ended(&rig, &task).await;

    // Wait for the daemon to look at teams after the run ended (that's when it sends the reminder)
    beyond_this_run(&rig).await;

    rig.wait_for("the reminder of Serena on the bus", || {
        chats_from_the_harness(&rig).contains(&expected)
    })
    .await;
    rig.stop().await.unwrap();

    assert_eq!(chats_from_the_harness(&rig), [expected]);
}

/// Whether the last run of `task` has not ended in the state the daemon keeps.
fn run_goes_on(rig: &Rig, task: &TaskId) -> bool {
    let Ok(text) = std::fs::read_to_string(rig.home.state_file()) else {
        return false;
    };
    let state = agent_core::state::State::from_json(&text).unwrap();
    state
        .find_task(task)
        .and_then(|found| found.member.runs().last().map(|last| last.state().clone()))
        .is_some_and(|run| !matches!(run, agent_core::state::RunState::Ended { .. }))
}

#[tokio::test]
async fn the_reminder_is_on_the_bus_while_the_run_goes_on_and_the_run_ends_done() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "serena-hold"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        true,
    )
    .await;
    // The run is given Serena: its program is a name, the stand-in never starts it.
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    std::fs::write(
        rig.home.config_file(),
        config.replace("[binaries]\n", "[binaries]\nserena = \"serena\"\n"),
    )
    .unwrap();
    rig.start().await;
    let (_team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let task = tasks[0].clone();
    let expected = reminder_text(SEARCHES).await;

    rig.wait_for("the reminder of Serena on the bus", || {
        chats_from_the_harness(&rig).contains(&expected)
    })
    .await;
    // The stand-in holds until it is told to go on: the agent reads the reminder in the run that made the searches.
    assert!(run_goes_on(&rig, &task), "the reminder came after the run ended");

    std::fs::write(rig.worktree(&task).join(".fake-continue"), "").unwrap();
    run_ended(&rig, &task).await;
    beyond_this_run(&rig).await;
    rig.stop().await.unwrap();

    assert_eq!(chats_from_the_harness(&rig), [expected]);
}

#[tokio::test]
async fn a_reminder_the_history_holds_when_the_daemon_restarts_is_put_on_the_bus_once() {
    let mut rig = rig().await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let task = tasks[0].clone();
    let expected = reminder_text(SEARCHES).await;
    // The first run is saved to the state a little after `run` answers: wait for it before reading it.
    rig.state_where("the task has a run", |state| {
        state
            .find_task(&task)
            .is_some_and(|found| found.member.runs().last().is_some())
    })
    .await;
    // The engine recorded the reminder and the daemon went down before it put it on the bus.
    record_reminder(&rig, &team, &task, &last_run(&rig, &task), SEARCHES);
    rig.stop().await.unwrap();
    assert_eq!(chats_from_the_harness(&rig), Vec::<String>::new());

    rig.start().await;
    rig.wait_for("the reminder of Serena on the bus after the restart", || {
        chats_from_the_harness(&rig).contains(&expected)
    })
    .await;
    beyond_this_run(&rig).await;
    rig.stop().await.unwrap();
    rig.start().await;
    beyond_this_run(&rig).await;
    rig.stop().await.unwrap();

    assert_eq!(chats_from_the_harness(&rig), [expected]);
}

#[tokio::test]
async fn a_reminder_the_bus_took_before_a_restart_of_the_daemon_is_not_put_there_again() {
    let mut rig = rig().await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let task = tasks[0].clone();
    rig.state_where("the first run of the task", |state| {
        state
            .find_task(&task)
            .is_some_and(|found| found.member.runs().last().is_some())
    })
    .await;
    let run = last_run(&rig, &task);
    record_reminder(&rig, &team, &task, &run, SEARCHES);
    // The old daemon put the reminder on the bus and kept the mark in the directory of the run.
    std::fs::create_dir_all(rig.home.run_dir(&task, &run)).unwrap();
    std::fs::write(rig.home.run_dir(&task, &run).join("serena-reminder-told"), "").unwrap();
    rig.stop().await.unwrap();

    rig.start().await;
    beyond_this_run(&rig).await;
    rig.stop().await.unwrap();

    assert_eq!(chats_from_the_harness(&rig), Vec::<String>::new());
}

#[tokio::test]
async fn a_reminder_whose_mark_cannot_be_made_is_not_put_on_the_bus() {
    let mut rig = rig().await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let task = tasks[0].clone();
    rig.state_where("the first run of the task", |state| {
        state
            .find_task(&task)
            .is_some_and(|found| found.member.runs().last().is_some())
    })
    .await;
    let run = last_run(&rig, &task);
    record_reminder(&rig, &team, &task, &run, SEARCHES);
    rig.stop().await.unwrap();
    // The mark of a reminder is made before the bus is asked: with no directory of the run to make it in, nothing goes out.
    std::fs::remove_dir_all(rig.home.run_dir(&task, &run)).unwrap();

    rig.start().await;
    beyond_this_run(&rig).await;
    beyond_this_run(&rig).await;
    rig.stop().await.unwrap();

    assert_eq!(chats_from_the_harness(&rig), Vec::<String>::new());
}

#[tokio::test]
async fn a_reminder_whose_mark_cannot_be_looked_for_is_not_put_on_the_bus() {
    let mut rig = rig().await;
    rig.start().await;
    let (team, tasks) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let task = tasks[0].clone();
    rig.state_where("the first run of the task", |state| {
        state
            .find_task(&task)
            .is_some_and(|found| found.member.runs().last().is_some())
    })
    .await;
    let run = last_run(&rig, &task);
    record_reminder(&rig, &team, &task, &run, SEARCHES);
    rig.stop().await.unwrap();
    // A file where the directory of the run should be: whether its mark is there cannot be told, so the reminder, which may
    // have gone out before, does not go out again.
    std::fs::remove_dir_all(rig.home.run_dir(&task, &run)).unwrap();
    std::fs::write(rig.home.run_dir(&task, &run), "").unwrap();

    rig.start().await;
    beyond_this_run(&rig).await;
    beyond_this_run(&rig).await;
    rig.stop().await.unwrap();

    assert_eq!(chats_from_the_harness(&rig), Vec::<String>::new());
}

/// The JSON messages the harness sent on the bus of `rig`, as its message log keeps them; none before the log is there.
fn harness_messages(rig: &Rig) -> Vec<serde_json::Value> {
    let file = rig.home.root().join("bus/messages.jsonl");
    let Ok(text) = std::fs::read_to_string(&file) else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|message| message["from"] == BUS_SENDER)
        .collect()
}

#[tokio::test]
async fn the_reminder_of_a_reviewers_run_is_put_on_the_bus_for_its_task() {
    use agent_core::log::LogEvent;
    use agent_runtime::history::Reader;

    let mut rig = Rig::new(
        &[
            normal("claude-lead", "sleep"),
            normal("claude-1", "work"),
            investigator("inv-r1", "hold"),
            investigator("inv-r2", "sleep"),
        ],
        5,
        true,
    )
    .await;
    {
        let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
        std::fs::write(
            rig.home.config_file(),
            format!("{config}\npublication = \"per-item\"\n"),
        )
        .unwrap();
    }
    rig.start().await;
    let (team, _tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::NoMerge,
            Some("claude-lead"),
        )
        .await;
    let expected = reminder_text(SEARCHES).await;

    let state = rig
        .state_where("the reviewer inv-r1 has a running run", |state| {
            state.team(&team).is_some_and(|found| {
                found
                    .reviewers()
                    .iter()
                    .any(|member| member.agent().name() == "inv-r1" && member.runs().last().is_some())
            })
        })
        .await;
    let reviewer_task = state
        .team(&team)
        .unwrap()
        .reviewers()
        .iter()
        .find(|member| member.agent().name() == "inv-r1")
        .unwrap()
        .task()
        .clone();
    let run = last_run(&rig, &reviewer_task);
    let before = std::fs::metadata(rig.home.state_file())
        .and_then(|meta| meta.modified())
        .unwrap();
    record_reminder(&rig, &team, &reviewer_task, &run, SEARCHES);
    a_look_after(&rig, before).await;

    std::fs::write(rig.worktree(&reviewer_task).join(".fake-continue"), "").unwrap();
    run_ended(&rig, &reviewer_task).await;
    beyond_this_run(&rig).await;
    beyond_this_run(&rig).await;
    rig.stop().await.unwrap();

    let reminders: Vec<_> = harness_messages(&rig)
        .into_iter()
        .filter(|message| message["text"].as_str() == Some(expected.as_str()))
        .collect();
    assert_eq!(reminders.len(), 1, "{reminders:?}");
    assert_eq!(reminders[0]["to"], "inv-r1");
    assert_eq!(reminders[0]["task"], reviewer_task.as_str());
    assert!(
        reminders[0].get("team").is_none(),
        "a reviewer's reminder must not carry a team: {:?}",
        reminders[0]
    );

    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let bad: Vec<_> = logs
        .iter()
        .filter(|row| matches!(row.event(), LogEvent::BusDown | LogEvent::DaemonTaskFailed))
        .collect();
    assert!(
        bad.is_empty(),
        "expected no bus_down or daemon_task_failed rows: {bad:?}"
    );
}

#[tokio::test]
async fn a_refused_reminder_is_logged_once_and_leaves_the_backlog() {
    use std::sync::Arc;

    use agent_core::config::Secrets;
    use agent_core::log::{LogEvent, LogLevel};
    use agent_runtime::history::{HistoryLayer, Reader};
    use agent_runtime::run::serena::DueReminder;
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    use crate::daemon::owner::fixture::{Daemon, agentbus_binary, pair_state};
    use crate::fixtures::task;

    // `pair_state()` has `task(2)` in `team_id(0)`, which is not opened on `agentbus`: sending to its team member
    // recipient is refused by the real bus with `NotFound`, matching the live failure.
    let daemon = Daemon::new(&pair_state(), Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let run: RunId = "run-20261208-000001-aa11".parse().unwrap();
    std::fs::create_dir_all(daemon.home.run_dir(&task(2), &run)).unwrap();

    let path = daemon.home.history_file();
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));

    let due = DueReminder {
        task: task(2),
        run: run.clone(),
        cli: CliKind::Claude,
        searches: SEARCHES,
    };
    async {
        owner.reminders.offer(due.clone());
        owner.deliver_waiting_reminders().await;
        owner.deliver_waiting_reminders().await;
        owner.reminders.offer(due.clone());
        owner.deliver_waiting_reminders().await;
    }
    .with_subscriber(dispatch)
    .await;

    assert!(
        owner.reminders.take().is_empty(),
        "a refused reminder must leave the backlog and not be retried"
    );
    started.writer.close().unwrap();
    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let refused: Vec<_> = logs
        .iter()
        .filter(|row| row.event() == LogEvent::SerenaReminderRefused)
        .collect();
    assert_eq!(refused.len(), 1, "expected exactly one refusal row: {logs:?}");
    assert_eq!(
        refused[0].count().get(),
        1,
        "expected a single refusal log without coalesced retries: {logs:?}"
    );
    assert_eq!(refused[0].level(), LogLevel::Warn);
    assert_eq!(refused[0].task(), Some(&task(2)));
    assert_eq!(refused[0].run(), Some(&run));
    assert!(
        refused[0].fields()["error"].as_str().unwrap().contains("NotFound"),
        "expected NotFound in error field: {:?}",
        refused[0].fields()
    );
    assert!(
        logs.iter()
            .all(|row| !matches!(row.event(), LogEvent::BusDown | LogEvent::DaemonTaskFailed)),
        "a refused reminder must not log bus_down or daemon_task_failed: {logs:?}"
    );
}

#[tokio::test]
async fn a_bus_outage_logs_bus_down_and_keeps_the_reminder_in_the_backlog() {
    use std::sync::Arc;

    use agent_core::config::Secrets;
    use agent_core::log::{LogEvent, LogLevel};
    use agent_runtime::history::{HistoryLayer, Reader};
    use agent_runtime::run::serena::DueReminder;
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    use crate::daemon::owner::fixture::{Daemon, pair_state};
    use crate::fixtures::task;

    let daemon = Daemon::new(&pair_state(), Some(Path::new("false")));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let run: RunId = "run-20261208-000002-bb22".parse().unwrap();
    std::fs::create_dir_all(daemon.home.run_dir(&task(2), &run)).unwrap();

    let path = daemon.home.history_file();
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));

    let due = DueReminder {
        task: task(2),
        run: run.clone(),
        cli: CliKind::Claude,
        searches: SEARCHES,
    };
    async {
        owner.reminders.offer(due);
        owner.deliver_waiting_reminders().await;
    }
    .with_subscriber(dispatch)
    .await;

    let remaining = owner.reminders.take();
    assert_eq!(remaining.len(), 1, "an outage must keep the reminder in the backlog");
    assert_eq!(remaining[0].failures, 1);
    started.writer.close().unwrap();
    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let down: Vec<_> = logs.iter().filter(|row| row.event() == LogEvent::BusDown).collect();
    assert_eq!(down.len(), 1, "expected one bus_down row: {logs:?}");
    assert!(
        logs.iter().all(|row| row.event() != LogEvent::SerenaReminderRefused),
        "an outage must not log serena_reminder_refused: {logs:?}"
    );
}
