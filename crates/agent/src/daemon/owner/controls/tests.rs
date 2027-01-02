//! The controls of the human through the daemon: `stop`, `pause`, `unpause`, `resume` and `say`, for a task and for a
//! team — what each does to the status, to the run that is going and to the activity, and what it says when it cannot.

use agent_core::protocol::{
    Client, Command, ControlAction, ControlRequest, EventKind, FailureKind, Reply, SayRequest, Target,
};
use agent_core::state::{RunEnd, RunState, State};
use agent_core::status::TaskStatus;
use serde_json::json;
use std::time::{Duration, Instant};

use super::super::fixture::{Daemon, agentbus_binary, pair_state, reviewed_pair_state};
use crate::client::ClientError;
use crate::daemon::control::Steer;
use crate::fixtures::{solo_state, task, team_id};

/// A stopped history writer is checked explicitly by the held-lead regression.
#[derive(Debug)]
struct HoldReporter;

impl agent_runtime::history::Reporter for HoldReporter {
    fn report(&self, problem: &agent_runtime::history::Problem) {
        panic!("history failed: {problem:?}");
    }
}

#[tokio::test]
async fn say_clears_a_gate_hold_and_queues_the_waiting_lead_with_a_fresh_budget() {
    use agent_core::config::Secrets;
    use agent_core::history::MaxTextBytes;
    use agent_core::log::{LogEvent, LogLevel};
    use agent_runtime::clock::SharedClock;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup};
    use std::sync::Arc;
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    let daemon = Daemon::new(&solo_state(), Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut member = owner.member_mut(&task(1)).unwrap().1;
    member.transition(TaskStatus::Running).unwrap();
    member.transition(TaskStatus::Waiting).unwrap();
    for _ in 0..3 {
        owner.parts.state.escalations_mut().count_send_back(task(1));
    }
    owner.parts.state.escalations_mut().hold_for_human(task(1));
    let path = daemon.home.history_file();
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(HoldReporter),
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

    let reply = owner
        .say_request(
            &Client::Cli,
            SayRequest {
                target: of_task(1),
                text: "Continue with the correction.".to_owned().try_into().unwrap(),
            },
            agent_core::decide::control::DecidedBy::Human,
        )
        .with_subscriber(dispatch)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![task(1)],
            entry: None,
        }
    );
    assert!(!owner.parts.state.escalations().is_held(&task(1)));
    assert_eq!(owner.parts.state.escalations().sent_back(&task(1)), 0);
    assert_eq!(owner.status_of(&task(1)).unwrap(), TaskStatus::Queued);
    assert_eq!(owner.reasons.get(&task(1)), Some(&crate::daemon::team::Why::Woken));
    let saved = daemon.state();
    assert!(!saved.escalations().is_held(&task(1)));
    assert_eq!(saved.escalations().sent_back(&task(1)), 0);
    assert_eq!(status(&saved, 1), TaskStatus::Queued);
    started.writer.close().unwrap();
    let logs = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let decisions: Vec<_> = logs
        .iter()
        .filter(|row| {
            row.event() == LogEvent::DecisionTaken
                && row.fields().get("decision").and_then(|value| value.as_str()) == Some("gate_hold")
        })
        .collect();
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    assert!(decisions[0].fields()["input"].to_string().contains(task(1).as_str()));
    assert!(
        decisions[0].fields()["result"]
            .to_string()
            .contains("cleared: the human said something to the lead")
    );
}

#[tokio::test]
async fn say_to_an_unheld_waiting_lead_preserves_its_status_and_send_back_budget() {
    let daemon = Daemon::new(&solo_state(), Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut member = owner.member_mut(&task(1)).unwrap().1;
    member.transition(TaskStatus::Running).unwrap();
    member.transition(TaskStatus::Waiting).unwrap();
    owner.parts.state.escalations_mut().count_send_back(task(1));
    let before = owner.parts.state.escalations().clone();

    let reply = owner
        .say_request(
            &Client::Cli,
            SayRequest {
                target: of_task(1),
                text: "Some context.".to_owned().try_into().unwrap(),
            },
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap()
        .unwrap();

    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![task(1)],
            entry: None,
        }
    );
    assert_eq!(owner.parts.state.escalations(), &before);
    assert_eq!(owner.status_of(&task(1)).unwrap(), TaskStatus::Waiting);
    assert_eq!(owner.reasons.get(&task(1)), None);
}

/// A daemon whose task 1 is running a CLI that never ends by itself.
async fn running() -> Daemon {
    let mut daemon = Daemon::new(&solo_state(), None);
    daemon.scenario(1, "busy");
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Running).await;
    daemon
}

/// A daemon whose two tasks, a coordinator and a member of one team, are running CLIs that never end by themselves.
async fn running_pair() -> Daemon {
    let mut daemon = Daemon::new(&pair_state(), None);
    daemon.scenario(1, "busy");
    daemon.scenario(2, "busy");
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Running).await;
    daemon.status_is(2, TaskStatus::Running).await;
    daemon
}

fn control(action: ControlAction, target: Target) -> Command {
    let request = ControlRequest { target };
    match action {
        ControlAction::Stop => Command::Stop(request),
        ControlAction::Pause => Command::Pause(request),
        ControlAction::Unpause => Command::Unpause(request),
        ControlAction::Resume => Command::Resume(request),
        ControlAction::Renew => Command::Renew(request),
        ControlAction::Say => panic!("`say` has a request of its own"),
    }
}

fn of_task(n: u32) -> Target {
    Target::Task(task(n))
}

fn refusal(result: Result<Reply, ClientError>) -> (FailureKind, String) {
    match result {
        Err(ClientError::Refused(failure)) => (failure.kind, failure.message),
        other => panic!("a refusal was expected: {other:?}"),
    }
}

fn status(state: &State, n: u32) -> TaskStatus {
    state.find_task(&task(n)).unwrap().member.status()
}

/// How the last run of task `n` ended.
fn last_end(state: &State, n: u32) -> RunEnd {
    let member = state.find_task(&task(n)).unwrap().member;
    match member.runs().last().unwrap().state() {
        RunState::Ended { end, .. } => end.clone(),
        RunState::Running => panic!("the run is still going"),
    }
}

