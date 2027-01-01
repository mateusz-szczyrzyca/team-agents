//! A worker run that lasts past `[workers] seconds` is stopped by the team look and logs its cause; a limit of zero
//! stops nothing.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::num::NonZeroU64;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_core::ids::{RoundId, TaskId};
use agent_core::protocol::ControlRequest;
use agent_core::protocol::Reply;
use agent_core::protocol::{Client, FailureKind, Target};
use agent_core::state::{RoundEnd, State, StopCause};
use agent_core::status::TaskStatus;
use agent_runtime::agentbus::{DelegationRequest, DelegationStatus, RequestId};
use agent_runtime::run::RunVerdict;
use tracing_subscriber::layer::SubscriberExt;

use crate::daemon::control::Steer;
use crate::daemon::owner::Owner;
use crate::daemon::owner::fixture::{Daemon, pair_state};
use crate::fixtures::{at, repo, task, team_id};

/// The longest any wait of these tests lasts.
const PATIENCE: Duration = Duration::from_secs(30);

/// Structured events produced while a test drives the owner.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Events {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        #[derive(Default)]
        struct Fields(BTreeMap<String, String>);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.insert(field.name().to_owned(), format!("{value:?}"));
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.insert(field.name().to_owned(), value.to_owned());
            }
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        self.0.lock().unwrap().push(fields.0);
    }
}

impl Events {
    /// The records of the log event `name` seen so far, each with its fields.
    fn named(&self, name: &str) -> Vec<BTreeMap<String, String>> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|fields| fields.get("event").map(String::as_str) == Some(name))
            .cloned()
            .collect()
    }
}

/// The itemless round that keeps the requester's pool request admitted.
fn round() -> RoundId {
    "round-20261111-153001-q1w2".parse().unwrap()
}

/// A stopped coordinator and member with one open or abandoned round.
fn state(open: bool) -> State {
    let mut state = pair_state();
    state.open_round(&team_id(0), round(), None, at(1)).unwrap();
    if !open {
        state.close_round(&round(), at(2), RoundEnd::Abandoned).unwrap();
    }
    state
}

/// Runs a git command in the requester's repository and checks its exit status.
fn git(path: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

/// Writes the stand-in bus script that keeps one recovery-enabled request and records what the daemon asks it.
fn write_bus(scripts: &Path, worktree: &Path, from_task: &TaskId, from: &str) {
    let bus = scripts.join("agentbus");
    std::fs::write(scripts.join("worktree"), worktree.to_str().unwrap()).unwrap();
    std::fs::write(scripts.join("from_task"), from_task.as_str()).unwrap();
    std::fs::write(scripts.join("from"), from).unwrap();
    let script = r#"#!/bin/sh
dir=$(dirname "$0")
status_of() { if [ -f "$dir/status" ]; then cat "$dir/status"; else printf 'queued'; fi; }
worker_json() { if [ -s "$dir/worker" ]; then printf '"%s"' "$(cat "$dir/worker")"; else printf 'null'; fi; }
task_json() { if [ -s "$dir/task" ]; then printf '"%s"' "$(cat "$dir/task")"; else printf 'null'; fi; }
print_request() {
  status=$(status_of)
  worker=$(worker_json)
  task=$(task_json)
  printf '{"id":1,"from":"%s","from_task":"%s","repo":"team-agents","branch":"main","worktree":"%s","request":"Inspect the files","context":"","status":"%s","worker":%s,"helper_task":%s,"summary":"","recovery":true,"step":"1.1","files":[]}\n' \
    "$(cat "$dir/from")" "$(cat "$dir/from_task")" "$(cat "$dir/worktree")" "$status" "$worker" "$task"
}
cmd=$1
shift
case "$cmd" in
  helper-get) print_request ;;
  helper-next)
    if [ "$(status_of)" = queued ]; then print_request; fi
    ;;
  helper-list)
    status=$(status_of)
    worker=$(worker_json)
    printf '[{"id":1,"from":"%s","from_task":"%s","repo":"team-agents","branch":"main","status":"%s","worker":%s,"requires":[],"step":"1.1","request":"Inspect the files"}]\n' \
      "$(cat "$dir/from")" "$(cat "$dir/from_task")" "$status" "$worker"
    ;;
  helper-owned)
    input=
    while [ $# -gt 0 ]; do
      if [ "$1" = --input ]; then shift; input=$1; fi
      shift
    done
    printf '%s\n' "$input" >> "$dir/owned.log"
    action=$(printf '%s' "$input" | sed -n 's/.*"action":"\([^"]*\)".*/\1/p')
    case "$action" in
      start)
        printf '%s' "$(printf '%s' "$input" | sed -n 's/.*"worker":"\([^"]*\)".*/\1/p')" > "$dir/worker"
        printf '%s' "$(printf '%s' "$input" | sed -n 's/.*"task":"\([^"]*\)".*/\1/p')" > "$dir/task"
        printf '%s' "$(printf '%s' "$input" | sed -n 's/.*"run":"\([^"]*\)".*/\1/p')" > "$dir/run"
        printf 'running' > "$dir/status"
        printf '"applied"\n'
        ;;
      retry)
        printf 'queued' > "$dir/status"
        : > "$dir/worker"
        : > "$dir/task"
        printf '"applied"\n'
        ;;
      settle)
        printf '%s' "$(printf '%s' "$input" | sed -n 's/.*"status":"\([^"]*\)".*/\1/p')" > "$dir/status"
        printf '"applied"\n'
        ;;
      *) exit 2 ;;
    esac
    ;;
  helper-set)
    printf '%s\n' "$*" >> "$dir/set.log"
    ;;
  helper-dump) printf '[]\n' ;;
  inv-list) printf '[]\n' ;;
  *) exit 3 ;;
esac
"#;
    std::fs::write(&bus, script).unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// An actual repository and held fake worker, with a request from `requester`'s task.
fn fixture(
    requester: u32,
    seconds: u32,
    tries: u32,
    workers: &[&str],
) -> (Daemon, tempfile::TempDir, DelegationRequest) {
    let scripts = tempfile::tempdir().unwrap();
    let bus = scripts.path().join("agentbus");
    let daemon = Daemon::new(&state(true), Some(&bus));
    let mut worker_tables = String::new();
    for name in workers {
        write!(worker_tables, "[agents.{name}]\ncli = \"claude\"\n").unwrap();
    }
    let worker_list: Vec<String> = workers.iter().map(|name| format!("\"{name}\"")).collect();
    let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    std::fs::write(
        daemon.home.config_file(),
        config.replace(
            "[tiers]",
            &format!("{worker_tables}[tiers]\nworkers = [{}]", worker_list.join(", ")),
        ),
    )
    .unwrap();
    daemon.append_config(&format!("[workers]\nseconds = {seconds}\ntries = {tries}\n"));
    let worktree = daemon.scenario(requester, "busy");
    git(&worktree, &["init", "-b", "main"]);
    git(&worktree, &["add", ".fake-scenario"]);
    git(&worktree, &["commit", "-m", "Test repository"]);
    write_bus(
        scripts.path(),
        &worktree,
        &task(requester),
        &format!("claude-{requester}"),
    );
    let request = DelegationRequest {
        id: RequestId::new(NonZeroU64::MIN),
        from: format!("claude-{requester}").parse().unwrap(),
        from_task: task(requester),
        repo: repo(),
        branch: "main".parse().unwrap(),
        worktree,
        request: "Inspect the files".to_owned(),
        context: String::new(),
        status: DelegationStatus::Queued,
        worker: None,
        helper_task: None,
        summary: String::new(),
    };
    (daemon, scripts, request)
}

/// Waits until the stand-in CLI of the pool worker task has written its arguments, so its run is going.
async fn wait_started(daemon: &Daemon, worker_task: &TaskId) {
    let worktree = agent_runtime::request_workspace::worktree_of(&daemon.home, &repo(), worker_task).unwrap();
    let marker = worktree.as_path().join(".fake-args");
    let deadline = Instant::now() + PATIENCE;
    while !marker.exists() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the fake worker to start"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Starts the request on `glm-1` and returns the worker's task.
async fn dispatch(owner: &mut Owner, daemon: &Daemon, request: &DelegationRequest) -> TaskId {
    owner
        .try_dispatch_pool_request(&"glm-1".parse().unwrap(), request)
        .await
        .unwrap();
    let worker_task = owner.serving.keys().next().unwrap().clone();
    wait_started(daemon, &worker_task).await;
    worker_task
}

#[test]
fn worker_seconds_stop_cause_has_its_stable_name() {
    assert_eq!(StopCause::WorkerSeconds.as_str(), "worker_seconds");
    assert_eq!(StopCause::WorkerSeconds.to_string(), "worker_seconds");
}

#[tokio::test]
async fn a_worker_run_past_its_seconds_is_stopped() {
    let (daemon, _scripts, request) = fixture(2, 1, 1, &["glm-1"]);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let worker_task = dispatch(&mut owner, &daemon, &request).await;
    daemon.clock.advance(time::Duration::seconds(1));

    owner.look_after(&team_id(0)).await.unwrap();

    assert!(
        owner.cancels.get(&worker_task).unwrap().is_cancelled(),
        "the worker run past its seconds was not cancelled"
    );
    let joined = owner.runs.join_next_with_id().await.unwrap();
    assert!(
        matches!(&joined, Ok((_, Ok(RunVerdict::Interrupted { .. })))),
        "{joined:?}"
    );
    owner.settle_joined(joined).await.unwrap();
    let ended = events.named("run_ended");
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0].get("cause").map(String::as_str), Some("worker_seconds"));
}