/// The control lines of the activity log of task `n`.
async fn controls(daemon: &Daemon, n: u32, expected: usize) -> Vec<serde_json::Value> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let controls: Vec<_> = daemon
            .activity(n)
            .into_iter()
            .filter(|line| line["kind"] == "control")
            .map(|mut line| {
                line.as_object_mut().unwrap().remove("at");
                line
            })
            .collect();
        if controls.len() >= expected {
            return controls;
        }
        assert!(
            Instant::now() < deadline,
            "history controls did not arrive: {controls:?}"
        );
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn stop_ends_the_run_and_the_status_says_stopped_when_the_answer_comes() {
    let mut daemon = running().await;

    let reply = daemon.ask(control(ControlAction::Stop, of_task(1))).await.unwrap();

    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![task(1)],
            entry: None,
        }
    );
    let state = daemon.state();
    assert_eq!(status(&state, 1), TaskStatus::Stopped);
    assert_eq!(last_end(&state, 1), RunEnd::Stopped);
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn the_activity_names_who_stopped_the_task_and_the_event_is_published() {
    let mut daemon = running().await;
    let mut events = daemon.subscribe().await;

    daemon.ask(control(ControlAction::Stop, of_task(1))).await.unwrap();

    assert_eq!(
        controls(&daemon, 1, 1).await,
        [json!({"kind": "control", "action": "stop", "by": {"kind": "cli"}})]
    );
    let (task_of, action, by) = events
        .until("the control", |event| match &event.event {
            EventKind::Controlled { task, action, by, .. } => Some((task.clone(), *action, by.clone())),
            _ => None,
        })
        .await;
    assert_eq!((task_of, action, by), (Some(task(1)), ControlAction::Stop, Client::Cli));
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn the_activity_names_the_dashboard_login_that_paused_the_task() {
    let mut daemon = running().await;
    let client = Client::Dashboard {
        login: "you@example.com".parse().unwrap(),
    };

    daemon
        .connect()
        .await
        .request(client, control(ControlAction::Pause, of_task(1)))
        .await
        .unwrap();

    assert_eq!(
        controls(&daemon, 1, 1).await,
        [json!({"kind": "control", "action": "pause", "by": {"kind": "dashboard", "login": "you@example.com"}})]
    );
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn pause_holds_the_task_and_unpause_resumes_its_session() {
    let mut daemon = running().await;
    // The pause must not interrupt a run whose session is not read yet: that would be a void run (#345).
    daemon.wait_for_init(&task(1), 1).await;
    let session = daemon.state().find_task(&task(1)).unwrap().member.runs()[0]
        .session()
        .cloned();

    let reply = daemon.ask(control(ControlAction::Pause, of_task(1))).await.unwrap();

    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![task(1)],
            entry: None,
        }
    );
    let state = daemon.state();
    assert_eq!(status(&state, 1), TaskStatus::Paused);
    assert_eq!(last_end(&state, 1), RunEnd::Stopped);
    // A paused task stays so however long it takes: no wake-up is set for a pause of the human.
    daemon.clock.advance(time::Duration::hours(24));
    daemon
        .ask(Command::Status(agent_core::protocol::StatusRequest { target: None }))
        .await
        .unwrap();
    assert_eq!(status(&daemon.state(), 1), TaskStatus::Paused);

    daemon.scenario(1, "done");
    let reply = daemon.ask(control(ControlAction::Unpause, of_task(1))).await.unwrap();

    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![task(1)],
            entry: None,
        }
    );
    let state = daemon.status_is(1, TaskStatus::Done).await;
    assert_eq!(state.find_task(&task(1)).unwrap().member.runs().len(), 2);
    let args = daemon.recorded(1, ".fake-args");
    let session = session.expect("Claude Code is given its session when the run starts");
    assert!(args.contains("--resume") && args.contains(session.as_str()), "{args}");
    assert_eq!(
        controls(&daemon, 1, 2)
            .await
            .iter()
            .map(|line| line["action"].clone())
            .collect::<Vec<_>>(),
        [json!("pause"), json!("unpause")]
    );
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn resume_starts_a_stopped_task_again() {
    let mut daemon = running().await;
    daemon.ask(control(ControlAction::Stop, of_task(1))).await.unwrap();
    daemon.scenario(1, "done");

    let reply = daemon.ask(control(ControlAction::Resume, of_task(1))).await.unwrap();

    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![task(1)],
            entry: None,
        }
    );
    daemon.status_is(1, TaskStatus::Done).await;
    assert_eq!(
        controls(&daemon, 1, 2)
            .await
            .iter()
            .map(|line| line["action"].clone())
            .collect::<Vec<_>>(),
        [json!("stop"), json!("resume")]
    );
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn stopping_a_team_stops_every_task_of_it_and_the_event_is_for_the_team() {
    let mut daemon = running_pair().await;
    let mut events = daemon.subscribe().await;

    let reply = daemon
        .ask(control(ControlAction::Stop, Target::Team(team_id(0))))
        .await
        .unwrap();

    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![task(1), task(2)],
            entry: None,
        }
    );
    let state = daemon.state();
    assert_eq!(
        (status(&state, 1), status(&state, 2)),
        (TaskStatus::Stopped, TaskStatus::Stopped)
    );
    let (task_of, action) = events
        .until("the control", |event| match &event.event {
            EventKind::Controlled { task, action, .. } => Some((task.clone(), *action)),
            _ => None,
        })
        .await;
    assert_eq!((task_of, action), (None, ControlAction::Stop));
    for n in [1, 2] {
        assert_eq!(
            controls(&daemon, n, 1).await,
            [json!({"kind": "control", "action": "stop", "by": {"kind": "cli"}})],
            "task {n}"
        );
    }
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn stopping_a_team_stops_its_reviewers_too_and_a_word_to_it_is_not_for_them() {
    let mut daemon = Daemon::new(&reviewed_pair_state(), Some(agentbus_binary()));
    for n in [1, 2, 3] {
        daemon.scenario(n, "busy");
    }
    daemon.start().await;
    for n in [1, 2, 3] {
        daemon.status_is(n, TaskStatus::Running).await;
    }

    let said = daemon.ask(say(Target::Team(team_id(0)), "Hello.")).await.unwrap();
    let stopped = daemon
        .ask(control(ControlAction::Stop, Target::Team(team_id(0))))
        .await
        .unwrap();

    assert_eq!(
        said,
        Reply::Applied {
            tasks: vec![task(1), task(2)],
            entry: None,
        }
    );
    assert_eq!(
        stopped,
        Reply::Applied {
            tasks: vec![task(1), task(2), task(3)],
            entry: None,
        }
    );
    let state = daemon.state();
    assert_eq!(status(&state, 3), TaskStatus::Stopped);
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn a_task_that_waits_for_answers_is_not_stopped_so_that_its_round_stays_the_one_to_answer() {
    let mut daemon = Daemon::new(&pair_state(), None);
    daemon.scenario(1, "busy");
    let file = daemon.run_questions_file(2, 1);
    daemon.scenario(2, &format!("questions {}", file.display()));
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Running).await;
    daemon.status_is(2, TaskStatus::Questions).await;

    let (kind, message) = refusal(daemon.ask(control(ControlAction::Stop, of_task(2))).await);
    let reply = daemon
        .ask(control(ControlAction::Stop, Target::Team(team_id(0))))
        .await
        .unwrap();

    assert_eq!(kind, FailureKind::Conflict);
    assert!(message.contains("waits for your answers"), "{message}");
    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![task(1)],
            entry: None,
        }
    );
    let state = daemon.state();
    assert_eq!(
        (status(&state, 1), status(&state, 2)),
        (TaskStatus::Stopped, TaskStatus::Questions)
    );
    assert!(state.find_task(&task(2)).unwrap().member.open_question().is_some());
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn pausing_and_unpausing_a_team_reaches_every_task_of_it() {
    let mut daemon = running_pair().await;

    daemon
        .ask(control(ControlAction::Pause, Target::Team(team_id(0))))
        .await
        .unwrap();

    let state = daemon.state();
    assert_eq!(
        (status(&state, 1), status(&state, 2)),
        (TaskStatus::Paused, TaskStatus::Paused)
    );
    daemon.scenario(1, "done");
    daemon.scenario(2, "done");
    let reply = daemon
        .ask(control(ControlAction::Unpause, Target::Team(team_id(0))))
        .await
        .unwrap();
    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![task(1), task(2)],
            entry: None,
        }
    );
    daemon
        .state_where("both tasks run again", |state| {
            state.find_task(&task(1)).unwrap().member.runs().len() == 2
                && state.find_task(&task(2)).unwrap().member.runs().len() == 2
        })
        .await;
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn a_control_that_does_nothing_to_a_task_says_why() {
    let mut daemon = running().await;

    let (kind, message) = refusal(daemon.ask(control(ControlAction::Unpause, of_task(1))).await);
    assert_eq!(kind, FailureKind::Conflict);
    assert!(
        message.contains(task(1).as_str()) && message.contains("not paused"),
        "{message}"
    );

    let (kind, message) = refusal(daemon.ask(control(ControlAction::Resume, of_task(1))).await);
    assert_eq!(kind, FailureKind::Conflict);
    assert!(message.contains("already going"), "{message}");

    daemon.ask(control(ControlAction::Stop, of_task(1))).await.unwrap();
    let (kind, message) = refusal(daemon.ask(control(ControlAction::Stop, of_task(1))).await);
    assert_eq!(kind, FailureKind::Conflict);
    assert!(message.contains("already stopped"), "{message}");
    assert_eq!(
        controls(&daemon, 1, 1).await.len(),
        1,
        "a control that did nothing is not in the activity"
    );
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn a_control_of_a_task_or_team_that_is_not_there_is_not_found() {
    let mut daemon = running().await;

    let (kind, _) = refusal(daemon.ask(control(ControlAction::Stop, of_task(9))).await);
    assert_eq!(kind, FailureKind::NotFound);
    let (kind, _) = refusal(
        daemon
            .ask(control(ControlAction::Pause, Target::Team(team_id(9))))
            .await,
    );
    assert_eq!(kind, FailureKind::NotFound);
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn a_stopped_task_stays_stopped_across_a_restart_of_the_daemon() {
    let mut daemon = running().await;
    daemon.ask(control(ControlAction::Stop, of_task(1))).await.unwrap();
    daemon.stop().await.unwrap();

    daemon.start().await;

    // The status is asked for, which the owner answers after its first turn: nothing started the task.
    daemon
        .ask(Command::Status(agent_core::protocol::StatusRequest { target: None }))
        .await
        .unwrap();
    assert_eq!(status(&daemon.state(), 1), TaskStatus::Stopped);
    daemon.stop().await.unwrap();
}

// ---- say ------------------------------------------------------------------------------------------------------

fn say(target: Target, text: &str) -> Command {
    Command::Say(SayRequest {
        target,
        text: text.to_owned().try_into().unwrap(),
    })
}

/// The messages the bus holds, a line each.
fn messages(daemon: &Daemon) -> String {
    std::fs::read_to_string(daemon.home.root().join("bus/messages.jsonl")).unwrap_or_default()
}

#[tokio::test]
async fn a_word_to_a_task_is_a_message_to_its_agent_from_the_human() {
    let mut daemon = Daemon::new(&solo_state(), Some(agentbus_binary()));
    daemon.scenario(1, "busy");
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Running).await;

    let reply = daemon.ask(say(of_task(1), "Prefer the disk.")).await.unwrap();

    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![task(1)],
            entry: None,
        }
    );
    let held = messages(&daemon);
    assert!(
        held.contains("Prefer the disk.") && held.contains("claude-1") && held.contains("human"),
        "{held}"
    );
    assert_eq!(
        controls(&daemon, 1, 1).await,
        [json!({"kind": "control", "action": "say", "by": {"kind": "cli"}})]
    );
    assert_eq!(
        status(&daemon.state(), 1),
        TaskStatus::Running,
        "talking changes no status"
    );
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn a_word_to_a_team_is_one_message_to_the_team() {
    let mut daemon = Daemon::new(&pair_state(), Some(agentbus_binary()));
    daemon.scenario(1, "busy");
    daemon.scenario(2, "busy");
    daemon.start().await;
    daemon.status_is(2, TaskStatus::Running).await;

    let reply = daemon
        .ask(say(Target::Team(team_id(0)), "Stop at the tests."))
        .await
        .unwrap();

    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![task(1), task(2)],
            entry: None,
        }
    );
    let held = messages(&daemon);
    assert_eq!(
        held.lines().filter(|line| line.contains("Stop at the tests.")).count(),
        1,
        "{held}"
    );
    assert!(held.contains(&format!("team:{}", team_id(0))), "{held}");
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn a_word_to_a_solo_team_reaches_its_only_agent() {
    let mut daemon = Daemon::new(&solo_state(), Some(agentbus_binary()));
    daemon.scenario(1, "busy");
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Running).await;

    daemon.ask(say(Target::Team(team_id(0)), "Hello.")).await.unwrap();

    let held = messages(&daemon);
    assert!(held.contains("Hello.") && held.contains("claude-1"), "{held}");
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn a_word_that_the_bus_does_not_take_is_refused_and_not_recorded() {
    let mut daemon = Daemon::new(&solo_state(), Some(std::path::Path::new("/nonexistent/agentbus")));
    daemon.scenario(1, "busy");
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Running).await;

    let (kind, message) = refusal(daemon.ask(say(of_task(1), "Hello.")).await);

    assert_eq!(kind, FailureKind::Internal);
    assert!(message.contains("agentbus"), "{message}");
    daemon.stop().await.unwrap();
    assert_eq!(controls(&daemon, 1, 0).await, Vec::<serde_json::Value>::new());
}

#[tokio::test]
async fn stopping_a_done_task_says_done_once() {
    let mut daemon = Daemon::new(&solo_state(), None);
    daemon.scenario(1, "done");
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Done).await;

    let (kind, message) = refusal(daemon.ask(control(ControlAction::Stop, of_task(1))).await);

    assert_eq!(kind, FailureKind::Conflict);
    assert_eq!(message, format!("task {} is done: it has nothing left to do", task(1)));
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn a_word_to_a_task_that_is_done_is_refused() {
    let mut daemon = Daemon::new(&solo_state(), Some(agentbus_binary()));
    daemon.scenario(1, "done");
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Done).await;

    let (kind, message) = refusal(daemon.ask(say(of_task(1), "Hello.")).await);

    assert_eq!(kind, FailureKind::Conflict);
    assert!(message.contains("done"), "{message}");
    daemon.stop().await.unwrap();
}

/// A daemon whose task 1 hangs: the watchdog has told the run to stop and the run is taking its time, so that the run
/// ends by itself, as a hung one, while the human's word arrives.
async fn hung_and_ending() -> Daemon {
    let mut daemon = Daemon::new(&solo_state(), None);
    let dir = daemon.scenario(1, "hang-slow-stop");
    daemon.start().await;
    let told = dir.join(".fake-term");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !told.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the watchdog never stopped the run"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    daemon
}

#[tokio::test]
async fn a_stop_that_arrives_as_a_hung_run_ends_is_recorded_as_the_end_of_the_run() {
    let mut daemon = hung_and_ending().await;

    let reply = daemon.ask(control(ControlAction::Stop, of_task(1))).await.unwrap();

    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![task(1)],
            entry: None,
        }
    );
    let state = daemon.state();
    assert_eq!(status(&state, 1), TaskStatus::Stopped);
    assert_eq!(
        last_end(&state, 1),
        RunEnd::Stopped,
        "the human stopped it, the watchdog did not"
    );
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn a_pause_that_arrives_as_a_hung_run_ends_holds_the_task_and_is_recorded_as_the_end_of_the_run() {
    let mut daemon = hung_and_ending().await;

    daemon.ask(control(ControlAction::Pause, of_task(1))).await.unwrap();

    let state = daemon.state();
    assert_eq!(status(&state, 1), TaskStatus::Paused);
    assert_eq!(last_end(&state, 1), RunEnd::Stopped);
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn a_stop_that_arrives_as_a_no_status_run_ends_is_recorded_as_stopped_and_not_retried() {
    let mut daemon = Daemon::new(&solo_state(), None);
    daemon.scenario(1, "nostatus");
    daemon.start().await;

    daemon.ask(control(ControlAction::Stop, of_task(1))).await.unwrap();

    daemon.status_is(1, TaskStatus::Stopped).await;
    let state = daemon.state();
    assert_eq!(last_end(&state, 1), RunEnd::Stopped);
    daemon.stop().await.unwrap();
}

// ---- what a task that is queued has been told ------------------------------------------------------------------

/// A queued task 1 that its team gave a reason to start with, in an owner that has not started it.
async fn queued_with_a_reason() -> (Daemon, super::super::Owner, super::super::fixture::Sinks) {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, sinks) = daemon.bare_owner().await;
    owner.reasons.insert(task(1), crate::daemon::team::Why::Woken);
    (daemon, owner, sinks)
}