#[tokio::test]
async fn a_seconds_limit_of_zero_stops_no_worker() {
    let (daemon, _scripts, request) = fixture(2, 0, 1, &["glm-1"]);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let worker_task = dispatch(&mut owner, &daemon, &request).await;
    daemon.clock.advance(time::Duration::seconds(10));

    owner.look_after(&team_id(0)).await.unwrap();

    assert!(!owner.cancels.get(&worker_task).unwrap().is_cancelled());
    assert_eq!(owner.stop_causes.get(&worker_task), None);
    assert!(owner.in_flight.contains(&worker_task));
    owner.runs.abort_all();
    while let Some(joined) = owner.runs.join_next().await {
        assert!(joined.unwrap_err().is_cancelled());
    }
}

/// Stops the request's first worker run past `[workers] seconds`, settles it, and lets the team life settle the result.
async fn stop_and_settle(daemon: &Daemon, owner: &mut Owner, request: &DelegationRequest) {
    let worker_task = dispatch(owner, daemon, request).await;
    daemon.clock.advance(time::Duration::seconds(1));
    owner.look_after(&team_id(0)).await.unwrap();
    assert!(owner.cancels.get(&worker_task).unwrap().is_cancelled());
    let joined = owner.runs.join_next_with_id().await.unwrap();
    assert!(
        matches!(&joined, Ok((_, Ok(RunVerdict::Interrupted { .. })))),
        "{joined:?}"
    );
    owner.settle_joined(joined).await.unwrap();
}

/// The `request_delegated` events of the pool dispatch, with the worker each went to.
fn delegated_workers(events: &Events) -> Vec<String> {
    events
        .named("request_delegated")
        .into_iter()
        .filter(|fields| fields.contains_key("worker_name"))
        .filter_map(|fields| fields.get("worker_name").cloned())
        .collect()
}

#[tokio::test]
async fn the_stopped_request_goes_to_the_next_try() {
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    let (daemon, _scripts, request) = fixture(2, 1, 2, &["glm-1", "glm-2"]);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    stop_and_settle(&daemon, &mut owner, &request).await;
    owner.team_life().await.unwrap();
    let workers = delegated_workers(&events);
    assert_eq!(workers.len(), 2, "the request was not given a second try: {workers:?}");
    owner.runs.abort_all();
    while let Some(joined) = owner.runs.join_next().await {
        assert!(joined.unwrap_err().is_cancelled());
    }

    let (daemon, scripts, request) = fixture(2, 1, 1, &["glm-1"]);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    stop_and_settle(&daemon, &mut owner, &request).await;
    owner.team_life().await.unwrap();
    let workers = delegated_workers(&events);
    assert_eq!(
        workers.len(),
        1,
        "the request with tries = 1 was given again: {workers:?}"
    );
    let log = std::fs::read_to_string(scripts.path().join("owned.log")).unwrap();
    let settle = log
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|value| value.get("action").and_then(serde_json::Value::as_str) == Some("settle"))
        .expect("the stopped request was not settled");
    assert_eq!(settle["status"], "failed", "{settle}");
    let reason = "the worker's run lasted past 1 seconds";
    assert!(
        settle["summary"].as_str().is_some_and(|text| text.contains(reason)),
        "the requester's summary does not name the limit: {settle}"
    );
    assert!(
        settle["notice"].as_str().is_some_and(|text| text.contains(reason)),
        "the requester's notice does not name the limit: {settle}"
    );
}

/// Stops the dispatched worker run with `agent stop` and settles the joined run.
async fn stop_by_human(owner: &mut Owner, worker_task: &TaskId) {
    let answer = owner
        .control_request(
            &Client::Cli,
            Steer::Stop,
            &Target::Task(worker_task.clone()),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap();
    let reply = answer.expect("the stop of a worker task answers successfully");
    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![worker_task.clone()],
            entry: None,
        }
    );
    assert!(owner.cancels.get(worker_task).unwrap().is_cancelled());
    let joined = owner.runs.join_next_with_id().await.unwrap();
    assert!(
        matches!(&joined, Ok((_, Ok(RunVerdict::Interrupted { .. })))),
        "{joined:?}"
    );
    owner.settle_joined(joined).await.unwrap();
}