#[tokio::test]
async fn a_task_that_is_stopped_before_it_starts_forgets_the_reason_it_was_queued_with() {
    let (_daemon, mut owner, _sinks) = queued_with_a_reason().await;

    owner
        .control_request(
            &Client::Cli,
            Steer::Stop,
            &of_task(1),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap()
        .unwrap();

    assert!(owner.reasons.is_empty(), "{:?}", owner.reasons);
}

#[tokio::test]
async fn a_task_that_is_paused_before_it_starts_keeps_the_reason_it_was_queued_with() {
    let (_daemon, mut owner, _sinks) = queued_with_a_reason().await;

    owner
        .control_request(
            &Client::Cli,
            Steer::Pause,
            &of_task(1),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap()
        .unwrap();

    assert_eq!(owner.reasons.get(&task(1)), Some(&crate::daemon::team::Why::Woken));
}

// ---- a halt whose run is gone ----------------------------------------------------------------------------------

#[tokio::test]
async fn a_stop_of_a_task_that_has_no_run_is_not_left_to_stop_its_next_run() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    // The status says a run is going; no run of the owner is: what a run that ended before the control came leaves.
    owner
        .member_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();

    owner
        .control_request(
            &Client::Cli,
            Steer::Stop,
            &of_task(1),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap()
        .unwrap();

    assert!(owner.halts.is_empty(), "{:?}", owner.halts);
}

#[tokio::test]
async fn a_clock_failure_while_recording_a_control_is_returned_not_silently_dropped() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let target = of_task(1);
    let aimed = owner.aim(&target, super::Reach::CrewAndReviewers).unwrap();
    daemon.clock.advance(time::Duration::days(-1_000_000));

    let result = owner
        .record_control(&Client::Cli, ControlAction::Pause, &target, &aimed, &[task(1)])
        .await;

    assert!(matches!(result, Err(super::super::OwnerError::Clock(_))), "{result:?}");
}

#[tokio::test]
async fn a_pending_stop_overrules_an_already_classified_no_status_end() {
    use agent_core::decide::outcome::{Classified, ExitStatus, RunFinish, StoppedBy};
    use agent_runtime::run::{FinishedRun, Progress};

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .member_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    owner
        .member_mut(&task(1))
        .unwrap()
        .1
        .begin_run(crate::fixtures::run(1), crate::fixtures::at(0), None)
        .unwrap();
    owner.halts.insert(task(1), crate::daemon::control::Halt::Stop);
    let run = FinishedRun {
        classified: Classified {
            end: RunEnd::NoStatus { exit_code: Some(0) },
            pause: None,
        },
        finish: RunFinish {
            exit: ExitStatus::Code(0),
            stopped_by: StoppedBy::Nobody,
        },
        session: None,
        final_message: None,
        progress: Progress::Made,
        used_tool: true,
    };

    owner.finished(&task(1), run).await.unwrap();

    assert_eq!(last_end(&owner.parts.state, 1), RunEnd::Stopped);
    assert_eq!(status(&owner.parts.state, 1), TaskStatus::Stopped);
    assert!(owner.reasons.is_empty());
}

/// A run that reported `STATUS: FAILED` without calling a tool step — the opposite value of the used-tool initializer,
/// `false` — is retried once in a new session at the owner boundary: the task is queued, nobody is told, and the
/// renewal marks the run that follows as already retried.
#[tokio::test]
async fn a_run_that_reported_failed_without_a_tool_is_retried() {
    use agent_core::decide::outcome::{Classified, ExitStatus, RunFinish, StoppedBy};
    use agent_runtime::run::{FinishedRun, Progress};

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .member_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    owner
        .member_mut(&task(1))
        .unwrap()
        .1
        .begin_run(crate::fixtures::run(1), crate::fixtures::at(0), None)
        .unwrap();
    let run = FinishedRun {
        classified: Classified {
            end: RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
            pause: None,
        },
        finish: RunFinish {
            exit: ExitStatus::Code(0),
            stopped_by: StoppedBy::Nobody,
        },
        session: None,
        final_message: None,
        progress: Progress::Made,
        used_tool: false,
    };

    owner.finished(&task(1), run).await.unwrap();

    assert_eq!(status(&owner.parts.state, 1), TaskStatus::Queued);
    assert!(owner.reasons.is_empty(), "a retry tells nobody: {:?}", owner.reasons);
    let renewals = owner
        .parts
        .state
        .find_task(&task(1))
        .unwrap()
        .member
        .renewals()
        .unwrap();
    assert_eq!(renewals.reason(), agent_core::decide::ladder::Trouble::NoToolCall);
}

/// A failure that did not report `STATUS: FAILED` is never retried at the owner boundary, even when the run called no
/// tool on a fresh, not-yet-retried session: the decision gets the run's real end, not a fabricated one.
#[tokio::test]
async fn a_failure_that_did_not_report_failed_is_not_retried() {
    use crate::daemon::notice::Notice;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let notice = Notice::Failed {
        message: "I could not do it.".to_owned(),
    };

    let (status, told) = owner
        .settle_failed_without_tool(
            &task(1),
            &RunEnd::NoStatus { exit_code: Some(1) },
            false,
            crate::fixtures::at(0),
            notice,
        )
        .unwrap();

    assert_eq!(status, TaskStatus::Failed);
    assert!(told.is_some(), "the human is told of a real failure");
}

/// A second run that reported `STATUS: FAILED` without calling a tool — the task was already retried once for a no-tool
/// failure — fails the task with the diagnostic that names the no-tool runs, not the generic failure notice.
#[tokio::test]
async fn a_failed_run_without_a_tool_that_was_already_retried_tells_the_named_reason() {
    use crate::daemon::notice::Notice;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .member_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    owner
        .member_mut(&task(1))
        .unwrap()
        .1
        .begin_run(crate::fixtures::run(1), crate::fixtures::at(0), None)
        .unwrap();
    // run 1 reported FAILED without a tool: the task was started anew once, its one retry.
    owner
        .member_mut(&task(1))
        .unwrap()
        .1
        .end_run(
            crate::fixtures::at(1),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
        )
        .unwrap();
    owner
        .parts
        .state
        .renew_task(
            &task(1),
            agent_core::decide::ladder::Trouble::NoToolCall,
            crate::fixtures::at(2),
        )
        .unwrap();
    // The retried run 2 began and reported FAILED without a tool: it is the immediate run of the renewal, the one this
    // settle ends.
    owner
        .member_mut(&task(1))
        .unwrap()
        .1
        .begin_run(crate::fixtures::run(2), crate::fixtures::at(3), None)
        .unwrap();
    owner
        .member_mut(&task(1))
        .unwrap()
        .1
        .end_run(
            crate::fixtures::at(4),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
        )
        .unwrap();
    let notice = Notice::Failed {
        message: "I could not do it.".to_owned(),
    };

    let (status, told) = owner
        .settle_failed_without_tool(
            &task(1),
            &RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
            false,
            crate::fixtures::at(4),
            notice,
        )
        .unwrap();

    assert_eq!(status, TaskStatus::Failed);
    assert!(
        matches!(told.as_ref(), Some(Notice::FailedNoTool { .. })),
        "the human is told the no-tool reason, not a generic failure: {told:?}"
    );
}

/// A first FAILED run whose hosted bus never started had no tool, and a retry would repeat it without one: the human is
/// told at once with the no-tools notice, and the run is not queued for a retry.
#[tokio::test]
async fn a_first_failed_run_whose_bus_did_not_start_is_told_at_once_and_not_retried() {
    use crate::daemon::notice::Notice;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut member = owner.member_mut(&task(1)).unwrap().1;
    member.transition(TaskStatus::Running).unwrap();
    member
        .begin_run(crate::fixtures::run(1), crate::fixtures::at(0), None)
        .unwrap();
    member
        .end_run(
            crate::fixtures::at(1),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
        )
        .unwrap();
    crate::daemon::bus_host::record_failure(&owner.bus_host_failures, &task(1));
    let notice = Notice::Failed {
        message: "I could not do it.".to_owned(),
    };

    let (status, told) = owner
        .settle_failed_without_tool(
            &task(1),
            &RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
            false,
            crate::fixtures::at(1),
            notice,
        )
        .unwrap();

    assert_eq!(status, TaskStatus::Failed);
    assert!(
        matches!(&told, Some(Notice::BusNotStarted { message }) if message == "I could not do it."),
        "the human is told that the bus did not start, at once: {told:?}"
    );
    assert!(
        owner.member_mut(&task(1)).unwrap().1.renewals().is_none(),
        "a run without its bus is not retried"
    );
}

/// The run-end reaction itself, given a first FAILED run whose hosted bus never started, tells the human once with the
/// no-tools notice that names the bus, and queues no retry: a retry would repeat the run without its bus.
#[tokio::test]
async fn a_run_end_whose_bus_did_not_start_sends_one_no_tool_notice_and_no_retry() {
    use crate::daemon::notice::Notice;
    use crate::daemon::settle::Settled;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut member = owner.member_mut(&task(1)).unwrap().1;
    member.transition(TaskStatus::Running).unwrap();
    member
        .begin_run(crate::fixtures::run(1), crate::fixtures::at(0), None)
        .unwrap();
    member
        .end_run(
            crate::fixtures::at(1),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
        )
        .unwrap();
    crate::daemon::bus_host::record_failure(&owner.bus_host_failures, &task(1));
    let located = owner.locate(&task(1)).unwrap();
    let mut events = Vec::new();

    let (status, told) = owner
        .settled_status(
            super::super::Ended {
                task: &task(1),
                located: &located,
                now: crate::fixtures::at(1),
                settled: Settled::Failed(Notice::Failed {
                    message: "I could not do it.".to_owned(),
                }),
                progress: agent_runtime::run::Progress::Nothing,
                end: RunEnd::Reported {
                    outcome: agent_core::status::RunOutcome::Failed,
                },
                used_tool: false,
            },
            &mut events,
        )
        .await
        .unwrap();

    assert_eq!(status, TaskStatus::Failed);
    assert!(
        matches!(&told, Some(Notice::BusNotStarted { message }) if message == "I could not do it."),
        "the human is told once, with the no-tools notice that names the bus: {told:?}"
    );
    assert!(
        owner.member_mut(&task(1)).unwrap().1.renewals().is_none(),
        "no RunNoToolRetry: a run without its bus is not renewed"
    );
}

/// A run that reports `STATUS: SLEEPING` without a tool call, in a run whose hosted bus never started, keeps its own
/// status and tells the human the bus is the cause, with the no-tools notice that names it.
#[tokio::test]
async fn a_sleeping_run_whose_bus_did_not_start_tells_the_human_the_bus_cause() {
    use crate::daemon::notice::Notice;
    use crate::daemon::settle::Settled;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut member = owner.member_mut(&task(1)).unwrap().1;
    member.transition(TaskStatus::Running).unwrap();
    member
        .begin_run(crate::fixtures::run(1), crate::fixtures::at(0), None)
        .unwrap();
    member
        .end_run(
            crate::fixtures::at(1),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Sleeping,
            },
        )
        .unwrap();
    crate::daemon::bus_host::record_failure(&owner.bus_host_failures, &task(1));
    let located = owner.locate(&task(1)).unwrap();
    let mut events = Vec::new();

    let (status, told) = owner
        .settled_status(
            super::super::Ended {
                task: &task(1),
                located: &located,
                now: crate::fixtures::at(1),
                settled: Settled::Status(TaskStatus::Waiting),
                progress: agent_runtime::run::Progress::Nothing,
                end: RunEnd::Reported {
                    outcome: agent_core::status::RunOutcome::Sleeping,
                },
                used_tool: false,
            },
            &mut events,
        )
        .await
        .unwrap();

    assert_eq!(status, TaskStatus::Waiting, "the run's own status is kept");
    assert!(
        matches!(&told, Some(Notice::BusNotStarted { .. })),
        "the human is told that the bus did not start, although the run slept: {told:?}"
    );
}

/// A sleeping run whose bus did not start is told once: a later sleeping end of the same bus failure is not told again,
/// a run whose bus started tells nothing, and the next failure of the bus is told once more.
#[tokio::test]
async fn a_sleeping_run_whose_bus_did_not_start_is_told_once_until_the_bus_starts() {
    use crate::daemon::notice::Notice;
    use crate::daemon::settle::Settled;

    /// Settles a sleeping end of task 1 and returns what the human is told of it.
    async fn sleeping_end_told(owner: &mut super::super::Owner) -> Option<Notice> {
        let located = owner.locate(&task(1)).unwrap();
        let mut events = Vec::new();
        let (_, told) = owner
            .settled_status(
                super::super::Ended {
                    task: &task(1),
                    located: &located,
                    now: crate::fixtures::at(1),
                    settled: Settled::Status(TaskStatus::Waiting),
                    progress: agent_runtime::run::Progress::Nothing,
                    end: RunEnd::Reported {
                        outcome: agent_core::status::RunOutcome::Sleeping,
                    },
                    used_tool: false,
                },
                &mut events,
            )
            .await
            .unwrap();
        told
    }

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut member = owner.member_mut(&task(1)).unwrap().1;
    member.transition(TaskStatus::Running).unwrap();
    member
        .begin_run(crate::fixtures::run(1), crate::fixtures::at(0), None)
        .unwrap();
    member
        .end_run(
            crate::fixtures::at(1),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Sleeping,
            },
        )
        .unwrap();
    crate::daemon::bus_host::record_failure(&owner.bus_host_failures, &task(1));
    assert!(
        matches!(sleeping_end_told(&mut owner).await, Some(Notice::BusNotStarted { .. })),
        "the first sleeping end is told the bus cause"
    );
    assert!(
        sleeping_end_told(&mut owner).await.is_none(),
        "a second sleeping end of the same bus failure is not told again"
    );
    crate::daemon::bus_host::forget_failure(&owner.bus_host_failures, &task(1));
    assert!(
        sleeping_end_told(&mut owner).await.is_none(),
        "a run whose bus started tells nothing about the bus"
    );
    crate::daemon::bus_host::record_failure(&owner.bus_host_failures, &task(1));
    assert!(
        matches!(sleeping_end_told(&mut owner).await, Some(Notice::BusNotStarted { .. })),
        "a new failure of the bus is told once more"
    );
}

/// A run whose bus works and that uses a tool clears the memory of an earlier bus failure, so the next failure of the
/// bus of a sleeping run is told to the human once more.
#[tokio::test]
async fn a_run_with_a_working_bus_that_used_a_tool_tells_the_next_bus_failure_once() {
    use crate::daemon::notice::Notice;
    use crate::daemon::settle::Settled;

    /// Settles a sleeping end of task 1 with the given tool use and returns what the human is told of it.
    async fn sleeping_end_told(owner: &mut super::super::Owner, used_tool: bool) -> Option<Notice> {
        let located = owner.locate(&task(1)).unwrap();
        let mut events = Vec::new();
        let (_, told) = owner
            .settled_status(
                super::super::Ended {
                    task: &task(1),
                    located: &located,
                    now: crate::fixtures::at(1),
                    settled: Settled::Status(TaskStatus::Waiting),
                    progress: agent_runtime::run::Progress::Nothing,
                    end: RunEnd::Reported {
                        outcome: agent_core::status::RunOutcome::Sleeping,
                    },
                    used_tool,
                },
                &mut events,
            )
            .await
            .unwrap();
        told
    }

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut member = owner.member_mut(&task(1)).unwrap().1;
    member.transition(TaskStatus::Running).unwrap();
    member
        .begin_run(crate::fixtures::run(1), crate::fixtures::at(0), None)
        .unwrap();
    member
        .end_run(
            crate::fixtures::at(1),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Sleeping,
            },
        )
        .unwrap();
    crate::daemon::bus_host::record_failure(&owner.bus_host_failures, &task(1));
    assert!(
        matches!(
            sleeping_end_told(&mut owner, false).await,
            Some(Notice::BusNotStarted { .. })
        ),
        "the first failure is told"
    );
    crate::daemon::bus_host::forget_failure(&owner.bus_host_failures, &task(1));
    assert!(
        sleeping_end_told(&mut owner, true).await.is_none(),
        "a run whose bus works and that used a tool tells nothing about the bus"
    );
    crate::daemon::bus_host::record_failure(&owner.bus_host_failures, &task(1));
    assert!(
        matches!(
            sleeping_end_told(&mut owner, false).await,
            Some(Notice::BusNotStarted { .. })
        ),
        "the next failure of the bus is told once more, after a run that used a tool with its bus working"
    );
}