#[tokio::test]
async fn stop_of_a_worker_task_cancels_its_run_and_answers() {
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let (daemon, _scripts, request) = fixture(2, 1, 1, &["glm-1"]);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let worker_task = dispatch(&mut owner, &daemon, &request).await;

    let answer = owner
        .control_request(
            &Client::Cli,
            Steer::Stop,
            &Target::Task(worker_task.clone()),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap();

    let reply = answer.expect("the stop of a worker task answers successfully");
    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![worker_task.clone()],
            entry: None,
        }
    );
    assert_eq!(owner.stop_causes.get(&worker_task), Some(&StopCause::Human));
    assert!(owner.cancels.get(&worker_task).unwrap().is_cancelled());
    let joined = owner.runs.join_next_with_id().await.unwrap();
    assert!(
        matches!(&joined, Ok((_, Ok(RunVerdict::Interrupted { .. })))),
        "{joined:?}"
    );
    owner.settle_joined(joined).await.unwrap();
    let ended = events.named("run_ended");
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0].get("cause").map(String::as_str), Some("human"));
}

#[tokio::test]
async fn stop_request_carries_the_worker_acknowledgement() {
    let (daemon, _scripts, request) = fixture(2, 1, 1, &["glm-1"]);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let worker_task = dispatch(&mut owner, &daemon, &request).await;

    let answer = owner
        .stop_request(
            &Client::Cli,
            ControlRequest {
                target: Target::Task(worker_task.clone()),
            },
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap();

    let (reply, acknowledgement) = answer.expect("the stop of a worker task answers successfully");
    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![worker_task.clone()],
            entry: None,
        }
    );
    assert_eq!(
        acknowledgement.as_deref(),
        Some(
            "stopped the worker's run of request H1 of claude-2: the request goes to another worker or back to its requester"
        )
    );
    let joined = owner.runs.join_next_with_id().await.unwrap();
    assert!(
        matches!(&joined, Ok((_, Ok(RunVerdict::Interrupted { .. })))),
        "{joined:?}"
    );
    owner.settle_joined(joined).await.unwrap();
}

#[tokio::test]
async fn the_request_of_a_stopped_worker_goes_to_the_next_try() {
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    let (daemon, _scripts, request) = fixture(2, 1, 2, &["glm-1", "glm-2"]);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let worker_task = dispatch(&mut owner, &daemon, &request).await;
    stop_by_human(&mut owner, &worker_task).await;
    owner.team_life().await.unwrap();
    let workers = delegated_workers(&events);
    assert_eq!(workers.len(), 2, "the request was not given a second try: {workers:?}");
    owner.runs.abort_all();
    while let Some(joined) = owner.runs.join_next().await {
        assert!(joined.unwrap_err().is_cancelled());
    }

    let (daemon, scripts, request) = fixture(2, 1, 1, &["glm-1"]);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let worker_task = dispatch(&mut owner, &daemon, &request).await;
    stop_by_human(&mut owner, &worker_task).await;
    owner.team_life().await.unwrap();
    let workers = delegated_workers(&events);
    assert_eq!(
        workers.len(),
        1,
        "the request with tries = 1 was given again: {workers:?}"
    );
    let log = std::fs::read_to_string(scripts.path().join("owned.log")).unwrap();
    let settle = log
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|value| value.get("action").and_then(serde_json::Value::as_str) == Some("settle"))
        .expect("the stopped request was not settled");
    assert_eq!(settle["status"], "failed", "{settle}");
    let reason = "the human stopped the worker's run";
    assert!(
        settle["summary"].as_str().is_some_and(|text| text.contains(reason)),
        "the requester's summary does not name the human stop: {settle}"
    );
    assert!(
        settle["notice"].as_str().is_some_and(|text| text.contains(reason)),
        "the requester's notice does not name the human stop: {settle}"
    );
}

/// Sets up a running crew worker run with a served request, without stopping it.
fn running_crew_run(owner: &mut Owner) {
    use super::teams::Served;
    let worker_task = task(3);
    let cancel = owner.shutdown.child_token();
    owner.cancels.insert(worker_task.clone(), cancel.clone());
    let waiting = cancel.clone();
    let handle = owner.runs.spawn(async move {
        waiting.cancelled().await;
        Ok::<RunVerdict, super::EngineError>(RunVerdict::Interrupted { session: None })
    });
    owner.running.insert(handle.id(), worker_task.clone());
    owner.in_flight.insert(worker_task.clone());
    owner.request_runs.insert(worker_task.clone(), crate::fixtures::run(3));
    owner.serving.insert(
        worker_task.clone(),
        Served {
            request: RequestId::new(NonZeroU64::MIN),
            requester: "claude-2".parse().unwrap(),
            requester_task: task(2),
            worker: "glm-1".parse().unwrap(),
            started: at(0),
            base: None,
        },
    );
}

#[tokio::test]
async fn stop_of_a_serving_worker_without_a_started_run_is_refused() {
    use super::teams::Served;
    let (daemon, _scripts, _request) = crew_fixture(1, 2, false);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let worker_task = task(3);
    owner.serving.insert(
        worker_task.clone(),
        Served {
            request: RequestId::new(NonZeroU64::MIN),
            requester: "claude-2".parse().unwrap(),
            requester_task: task(2),
            worker: "glm-1".parse().unwrap(),
            started: at(0),
            base: None,
        },
    );

    let answer = owner
        .control_request(
            &Client::Cli,
            Steer::Stop,
            &Target::Task(worker_task.clone()),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap();

    let failure = answer.expect_err("a stop of a serving worker without a started run is refused");
    assert_eq!(failure.kind, FailureKind::Conflict);
    assert_eq!(
        failure.message,
        "the worker's run of request H1 of claude-2 has not started yet: nothing was stopped"
    );
    assert_eq!(owner.stop_causes.get(&worker_task), None);
    assert!(!owner.request_stops.contains(&worker_task));
    assert!(!owner.cancels.contains_key(&worker_task));
}

#[tokio::test]
async fn stop_of_a_crew_worker_with_a_request_waits_for_the_request() {
    let (daemon, _scripts, _request) = crew_fixture(1, 2, false);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    running_crew_run(&mut owner);

    let answer = owner
        .control_request(
            &Client::Cli,
            Steer::Stop,
            &Target::Task(task(3)),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap();
    let reply = answer.expect("the stop of a crew worker task answers successfully");
    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![task(3)],
            entry: None,
        }
    );
    let joined = owner.runs.join_next_with_id().await.unwrap();
    assert!(
        matches!(&joined, Ok((_, Ok(RunVerdict::Interrupted { .. })))),
        "{joined:?}"
    );
    owner.settle_joined(joined).await.unwrap();
    assert_eq!(owner.status_of(&task(3)).unwrap(), TaskStatus::Waiting);
}

#[tokio::test]
async fn pause_of_a_crew_worker_with_a_request_pauses_it() {
    let (daemon, _scripts, _request) = crew_fixture(1, 2, false);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    running_crew_run(&mut owner);

    let answer = owner
        .control_request(
            &Client::Cli,
            Steer::Pause,
            &Target::Task(task(3)),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap();

    assert!(matches!(answer, Ok(Reply::Applied { .. })), "{answer:?}");
    assert_eq!(owner.status_of(&task(3)).unwrap(), TaskStatus::Paused);
}

#[tokio::test]
async fn stop_of_a_crew_worker_team_with_a_request_stops_it() {
    let (daemon, _scripts, _request) = crew_fixture(1, 2, false);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    running_crew_run(&mut owner);
    daemon.clock.advance(time::Duration::seconds(2));

    let answer = owner
        .control_request(
            &Client::Cli,
            Steer::Stop,
            &Target::Team(team_id(0)),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap();

    assert!(matches!(answer, Ok(Reply::Applied { .. })), "{answer:?}");
    assert_eq!(owner.status_of(&task(3)).unwrap(), TaskStatus::Stopped);
}

#[tokio::test]
async fn pause_of_a_worker_task_is_still_refused() {
    let (daemon, _scripts, request) = fixture(2, 1, 1, &["glm-1"]);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let worker_task = dispatch(&mut owner, &daemon, &request).await;

    let answer = owner
        .control_request(
            &Client::Cli,
            Steer::Pause,
            &Target::Task(worker_task.clone()),
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap();

    let failure = answer.expect_err("a pause of a worker task is refused");
    assert_eq!(failure.kind, FailureKind::NotFound);
    assert!(
        failure
            .message
            .contains("is a worker's task (request H1 of claude-2): see `agent status --running`"),
        "{}",
        failure.message
    );
    assert!(!owner.cancels.get(&worker_task).unwrap().is_cancelled());
    assert_eq!(owner.stop_causes.get(&worker_task), None);
    owner.runs.abort_all();
    while let Some(joined) = owner.runs.join_next().await {
        assert!(joined.unwrap_err().is_cancelled());
    }
}

#[tokio::test]
async fn a_worker_run_below_its_seconds_is_not_stopped() {
    let (daemon, _scripts, request) = fixture(2, 1, 1, &["glm-1"]);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let worker_task = dispatch(&mut owner, &daemon, &request).await;
    daemon.clock.advance(time::Duration::milliseconds(999));

    owner.look_after(&team_id(0)).await.unwrap();

    assert!(!owner.cancels.get(&worker_task).unwrap().is_cancelled());
    assert_eq!(owner.stop_causes.get(&worker_task), None);
    assert!(owner.in_flight.contains(&worker_task));
    owner.runs.abort_all();
    while let Some(joined) = owner.runs.join_next().await {
        assert!(joined.unwrap_err().is_cancelled());
    }
}

/// Stand-in agentbus script with configurable recovery, requested files and check.
const FULL_BUS_SCRIPT: &str = r#"#!/bin/sh
dir=$(dirname "$0")
status_of() { if [ -f "$dir/status" ]; then cat "$dir/status"; else printf 'queued'; fi; }
worker_json() { if [ -s "$dir/worker" ]; then printf '"%s"' "$(cat "$dir/worker")"; else printf 'null'; fi; }
task_json() { if [ -s "$dir/task" ]; then printf '"%s"' "$(cat "$dir/task")"; else printf 'null'; fi; }
print_request() {
  status=$(status_of)
  worker=$(worker_json)
  task=$(task_json)
  printf '{"id":1,"from":"%s","from_task":"%s","repo":"team-agents","branch":"main","worktree":"%s","request":"Inspect the files","context":"","status":"%s","worker":%s,"helper_task":%s,"summary":"","recovery":__RECOVERY__,"step":"1.1","files":__FILES__,"check":__CHECK__}\n' \
    "$(cat "$dir/from")" "$(cat "$dir/from_task")" "$(cat "$dir/worktree")" "$status" "$worker" "$task"
}
cmd=$1
shift
case "$cmd" in
  helper-get) print_request ;;
  helper-next)
    worker=
    while [ $# -gt 0 ]; do
      if [ "$1" = --worker ]; then shift; worker=$1; fi
      shift
    done
    if [ "$(status_of)" = queued ]; then
      printf '%s' "$worker" > "$dir/worker"
      printf 'starting' > "$dir/status"
      print_request
    fi
    ;;
  helper-list)
    status=$(status_of)
    worker=$(worker_json)
    printf '[{"id":1,"from":"%s","from_task":"%s","repo":"team-agents","branch":"main","status":"%s","worker":%s,"requires":[],"step":"1.1","request":"Inspect the files"}]\n' \
      "$(cat "$dir/from")" "$(cat "$dir/from_task")" "$status" "$worker"
    ;;
  helper-owned)
    input=
    while [ $# -gt 0 ]; do
      if [ "$1" = --input ]; then shift; input=$1; fi
      shift
    done
    printf '%s\n' "$input" >> "$dir/owned.log"
    action=$(printf '%s' "$input" | sed -n 's/.*"action":"\([^"]*\)".*/\1/p')
    case "$action" in
      start)
        printf '%s' "$(printf '%s' "$input" | sed -n 's/.*"worker":"\([^"]*\)".*/\1/p')" > "$dir/worker"
        printf '%s' "$(printf '%s' "$input" | sed -n 's/.*"task":"\([^"]*\)".*/\1/p')" > "$dir/task"
        printf '%s' "$(printf '%s' "$input" | sed -n 's/.*"run":"\([^"]*\)".*/\1/p')" > "$dir/run"
        printf 'running' > "$dir/status"
        printf '"applied"\n'
        ;;
      retry)
        printf 'queued' > "$dir/status"
        : > "$dir/worker"
        : > "$dir/task"
        printf '"applied"\n'
        ;;
      settle)
        printf '%s' "$(printf '%s' "$input" | sed -n 's/.*"status":"\([^"]*\)".*/\1/p')" > "$dir/status"
        printf '"applied"\n'
        ;;
      *) exit 2 ;;
    esac
    ;;
  helper-set)
    printf '%s\n' "$*" >> "$dir/set.log"
    while [ $# -gt 0 ]; do
      case "$1" in
        --status)
          shift
          printf '%s' "$1" > "$dir/status"
          if [ "$1" = queued ]; then : > "$dir/worker"; : > "$dir/task"; fi
          ;;
        --task)
          shift
          printf '%s' "$1" > "$dir/task"
          ;;
        --summary)
          shift
          printf '%s\n' "$1" >> "$dir/summaries.log"
          ;;
      esac
      shift
    done
    ;;
  send)
    printf '%s\n' "$*" >> "$dir/send.log"
    printf '[#1 2026-11-12 10:00:00] sent\n'
    ;;
  helper-dump) printf '[]\n' ;;
  inv-list) printf '[]\n' ;;
  *) exit 3 ;;
esac
"#;