/// A later independent new session of the task — begun for another trouble after the one no-tool retry was used — has
/// the retry again: the durable marker is the reason of the last renewal, so the first failed run without a tool of
/// that new session is retried once, as the brief requires, and the renewal of that retry marks it again.
#[tokio::test]
async fn a_first_no_tool_failure_of_a_later_independent_session_is_retried_once() {
    use crate::daemon::notice::Notice;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    // run 1 reported FAILED without a tool: the task is started anew once, its one retry.
    let mut member = owner.member_mut(&task(1)).unwrap().1;
    member.transition(TaskStatus::Running).unwrap();
    member
        .begin_run(crate::fixtures::run(1), crate::fixtures::at(0), None)
        .unwrap();
    member
        .end_run(
            crate::fixtures::at(1),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
        )
        .unwrap();
    owner
        .parts
        .state
        .renew_task(
            &task(1),
            agent_core::decide::ladder::Trouble::NoToolCall,
            crate::fixtures::at(2),
        )
        .unwrap();
    // run 2, the retried run, ends hung; the ladder starts the task anew for the hang.
    let mut member = owner.member_mut(&task(1)).unwrap().1;
    member
        .begin_run(crate::fixtures::run(2), crate::fixtures::at(3), None)
        .unwrap();
    member.end_run(crate::fixtures::at(4), RunEnd::Hung).unwrap();
    owner
        .parts
        .state
        .renew_task(
            &task(1),
            agent_core::decide::ladder::Trouble::Hang,
            crate::fixtures::at(5),
        )
        .unwrap();
    // run 3, the first run of that independent new session, reported FAILED without a tool: it is retried once.
    let mut member = owner.member_mut(&task(1)).unwrap().1;
    member
        .begin_run(crate::fixtures::run(3), crate::fixtures::at(6), None)
        .unwrap();
    member
        .end_run(
            crate::fixtures::at(7),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
        )
        .unwrap();
    let notice = Notice::Failed {
        message: "I could not do it.".to_owned(),
    };

    let (status, told) = owner
        .settle_failed_without_tool(
            &task(1),
            &RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
            false,
            crate::fixtures::at(7),
            notice,
        )
        .unwrap();

    assert_eq!(status, TaskStatus::Queued);
    assert!(told.is_none(), "a retry tells nobody: {told:?}");
    // The renewal of the retry is the marker now: the run that follows it cannot be retried again.
    let renewals = owner
        .parts
        .state
        .find_task(&task(1))
        .unwrap()
        .member
        .renewals()
        .unwrap();
    assert_eq!(renewals.used(), 3);
    assert_eq!(renewals.reason(), agent_core::decide::ladder::Trouble::NoToolCall);
}

/// A second failed run without a tool is named on the status line only when its notice is a reported failure: a notice
/// that is not the end of a `STATUS: FAILED` run is told as itself, never as an empty no-tool reason.
#[tokio::test]
async fn a_notice_that_is_not_failed_is_told_as_itself_when_the_no_tool_retry_was_used() {
    use crate::daemon::notice::Notice;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .member_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    owner
        .member_mut(&task(1))
        .unwrap()
        .1
        .begin_run(crate::fixtures::run(1), crate::fixtures::at(0), None)
        .unwrap();
    // run 1 reported FAILED without a tool: the task was started anew once, its one retry.
    owner
        .member_mut(&task(1))
        .unwrap()
        .1
        .end_run(
            crate::fixtures::at(1),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
        )
        .unwrap();
    owner
        .parts
        .state
        .renew_task(
            &task(1),
            agent_core::decide::ladder::Trouble::NoToolCall,
            crate::fixtures::at(2),
        )
        .unwrap();
    // The retried run 2 began and reported FAILED without a tool: it is the immediate run of the renewal, the one this
    // settle ends.
    owner
        .member_mut(&task(1))
        .unwrap()
        .1
        .begin_run(crate::fixtures::run(2), crate::fixtures::at(3), None)
        .unwrap();
    owner
        .member_mut(&task(1))
        .unwrap()
        .1
        .end_run(
            crate::fixtures::at(4),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
        )
        .unwrap();
    let notice = Notice::NoStatus { exit: Some(1) };

    let (status, told) = owner
        .settle_failed_without_tool(
            &task(1),
            &RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
            false,
            crate::fixtures::at(4),
            notice,
        )
        .unwrap();

    assert_eq!(status, TaskStatus::Failed);
    assert_eq!(
        told.as_ref(),
        Some(&Notice::NoStatus { exit: Some(1) }),
        "a notice that is not a reported failure is told as itself: {told:?}"
    );
}

/// A later no-tool FAILED — while the durable marker of the exhausted retry survives — is not the retry: a run that
/// succeeded in between ended the retry's session, so the task fails plainly and the human is told the failure, not
/// the no-tool reason.
#[tokio::test]
async fn a_no_tool_failure_after_a_successful_retry_fails_plainly() {
    use crate::daemon::notice::Notice;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    // run 1 reported FAILED without a tool: the task is started anew once, its one retry.
    let mut member = owner.member_mut(&task(1)).unwrap().1;
    member.transition(TaskStatus::Running).unwrap();
    member
        .begin_run(crate::fixtures::run(1), crate::fixtures::at(0), None)
        .unwrap();
    member
        .end_run(
            crate::fixtures::at(1),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
        )
        .unwrap();
    owner
        .parts
        .state
        .renew_task(
            &task(1),
            agent_core::decide::ladder::Trouble::NoToolCall,
            crate::fixtures::at(2),
        )
        .unwrap();
    // run 2, the retried run, succeeded: the session of the retry is over.
    let mut member = owner.member_mut(&task(1)).unwrap().1;
    member
        .begin_run(crate::fixtures::run(2), crate::fixtures::at(3), None)
        .unwrap();
    member
        .end_run(
            crate::fixtures::at(4),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Done,
            },
        )
        .unwrap();
    // run 3, later, reported FAILED without a tool while the durable marker of the old retry survives.
    let mut member = owner.member_mut(&task(1)).unwrap().1;
    member
        .begin_run(crate::fixtures::run(3), crate::fixtures::at(5), None)
        .unwrap();
    member
        .end_run(
            crate::fixtures::at(6),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
        )
        .unwrap();
    let notice = Notice::Failed {
        message: "I could not do it.".to_owned(),
    };

    let (status, told) = owner
        .settle_failed_without_tool(
            &task(1),
            &RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
            false,
            crate::fixtures::at(6),
            notice,
        )
        .unwrap();

    assert_eq!(status, TaskStatus::Failed);
    assert!(
        matches!(told.as_ref(), Some(Notice::Failed { .. })),
        "a run that is not the retry is told plainly, not as the no-tool reason: {told:?}"
    );
}

/// A first no-tool FAILED of a later independent session — begun after the retried run succeeded — is retried once
/// again: the durable marker bounds the run it renewed, not every later first run of a later session. run 1 (session
/// A) FAILED without a tool and was retried; run 2 (session B), the retried run, succeeded; run 3, the first run of
/// session C, FAILED without a tool: it is sent to a new session, not told as an exhausted retry.
#[tokio::test]
async fn a_first_no_tool_failure_of_a_later_independent_session_after_a_successful_retry_is_retried() {
    use crate::daemon::notice::Notice;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    // run 1 (session A) reported FAILED without a tool: the task is started anew once, its one retry.
    let mut member = owner.member_mut(&task(1)).unwrap().1;
    member.transition(TaskStatus::Running).unwrap();
    member
        .begin_run(
            crate::fixtures::run(1),
            crate::fixtures::at(0),
            Some("ses-a".parse().unwrap()),
        )
        .unwrap();
    member
        .end_run(
            crate::fixtures::at(1),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
        )
        .unwrap();
    owner
        .parts
        .state
        .renew_task(
            &task(1),
            agent_core::decide::ladder::Trouble::NoToolCall,
            crate::fixtures::at(2),
        )
        .unwrap();
    // run 2 (session B), the retried run, succeeded.
    let mut member = owner.member_mut(&task(1)).unwrap().1;
    member
        .begin_run(
            crate::fixtures::run(2),
            crate::fixtures::at(3),
            Some("ses-b".parse().unwrap()),
        )
        .unwrap();
    member
        .end_run(
            crate::fixtures::at(4),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Done,
            },
        )
        .unwrap();
    // run 3, the first run of independent session C, reported FAILED without a tool.
    let mut member = owner.member_mut(&task(1)).unwrap().1;
    member
        .begin_run(
            crate::fixtures::run(3),
            crate::fixtures::at(5),
            Some("ses-c".parse().unwrap()),
        )
        .unwrap();
    member
        .end_run(
            crate::fixtures::at(6),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
        )
        .unwrap();
    let notice = Notice::Failed {
        message: "I could not do it.".to_owned(),
    };

    let (status, told) = owner
        .settle_failed_without_tool(
            &task(1),
            &RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
            false,
            crate::fixtures::at(6),
            notice,
        )
        .unwrap();

    assert_eq!(status, TaskStatus::Queued);
    assert!(told.is_none(), "a retry tells nobody: {told:?}");
    // The renewal of the retry is the marker now: the run that follows it cannot be retried again.
    let renewals = owner
        .parts
        .state
        .find_task(&task(1))
        .unwrap()
        .member
        .renewals()
        .unwrap();
    assert_eq!(renewals.used(), 2);
    assert_eq!(renewals.reason(), agent_core::decide::ladder::Trouble::NoToolCall);
}