/// Writes a stand-in bus with configurable recovery flag, requested files and check.
fn write_bus_full(
    scripts: &Path,
    worktree: &Path,
    from_task: &TaskId,
    from: &str,
    recovery: bool,
    files: &[&str],
    check: Option<&str>,
) {
    let bus = scripts.join("agentbus");
    std::fs::write(scripts.join("worktree"), worktree.to_str().unwrap()).unwrap();
    std::fs::write(scripts.join("from_task"), from_task.as_str()).unwrap();
    std::fs::write(scripts.join("from"), from).unwrap();
    let files_json = serde_json::to_string(files).unwrap();
    let check_json = check.map_or_else(|| "null".to_owned(), |text| serde_json::to_string(text).unwrap());
    let script = FULL_BUS_SCRIPT
        .replace("__RECOVERY__", if recovery { "true" } else { "false" })
        .replace("__FILES__", &files_json)
        .replace("__CHECK__", &check_json);
    std::fs::write(&bus, script).unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The fixture of [`fixture`] with a stand-in bus of configurable recovery, files and check.
fn fixture_with(
    requester: u32,
    seconds: u32,
    tries: u32,
    workers: &[&str],
    recovery: bool,
    files: &[&str],
    check: Option<&str>,
) -> (Daemon, tempfile::TempDir, DelegationRequest) {
    let (daemon, scripts, request) = fixture(requester, seconds, tries, workers);
    write_bus_full(
        scripts.path(),
        &request.worktree,
        &request.from_task,
        request.from.as_str(),
        recovery,
        files,
        check,
    );
    (daemon, scripts, request)
}

/// Stops the dispatched worker run past one second and settles the joined run.
async fn stop_dispatched(daemon: &Daemon, owner: &mut Owner, worker_task: &TaskId) {
    daemon.clock.advance(time::Duration::seconds(1));
    owner.look_after(&team_id(0)).await.unwrap();
    assert!(owner.cancels.get(worker_task).unwrap().is_cancelled());
    let joined = owner.runs.join_next_with_id().await.unwrap();
    assert!(
        matches!(&joined, Ok((_, Ok(RunVerdict::Interrupted { .. })))),
        "{joined:?}"
    );
    owner.settle_joined(joined).await.unwrap();
}

#[tokio::test]
async fn a_stopped_file_request_with_an_uncommitted_file_reports_past_seconds() {
    let (daemon, scripts, request) =
        fixture_with(2, 1, 1, &["glm-1"], true, &["src/lib.rs"], Some("exists src/lib.rs"));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let worker_task = dispatch(&mut owner, &daemon, &request).await;
    let worktree = agent_runtime::request_workspace::worktree_of(&daemon.home, &repo(), &worker_task).unwrap();
    std::fs::create_dir_all(worktree.as_path().join("src")).unwrap();
    std::fs::write(worktree.as_path().join("src/lib.rs"), "uncommitted\n").unwrap();

    stop_dispatched(&daemon, &mut owner, &worker_task).await;
    owner.team_life().await.unwrap();

    let log = std::fs::read_to_string(scripts.path().join("owned.log")).unwrap();
    let settle = log
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|value| value.get("action").and_then(serde_json::Value::as_str) == Some("settle"))
        .expect("the stopped file request was not settled");
    assert_eq!(settle["status"], "failed", "{settle}");
    let reason = "the worker's run lasted past 1 seconds";
    assert!(
        settle["summary"].as_str().is_some_and(|text| text.contains(reason)),
        "the summary does not name the limit: {settle}"
    );
    assert!(
        settle["summary"]
            .as_str()
            .is_some_and(|text| text.contains("uncommitted")),
        "the summary does not report the failed gathering: {settle}"
    );
    assert!(
        settle["notice"].as_str().is_some_and(|text| text.contains(reason)),
        "the notice does not name the limit: {settle}"
    );
}

#[tokio::test]
async fn a_stopped_file_request_failing_gathering_goes_to_the_next_try() {
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let (daemon, _scripts, request) = fixture_with(
        2,
        1,
        2,
        &["glm-1", "glm-2"],
        true,
        &["src/lib.rs"],
        Some("exists src/lib.rs"),
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let worker_task = dispatch(&mut owner, &daemon, &request).await;
    let worktree = agent_runtime::request_workspace::worktree_of(&daemon.home, &repo(), &worker_task).unwrap();
    std::fs::create_dir_all(worktree.as_path().join("src")).unwrap();
    std::fs::write(worktree.as_path().join("src/lib.rs"), "uncommitted\n").unwrap();

    stop_dispatched(&daemon, &mut owner, &worker_task).await;
    owner.team_life().await.unwrap();

    let workers = delegated_workers(&events);
    assert_eq!(
        workers,
        ["glm-1", "glm-2"],
        "the stopped file request was not given to the next worker: {workers:?}"
    );
    owner.runs.abort_all();
    while let Some(joined) = owner.runs.join_next().await {
        assert!(joined.unwrap_err().is_cancelled());
    }
}

/// A team with two crew workers and a run going for the first worker task.
fn crew_state(run_id: &agent_core::ids::RunId) -> State {
    use crate::fixtures::{member, normal, worker};
    use agent_core::state::{Crew, MergeMode, NewRun, TaskListText, Team, TeamMembers};
    use agent_core::status::TaskStatus;
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("claude-1")),
        members: vec![member(2, normal("claude-2"))],
        workers: vec![member(3, worker("glm-1")), member(4, worker("glm-2"))],
    })
    .unwrap();
    let mut team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Fix the typo in the README.\n".to_owned()).unwrap(),
        crew,
    );
    team.open_round(round(), None, at(1)).unwrap();
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state
        .begin_run(
            &task(3),
            NewRun {
                id: run_id.clone(),
                at: at(0),
                session: None,
                rounds: vec![round()],
            },
        )
        .unwrap();
    state
        .find_task_mut(&task(3))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    let (_, mut second_worker) = state.find_task_mut(&task(4)).unwrap();
    second_worker.transition(TaskStatus::Running).unwrap();
    second_worker.transition(TaskStatus::Waiting).unwrap();
    state
}

/// A crew fixture with a legacy request from `claude-2` to `glm-1` already running.
fn crew_fixture(seconds: u32, tries: u32, recovery: bool) -> (Daemon, tempfile::TempDir, DelegationRequest) {
    let scripts = tempfile::tempdir().unwrap();
    let bus = scripts.path().join("agentbus");
    let run_id = crate::fixtures::run(3);
    let daemon = Daemon::new(&crew_state(&run_id), Some(&bus));
    let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    std::fs::write(
        daemon.home.config_file(),
        config.replace(
            "[tiers]",
            "[agents.glm-1]\ncli = \"claude\"\n[agents.glm-2]\ncli = \"claude\"\n[tiers]\nworkers = [\"glm-1\", \"glm-2\"]",
        ),
    )
    .unwrap();
    daemon.append_config(&format!("[workers]\nseconds = {seconds}\ntries = {tries}\n"));
    let worktree = daemon.scenario(2, "busy");
    git(&worktree, &["init", "-b", "main"]);
    git(&worktree, &["add", ".fake-scenario"]);
    git(&worktree, &["commit", "-m", "Test repository"]);
    write_bus_full(scripts.path(), &worktree, &task(2), "claude-2", recovery, &[], None);
    std::fs::write(scripts.path().join("status"), "running").unwrap();
    std::fs::write(scripts.path().join("worker"), "glm-1").unwrap();
    std::fs::write(scripts.path().join("task"), task(3).as_str()).unwrap();
    std::fs::write(scripts.path().join("run"), run_id.as_str()).unwrap();
    let request = DelegationRequest {
        id: RequestId::new(NonZeroU64::MIN),
        from: "claude-2".parse().unwrap(),
        from_task: task(2),
        repo: repo(),
        branch: "main".parse().unwrap(),
        worktree,
        request: "Inspect the files".to_owned(),
        context: String::new(),
        status: DelegationStatus::Running,
        worker: Some("glm-1".parse().unwrap()),
        helper_task: Some(task(3)),
        summary: String::new(),
    };
    (daemon, scripts, request)
}