/// The same retry of a later independent session survives a restart of the daemon: the durable marker is read back
/// from the state, and the first no-tool FAILED of a session begun after the retried run succeeded is retried once.
#[tokio::test]
async fn the_retry_of_a_later_independent_session_survives_a_restart() {
    use crate::daemon::notice::Notice;

    // The state the daemon wrote before a restart: run 1 (session A) FAILED without a tool, the task was renewed once
    // for it, and run 2 (session B), the retried run, succeeded.
    let mut state = solo_state();
    {
        let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member
            .begin_run(
                crate::fixtures::run(1),
                crate::fixtures::at(0),
                Some("ses-a".parse().unwrap()),
            )
            .unwrap();
        member
            .end_run(
                crate::fixtures::at(1),
                RunEnd::Reported {
                    outcome: agent_core::status::RunOutcome::Failed,
                },
            )
            .unwrap();
    }
    state
        .renew_task(
            &task(1),
            agent_core::decide::ladder::Trouble::NoToolCall,
            crate::fixtures::at(2),
        )
        .unwrap();
    {
        let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
        member
            .begin_run(
                crate::fixtures::run(2),
                crate::fixtures::at(3),
                Some("ses-b".parse().unwrap()),
            )
            .unwrap();
        member
            .end_run(
                crate::fixtures::at(4),
                RunEnd::Reported {
                    outcome: agent_core::status::RunOutcome::Done,
                },
            )
            .unwrap();
    }
    // A fresh daemon reads that state, as after a restart: run 3, the first run of independent session C, FAILED
    // without a tool.
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut member = owner.member_mut(&task(1)).unwrap().1;
    member
        .begin_run(
            crate::fixtures::run(3),
            crate::fixtures::at(5),
            Some("ses-c".parse().unwrap()),
        )
        .unwrap();
    member
        .end_run(
            crate::fixtures::at(6),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
        )
        .unwrap();
    let notice = Notice::Failed {
        message: "I could not do it.".to_owned(),
    };

    let (status, told) = owner
        .settle_failed_without_tool(
            &task(1),
            &RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Failed,
            },
            false,
            crate::fixtures::at(6),
            notice,
        )
        .unwrap();

    assert_eq!(status, TaskStatus::Queued);
    assert!(told.is_none(), "a retry tells nobody: {told:?}");
}

#[tokio::test]
async fn team_stop_and_resume_skip_finished_reviewers_and_lead_taken_members() {
    let mut state = reviewed_pair_state();
    // Member 2 was closed as taken over by its lead (`released_to_lead`).
    {
        let (_, mut member) = state.find_task_mut(&task(2)).unwrap();
        member.transition(TaskStatus::Stopped).unwrap();
        member.release_to_lead(crate::fixtures::at(10));
    }
    // Reviewer 3 finished its review (`Waiting`, no review asked).
    {
        let (_, mut reviewer) = state.find_task_mut(&task(3)).unwrap();
        reviewer.transition(TaskStatus::Running).unwrap();
        reviewer.transition(TaskStatus::Waiting).unwrap();
    }

    let mut daemon = Daemon::new(&state, None);
    daemon.scenario(1, "busy");
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Running).await;

    let stopped = daemon
        .ask(control(ControlAction::Stop, Target::Team(team_id(0))))
        .await
        .unwrap();
    assert_eq!(
        stopped,
        Reply::Applied {
            tasks: vec![task(1)],
            entry: None,
        }
    );

    daemon.scenario(1, "busy");
    let resumed = daemon
        .ask(control(ControlAction::Resume, Target::Team(team_id(0))))
        .await
        .unwrap();
    assert_eq!(
        resumed,
        Reply::Applied {
            tasks: vec![task(1)],
            entry: None,
        }
    );

    let after = daemon.state();
    assert_eq!(status(&after, 2), TaskStatus::Stopped);
    assert_eq!(status(&after, 3), TaskStatus::Waiting);
    daemon.stop().await.unwrap();
}

/// The tasks `agent stop <team>` and `agent resume <team>` reach in `state`, and those `agent say <team>` reaches.
async fn reached_by_team_controls(state: &State) -> (Vec<agent_core::ids::TaskId>, Vec<agent_core::ids::TaskId>) {
    let daemon = Daemon::new(state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    let reached = |reach| {
        owner
            .aim(&Target::Team(team_id(0)), reach)
            .unwrap()
            .into_iter()
            .map(|aimed| aimed.task)
            .collect::<Vec<_>>()
    };
    (reached(super::Reach::CrewAndReviewers), reached(super::Reach::Crew))
}

// Rule (3.1 R2): a member whose work the ladder gave to its lead is not reached by a team stop or resume; a say still
// reaches it.
#[tokio::test]
async fn team_stop_and_resume_skip_a_member_given_to_its_lead() {
    let mut state = crate::fixtures::team_state();
    {
        let (_, mut member) = state.find_task_mut(&task(2)).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member
            .begin_run(crate::fixtures::run(1), crate::fixtures::at(0), None)
            .unwrap();
        member
            .end_run(crate::fixtures::at(1), RunEnd::NoStatus { exit_code: Some(0) })
            .unwrap();
        member.transition(TaskStatus::Waiting).unwrap();
    }
    let (before, _) = reached_by_team_controls(&state).await;
    state
        .owe_lead(
            &task(2),
            agent_core::decide::ladder::Trouble::NoStatus,
            crate::fixtures::at(55),
        )
        .unwrap();
    state.lead_told(&task(2)).unwrap();
    let member = state.find_task(&task(2)).unwrap().member;
    assert!(member.given_to_lead() && !member.released_to_lead());

    let (after, said) = reached_by_team_controls(&state).await;

    assert!(before.contains(&task(2)), "{before:?}");
    let expected: Vec<_> = before.into_iter().filter(|reached| *reached != task(2)).collect();
    assert_eq!(after, expected);
    assert!(said.contains(&task(2)), "{said:?}");
}

// Rule (3.1 R2): a reviewer with no review asked is reached by a team stop or resume while it is queued or running, and
// not once its run ended.
#[tokio::test]
async fn team_stop_and_resume_reach_a_queued_reviewer_without_a_review() {
    let mut state = crate::fixtures::team_state();
    assert_eq!(state.find_task(&task(4)).unwrap().member.status(), TaskStatus::Queued);

    let (queued, _) = reached_by_team_controls(&state).await;
    {
        let (_, mut reviewer) = state.find_task_mut(&task(4)).unwrap();
        reviewer.transition(TaskStatus::Running).unwrap();
        reviewer.transition(TaskStatus::Waiting).unwrap();
    }
    let (finished, _) = reached_by_team_controls(&state).await;

    assert!(queued.contains(&task(4)), "{queued:?}");
    assert!(!finished.contains(&task(4)), "{finished:?}");
}

// Rule (3.1 R2): a stopped reviewer whose review is asked is reached by a team resume; without the asked review it is not.
#[tokio::test]
async fn team_resume_reaches_a_stopped_reviewer_whose_review_is_asked() {
    use agent_core::state::ItemPhase;

    let mut state = crate::fixtures::team_state();
    {
        let (_, mut reviewer) = state.find_task_mut(&task(4)).unwrap();
        reviewer.transition(TaskStatus::Running).unwrap();
        reviewer.transition(TaskStatus::Stopped).unwrap();
    }
    let (not_asked, _) = reached_by_team_controls(&state).await;
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.open_round(
            "round-20261128-000000-xy12".parse().unwrap(),
            Some("1.2".parse().unwrap()),
            crate::fixtures::at(5),
        )
        .unwrap();
        let mut item = team.item_mut("1.2".parse().unwrap()).unwrap();
        item.advance(ItemPhase::InProgress {
            assignee: "claude-1".parse().unwrap(),
            branch: crate::fixtures::pr(5).branch,
        })
        .unwrap();
        item.advance(ItemPhase::InReview {
            pr: crate::fixtures::pr(5),
            reviews: Vec::new(),
        })
        .unwrap();
        item.ask_reviews(vec![crate::fixtures::review("inv-codex", 4)]).unwrap();
    }

    let (asked, _) = reached_by_team_controls(&state).await;

    assert!(!not_asked.contains(&task(4)), "{not_asked:?}");
    assert!(asked.contains(&task(4)), "{asked:?}");
}