/// Runs a crew worker's request, stops its run past one second and settles the joined run.
async fn stop_crew_run(daemon: &Daemon, owner: &mut Owner) {
    use super::teams::Served;
    let worker_task = task(3);
    let cancel = owner.shutdown.child_token();
    owner.cancels.insert(worker_task.clone(), cancel.clone());
    let waiting = cancel.clone();
    let handle = owner.runs.spawn(async move {
        waiting.cancelled().await;
        Ok::<RunVerdict, super::EngineError>(RunVerdict::Interrupted { session: None })
    });
    owner.running.insert(handle.id(), worker_task.clone());
    owner.in_flight.insert(worker_task.clone());
    owner.request_runs.insert(worker_task.clone(), crate::fixtures::run(3));
    owner.serving.insert(
        worker_task.clone(),
        Served {
            request: RequestId::new(NonZeroU64::MIN),
            requester: "claude-2".parse().unwrap(),
            requester_task: task(2),
            worker: "glm-1".parse().unwrap(),
            started: at(0),
            base: None,
        },
    );
    daemon.clock.advance(time::Duration::seconds(1));
    owner.cut_overdue_workers(&team_id(0));
    assert!(owner.cancels.get(&worker_task).unwrap().is_cancelled());
    let joined = owner.runs.join_next_with_id().await.unwrap();
    assert!(
        matches!(&joined, Ok((_, Ok(RunVerdict::Interrupted { .. })))),
        "{joined:?}"
    );
    owner.settle_joined(joined).await.unwrap();
}

#[tokio::test]
async fn a_legacy_pool_worker_run_past_its_seconds_goes_to_the_next_try() {
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let (daemon, _scripts, request) = fixture_with(2, 1, 2, &["glm-1", "glm-2"], false, &[], None);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    stop_and_settle(&daemon, &mut owner, &request).await;
    owner.team_life().await.unwrap();

    let workers = delegated_workers(&events);
    assert_eq!(
        workers,
        ["glm-1", "glm-2"],
        "the legacy request was not given to the next worker: {workers:?}"
    );
    owner.runs.abort_all();
    while let Some(joined) = owner.runs.join_next().await {
        assert!(joined.unwrap_err().is_cancelled());
    }
}

#[tokio::test]
async fn a_seconds_stopped_legacy_pool_request_records_its_end_in_history() {
    use std::sync::Arc;

    use agent_core::log::LogEvent;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Reader, Setup, TracingReporter};

    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let (daemon, _scripts, request) = fixture_with(2, 1, 1, &["glm-1"], false, &[], None);
    let history_path = daemon.home.history_file();
    let started = History::start(
        HistoryDb::open(&history_path, agent_core::history::MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let (owner, _sinks) = daemon.bare_owner().await;
    let mut owner = owner.with_history(started.history.clone());

    stop_and_settle(&daemon, &mut owner, &request).await;
    owner.team_life().await.unwrap();
    started.writer.close().unwrap();

    let rows: Vec<_> = Reader::open(&history_path)
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|row| row.event() == LogEvent::WorkerRequestEnded)
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].fields()["outcome"], "returned");
    assert_eq!(rows[0].fields()["request"], "H1");
    assert_eq!(rows[0].fields()["worker"], "glm-1");
    assert_eq!(rows[0].fields()["step"], "1.1");
}

/// Writes a wrapper over the stand-in bus of `scripts` that fails `helper-get` while `fail-helper-get` exists.
fn fail_helper_get_when_marked(scripts: &Path) {
    let bus = scripts.join("agentbus");
    let real = scripts.join("agentbus-real");
    std::fs::copy(&bus, &real).unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).unwrap();
    let wrapper = r#"#!/bin/sh
dir=$(dirname "$0")
if [ "$1" = "helper-get" ] && [ -f "$dir/fail-helper-get" ]; then
  echo "agentbus: the bus directory is not readable" >&2
  exit 8
fi
exec "$dir/agentbus-real" "$@"
"#;
    std::fs::write(&bus, wrapper).unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[tokio::test]
async fn a_seconds_stopped_legacy_pool_request_without_its_step_is_still_settled() {
    use std::sync::Arc;

    use agent_core::log::LogEvent;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Reader, Setup, TracingReporter};

    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let (daemon, scripts, request) = fixture_with(2, 1, 1, &["glm-1"], false, &[], None);
    fail_helper_get_when_marked(scripts.path());
    let history_path = daemon.home.history_file();
    let started = History::start(
        HistoryDb::open(&history_path, agent_core::history::MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let (owner, _sinks) = daemon.bare_owner().await;
    let mut owner = owner.with_history(started.history.clone());

    let worker_task = dispatch(&mut owner, &daemon, &request).await;
    daemon.clock.advance(time::Duration::seconds(1));
    owner.look_after(&team_id(0)).await.unwrap();
    assert!(owner.cancels.get(&worker_task).unwrap().is_cancelled());
    let joined = owner.runs.join_next_with_id().await.unwrap();
    assert!(
        matches!(&joined, Ok((_, Ok(RunVerdict::Interrupted { .. })))),
        "{joined:?}"
    );
    std::fs::write(scripts.path().join("fail-helper-get"), "1").unwrap();
    owner.settle_joined(joined).await.unwrap();
    std::fs::remove_file(scripts.path().join("fail-helper-get")).unwrap();
    owner.team_life().await.unwrap();
    started.writer.close().unwrap();

    let warned: Vec<_> = events
        .named("bus_down")
        .into_iter()
        .filter(|fields| {
            fields
                .get("message")
                .is_some_and(|text| text.contains("the step of a stopped worker request cannot be read"))
        })
        .collect();
    assert_eq!(warned.len(), 1, "{warned:?}");
    let reason = "the worker's run lasted past 1 seconds";
    let summaries = std::fs::read_to_string(scripts.path().join("summaries.log")).unwrap_or_default();
    assert!(
        summaries.contains(reason),
        "the requester's summary does not name the limit: {summaries}"
    );
    let sends = std::fs::read_to_string(scripts.path().join("send.log")).unwrap_or_default();
    assert!(
        sends.contains(reason),
        "the requester's notice does not name the limit: {sends}"
    );
    let rows: Vec<_> = Reader::open(&history_path)
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|row| row.event() == LogEvent::WorkerRequestEnded)
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].fields()["outcome"], "returned");
    assert_eq!(rows[0].fields()["request"], "H1");
    assert_eq!(rows[0].fields()["worker"], "glm-1");
    assert_eq!(rows[0].fields()["step"], "");
}

#[tokio::test]
async fn a_legacy_pool_worker_run_past_its_seconds_returns_the_past_seconds_reason() {
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let (daemon, scripts, request) = fixture_with(2, 1, 1, &["glm-1"], false, &[], None);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    stop_and_settle(&daemon, &mut owner, &request).await;
    owner.team_life().await.unwrap();

    let workers = delegated_workers(&events);
    assert_eq!(workers, ["glm-1"], "the legacy request was given again: {workers:?}");
    let reason = "the worker's run lasted past 1 seconds";
    let summaries = std::fs::read_to_string(scripts.path().join("summaries.log")).unwrap_or_default();
    assert!(
        summaries.contains(reason),
        "the requester's summary does not name the limit: {summaries}"
    );
    let sends = std::fs::read_to_string(scripts.path().join("send.log")).unwrap_or_default();
    assert!(
        sends.contains(reason),
        "the requester's notice does not name the limit: {sends}"
    );
}

#[tokio::test]
async fn a_crew_worker_run_past_its_seconds_goes_to_the_next_try() {
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let (daemon, _scripts, _request) = crew_fixture(1, 2, false);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    stop_crew_run(&daemon, &mut owner).await;
    owner.settle_worker_results(&team_id(0)).await.unwrap();
    owner.look_after(&team_id(0)).await.unwrap();

    let delegated = events.named("request_delegated");
    assert!(
        delegated
            .iter()
            .any(|fields| fields.get("worker").map(String::as_str) == Some("glm-2")),
        "the crew request was not given to the next worker: {delegated:?}"
    );
    assert!(
        owner
            .serving
            .values()
            .any(|served| served.worker == "glm-2".parse().unwrap()),
        "the next crew worker does not serve the request"
    );
}

#[tokio::test]
async fn a_crew_worker_run_stopped_at_its_seconds_logs_its_cause() {
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let (daemon, _scripts, _request) = crew_fixture(1, 2, false);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    stop_crew_run(&daemon, &mut owner).await;

    let ended = events.named("run_ended");
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0].get("cause").map(String::as_str), Some("worker_seconds"));
}

#[tokio::test]
async fn a_seconds_stopped_crew_worker_ends_stopped_and_waits() {
    use std::sync::Arc;

    use agent_core::history::{MaxTextBytes, Record};
    use agent_core::status::TaskStatus;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Reader, Setup, Store, TracingReporter};

    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let (daemon, _scripts, _request) = crew_fixture(1, 2, false);
    let history_path = daemon.home.history_file();
    let run = crate::fixtures::run(3);
    let start = agent_core::history::RunStart {
        run: run.clone(),
        team: team_id(0),
        task: task(3),
        at: at(0),
        agent: agent_core::history::AgentIdentity {
            name: "glm-1".into(),
            tier: agent_core::kinds::Tier::Worker,
            cli: agent_core::kinds::CliKind::Claude,
            model: None,
        },
        role: agent_core::kinds::Role::Worker,
        rounds: vec![round()],
        why: agent_core::history::RunWhy::FirstRun,
        prompt: "Inspect the files".into(),
        worktree: daemon.home.absolute_root().clone(),
        branch: "main".parse().unwrap(),
        session: None,
    };
    let mut db = HistoryDb::open(&history_path, MaxTextBytes::default()).unwrap();
    db.write(&[Record::Run(Box::new(start))]).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let (owner, _sinks) = daemon.bare_owner().await;
    let mut owner = owner.with_history(started.history.clone());

    stop_crew_run(&daemon, &mut owner).await;
    started.writer.close().unwrap();

    let ended = events.named("run_ended");
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0].get("end").map(String::as_str), Some("Stopped"));
    assert_eq!(ended[0].get("cause").map(String::as_str), Some("worker_seconds"));
    assert_eq!(
        owner.parts.state.find_task(&task(3)).unwrap().member.status(),
        TaskStatus::Waiting
    );
    let records = Reader::open(&history_path).unwrap().team_records(&team_id(0)).unwrap();
    assert!(
        records.iter().any(|stored| matches!(
            &stored.record,
            Record::RunEnd(record)
                if record.run == run && record.end == agent_core::state::RunEnd::Stopped
        )),
        "the run end was not recorded as Stopped: {records:?}"
    );
    assert!(
        records.iter().any(|stored| matches!(
            &stored.record,
            Record::RunStopCause { run: recorded, cause }
                if *recorded == run && *cause == StopCause::WorkerSeconds
        )),
        "the stop cause was not recorded: {records:?}"
    );
}

#[tokio::test]
async fn a_crew_worker_run_past_its_seconds_returns_the_past_seconds_reason() {
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let (daemon, scripts, _request) = crew_fixture(1, 1, false);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    stop_crew_run(&daemon, &mut owner).await;
    owner.settle_worker_results(&team_id(0)).await.unwrap();

    let reason = "the worker's run lasted past 1 seconds";
    let summaries = std::fs::read_to_string(scripts.path().join("summaries.log")).unwrap_or_default();
    assert!(
        summaries.contains(reason),
        "the requester's summary does not name the limit: {summaries}"
    );
    let sends = std::fs::read_to_string(scripts.path().join("send.log")).unwrap_or_default();
    assert!(
        sends.contains(reason),
        "the requester's notice does not name the limit: {sends}"
    );
    let dispatched: Vec<_> = events
        .named("request_delegated")
        .into_iter()
        .filter(|fields| fields.contains_key("team"))
        .collect();
    assert!(
        dispatched.is_empty(),
        "the crew request was given again: {dispatched:?}"
    );
}