#[tokio::test]
async fn recipient_of_addresses_job_tasks_by_task_and_crew_tasks_by_team() {
    use agent_core::kinds::Role;
    use agent_runtime::agentbus::Recipient;

    let mut state = reviewed_pair_state();
    state
        .add_reviewer(
            &team_id(0),
            crate::fixtures::member(4, crate::fixtures::investigator("inv-2")).with_role(Role::Investigator),
        )
        .unwrap();
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    let (owner, _sinks) = daemon.bare_owner().await;

    assert_eq!(
        owner.recipient_of(&task(1)).unwrap(),
        Recipient::Member {
            agent: "claude-1".parse().unwrap(),
            team: team_id(0),
        }
    );
    assert_eq!(
        owner.recipient_of(&task(2)).unwrap(),
        Recipient::Member {
            agent: "claude-2".parse().unwrap(),
            team: team_id(0),
        }
    );
    assert_eq!(
        owner.recipient_of(&task(3)).unwrap(),
        Recipient::Task {
            agent: "inv-1".parse().unwrap(),
            task: task(3),
        }
    );
    assert_eq!(
        owner.recipient_of(&task(4)).unwrap(),
        Recipient::Task {
            agent: "inv-2".parse().unwrap(),
            task: task(4),
        }
    );
}

#[tokio::test]
async fn human_stop_sets_idle_stopped_human_and_resume_clears_it() {
    use agent_core::state::{IdleCause, StopCause};

    let mut daemon = running().await;

    daemon
        .ask(Command::Stop(ControlRequest { target: of_task(1) }))
        .await
        .unwrap();
    daemon.status_is(1, TaskStatus::Stopped).await;
    assert_eq!(
        daemon.state().find_task(&task(1)).unwrap().member.idle(),
        Some(IdleCause::Stopped(StopCause::Human))
    );

    daemon
        .ask(Command::Resume(ControlRequest { target: of_task(1) }))
        .await
        .unwrap();
    daemon.status_is(1, TaskStatus::Running).await;
    assert_eq!(daemon.state().find_task(&task(1)).unwrap().member.idle(), None);
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn a_run_control_records_the_decider() {
    use agent_core::decide::control::DecidedBy;
    use agent_core::history::MaxTextBytes;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Setup, TracingReporter};
    use std::sync::Arc;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let started = History::start(
        HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    owner = owner.with_history(started.history.clone());
    let decider = DecidedBy::Run { task: task(1) };
    let reply = owner
        .control_request(&Client::Cli, Steer::Stop, &of_task(1), decider.clone())
        .await
        .unwrap();
    assert!(reply.is_ok(), "{reply:?}");
    started.writer.close().unwrap();

    let connection = rusqlite::Connection::open(daemon.home.history_file()).unwrap();
    let payload: String = connection
        .query_row(
            "SELECT payload FROM history_records WHERE kind = 'controlled'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let event: serde_json::Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(event["decided_by"], serde_json::to_value(&decider).unwrap());
}

#[tokio::test]
async fn a_run_authority_request_through_dispatch_records_the_decider() {
    use agent_core::decide::control::{Authority, DecidedBy};
    use agent_core::history::MaxTextBytes;
    use agent_core::ids::RunId;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Setup, TracingReporter};
    use std::sync::Arc;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let started = History::start(
        HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    owner = owner.with_history(started.history.clone());
    let decider = DecidedBy::Run { task: task(1) };
    let authority = Authority::Run {
        task: task(1),
        run: "run-20261224-070000-abcd".parse::<RunId>().unwrap(),
    };
    let (reply, answer) = tokio::sync::oneshot::channel();
    owner
        .handle(super::super::Message::Request {
            client: Client::Cli,
            command: control(ControlAction::Stop, of_task(1)),
            authority,
            reply,
        })
        .await
        .unwrap();
    let Ok(_) = answer.await.unwrap() else {
        panic!("the stop must be applied");
    };
    started.writer.close().unwrap();

    let connection = rusqlite::Connection::open(daemon.home.history_file()).unwrap();
    let payload: String = connection
        .query_row(
            "SELECT payload FROM history_records WHERE kind = 'controlled'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let event: serde_json::Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(event["decided_by"], serde_json::to_value(&decider).unwrap());
}

#[tokio::test]
async fn a_run_authority_stop_through_dispatch_records_the_decider() {
    use agent_core::decide::control::{Authority, DecidedBy};
    use agent_core::history::MaxTextBytes;
    use agent_core::ids::RunId;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Setup, TracingReporter};
    use std::sync::Arc;

    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let started = History::start(
        HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    owner = owner.with_history(started.history.clone());
    let decider = DecidedBy::Run { task: task(1) };
    let authority = Authority::Run {
        task: task(1),
        run: "run-20261224-070000-abcd".parse::<RunId>().unwrap(),
    };
    let (reply, answer) = tokio::sync::oneshot::channel();
    owner
        .handle(super::super::Message::Stop {
            client: Client::Cli,
            request: ControlRequest { target: of_task(1) },
            authority,
            reply,
        })
        .await
        .unwrap();
    let Ok((_reply, _)) = answer.await.unwrap() else {
        panic!("the stop must be applied");
    };
    started.writer.close().unwrap();

    let connection = rusqlite::Connection::open(daemon.home.history_file()).unwrap();
    let payload: String = connection
        .query_row(
            "SELECT payload FROM history_records WHERE kind = 'controlled'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let event: serde_json::Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(event["decided_by"], serde_json::to_value(&decider).unwrap());
}

#[tokio::test]
async fn a_supervisor_notice_cannot_take_the_slots_reserved_for_task_notifications() {
    use crate::daemon::notifier;
    use agent_core::decide::control::DecidedBy;
    use agent_core::protocol::NotifyRequest;

    let daemon = Daemon::new(&solo_state(), Some(agentbus_binary()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let (sender, mut deliveries) = tokio::sync::mpsc::channel(notifier::QUEUE);
    owner.parts.notices = sender;
    let at = agent_core::state::Timestamp::now(&owner.parts.clock).unwrap();
    for _ in 0..notifier::QUEUE - 1 {
        owner
            .parts
            .notices
            .try_send(notifier::Delivery {
                at,
                rounds: Vec::new(),
                subject: notifier::DeliverySubject::Supervisor,
                notification: agent_runtime::notify::Notification::new("filler", "body").unwrap(),
            })
            .unwrap();
    }

    let refusal = owner
        .notify_command(
            NotifyRequest {
                title: "A report".to_owned(),
                text: "ok".to_owned(),
            },
            DecidedBy::Supervisor {
                name: "alpha".parse().unwrap(),
            },
        )
        .unwrap()
        .unwrap_err();
    assert_eq!(refusal.kind, FailureKind::Refused, "{refusal:?}");
    assert_eq!(
        owner.parts.notices.capacity(),
        1,
        "the refused notice leaves the reserved slot free"
    );

    owner
        .parts
        .notices
        .try_send(notifier::Delivery {
            at,
            rounds: Vec::new(),
            subject: notifier::DeliverySubject::Task {
                team: team_id(1),
                task: task(1),
            },
            notification: agent_runtime::notify::Notification::new("A task notice", "body").unwrap(),
        })
        .expect("a task notification still has the reserved slot");
    for _ in 0..notifier::QUEUE - 1 {
        deliveries.try_recv().unwrap();
    }
    let last = deliveries.try_recv().unwrap();
    assert!(matches!(
        last.subject,
        notifier::DeliverySubject::Task { task: ref queued_task, .. } if *queued_task == task(1)
    ));
}