// Rule: `[workers] tries = 2` in the rules file of the repository gives a stopped request a second try, although the
// global configuration allows one try only.
#[tokio::test]
async fn the_tries_of_the_rules_file_give_a_stopped_request_a_second_try() {
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let (daemon, _scripts, request) = fixture(2, 0, 1, &["glm-1", "glm-2"]);
    daemon.rules("[workers]\nseconds = 1\ntries = 2\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;

    stop_and_settle(&daemon, &mut owner, &request).await;
    owner.team_life().await.unwrap();

    let workers = delegated_workers(&events);
    owner.runs.abort_all();
    while let Some(joined) = owner.runs.join_next().await {
        assert!(joined.unwrap_err().is_cancelled());
    }
    assert_eq!(workers.len(), 2, "the rules file gives two tries: {workers:?}");
}

// Rule: `[workers] seconds = 1` in the rules file of the repository stops its worker run past one second, although the
// global configuration stops no run.
#[tokio::test]
async fn the_seconds_of_the_rules_file_stop_a_worker_run_of_its_repository() {
    let (daemon, _scripts, request) = fixture(2, 0, 1, &["glm-1"]);
    daemon.rules("[workers]\nseconds = 1\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let worker_task = dispatch(&mut owner, &daemon, &request).await;
    daemon.clock.advance(time::Duration::seconds(1));
    owner.look_after(&team_id(0)).await.unwrap();

    assert!(owner.cancels.get(&worker_task).unwrap().is_cancelled());
    owner.runs.abort_all();
    while let Some(joined) = owner.runs.join_next().await {
        assert!(joined.unwrap_err().is_cancelled());
    }
}

// Rule: `[workers] seconds = 1` in the rules file of another repository does not stop the worker run of this
// repository, which keeps the global limit of zero.
#[tokio::test]
async fn the_seconds_of_another_repositorys_rules_file_stop_no_worker_run() {
    let (daemon, _scripts, request) = fixture(2, 0, 1, &["glm-1"]);
    daemon.append_config("\n[repos.other]\nbase_branch = \"main\"\ngate = [\"true\"]\n");
    std::fs::create_dir_all(daemon.home.rules_dir()).unwrap();
    std::fs::write(daemon.home.rules_dir().join("other.toml"), "[workers]\nseconds = 1\n").unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let worker_task = dispatch(&mut owner, &daemon, &request).await;
    daemon.clock.advance(time::Duration::seconds(10));
    owner.look_after(&team_id(0)).await.unwrap();

    assert!(!owner.cancels.get(&worker_task).unwrap().is_cancelled());
    owner.runs.abort_all();
    while let Some(joined) = owner.runs.join_next().await {
        assert!(joined.unwrap_err().is_cancelled());
    }
}

// Rule: a worker run past `[workers] seconds = 1` of the rules file is settled as failed with the limit named in its
// summary and its notice, although the global configuration has no limit.
#[tokio::test]
async fn the_seconds_of_the_rules_file_settle_a_stopped_request_with_its_limit() {
    let (daemon, scripts, request) = fixture(2, 0, 1, &["glm-1"]);
    daemon.rules("[workers]\nseconds = 1\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;

    stop_and_settle(&daemon, &mut owner, &request).await;
    owner.team_life().await.unwrap();

    let log = std::fs::read_to_string(scripts.path().join("owned.log")).unwrap();
    let settle = log
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|value| value.get("action").and_then(serde_json::Value::as_str) == Some("settle"))
        .expect("the stopped request was not settled");
    assert_eq!(settle["status"], "failed", "{settle}");
    let reason = "the worker's run lasted past 1 seconds";
    assert!(
        settle["summary"].as_str().is_some_and(|text| text.contains(reason)),
        "the requester's summary does not name the limit: {settle}"
    );
}

// Rule: `[workers] seconds = 1` and `tries = 2` in the rules file of the repository send a legacy request stopped past
// its seconds to the next worker, although the global configuration stops no run and gives one try.
#[tokio::test]
async fn the_seconds_of_the_rules_file_send_a_stopped_legacy_request_to_the_next_try() {
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    let (daemon, _scripts, request) = fixture_with(2, 0, 1, &["glm-1", "glm-2"], false, &[], None);
    daemon.rules("[workers]\nseconds = 1\ntries = 2\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;

    stop_and_settle(&daemon, &mut owner, &request).await;
    owner.team_life().await.unwrap();

    let workers = delegated_workers(&events);
    owner.runs.abort_all();
    while let Some(joined) = owner.runs.join_next().await {
        assert!(joined.unwrap_err().is_cancelled());
    }
    assert_eq!(
        workers,
        ["glm-1", "glm-2"],
        "the legacy request was not sent to the next try: {workers:?}"
    );
}

#[tokio::test]
async fn a_stopped_request_names_the_seconds_of_its_repositorys_rules() {
    // Rule: `[workers] seconds = 1` in the rules of `team-agents` is the limit of its request: the global limit of
    // 60 seconds would not stop the run, and the failed request names the limit of the rules.
    let (daemon, scripts, request) =
        fixture_with(2, 60, 1, &["glm-1"], true, &["src/lib.rs"], Some("exists src/lib.rs"));
    daemon.rules("[workers]\nseconds = 1\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let worker_task = dispatch(&mut owner, &daemon, &request).await;
    let worktree = agent_runtime::request_workspace::worktree_of(&daemon.home, &repo(), &worker_task).unwrap();
    std::fs::create_dir_all(worktree.as_path().join("src")).unwrap();
    std::fs::write(worktree.as_path().join("src/lib.rs"), "uncommitted\n").unwrap();

    stop_dispatched(&daemon, &mut owner, &worker_task).await;
    owner.team_life().await.unwrap();

    let log = std::fs::read_to_string(scripts.path().join("owned.log")).unwrap();
    let settle = log
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|value| value.get("action").and_then(serde_json::Value::as_str) == Some("settle"))
        .expect("the stopped file request was not settled");
    let reason = "the worker's run lasted past 1 seconds";
    assert!(
        settle["summary"].as_str().is_some_and(|text| text.contains(reason)),
        "the summary does not name the limit of the rules: {settle}"
    );
}

#[tokio::test]
async fn the_journal_of_a_stopped_request_records_past_seconds_of_its_repositorys_rules() {
    // Rule: `[workers] seconds = 1` in the rules of `team-agents`; the global limit of 60 would not count the run as
    // past its seconds, so the rejection the journal keeps must name PastSeconds only because of the rules.
    let (daemon, _scripts, request) = fixture_with(
        2,
        60,
        2,
        &["glm-1", "glm-2"],
        true,
        &["src/lib.rs"],
        Some("exists src/lib.rs"),
    );
    daemon.rules("[workers]\nseconds = 1\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let worker_task = dispatch(&mut owner, &daemon, &request).await;
    let worktree = agent_runtime::request_workspace::worktree_of(&daemon.home, &repo(), &worker_task).unwrap();
    std::fs::create_dir_all(worktree.as_path().join("src")).unwrap();
    std::fs::write(worktree.as_path().join("src/lib.rs"), "uncommitted\n").unwrap();

    stop_dispatched(&daemon, &mut owner, &worker_task).await;
    owner.team_life().await.unwrap();

    let dir = daemon.home.records_dir(&request.from_task);
    let journal = agent_runtime::worker_request::recovery::load(&dir, request.id)
        .await
        .unwrap()
        .expect("the journal of the stopped request is kept");
    let rejections: Vec<Vec<agent_core::decide::worker_result::Wrong>> = journal
        .events()
        .iter()
        .filter_map(|event| match event {
            agent_runtime::worker_request::recovery::Transition::Rejected { wrong, .. } => Some(wrong.clone()),
            _ => None,
        })
        .collect();
    assert!(
        !rejections.is_empty(),
        "the journal of the stopped request keeps no rejection"
    );
    for wrong in &rejections {
        assert!(
            wrong.contains(&agent_core::decide::worker_result::Wrong::PastSeconds),
            "the rejection does not name the seconds of the rules: {wrong:?}"
        );
    }
}
