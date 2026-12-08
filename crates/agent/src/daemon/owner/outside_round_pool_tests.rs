//! Pool admission and ongoing checks stop work after its requester's rounds close.

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::sync::{Arc, Mutex};

use agent_core::ids::RoundId;
use agent_core::state::{RoundEnd, State};
use agent_runtime::agentbus::{DelegationRequest, DelegationStatus, RequestId};
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use crate::daemon::owner::fixture::{Daemon, pair_state};
use crate::fixtures::{at, repo, task, team_id};

/// Structured outside-round events produced while this test's future is polled.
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
        if fields.0.get("event").map(String::as_str) == Some("run_outside_round") {
            self.0.lock().unwrap().push(fields.0);
        }
    }
}

/// The itemless round covers the requester's work while it remains open.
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
fn git(path: &std::path::Path, args: &[&str]) {
    let output = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

/// An actual repository and held fake worker, with a legacy request bus response.
fn fixture(open: bool, requester: u32) -> (Daemon, tempfile::TempDir, DelegationRequest) {
    let scripts = tempfile::tempdir().unwrap();
    let bus = scripts.path().join("agentbus");
    std::fs::write(&bus, "#!/bin/sh\nprintf '{}\\n'\n").unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
    let daemon = Daemon::new(&state(open), Some(&bus));
    let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    std::fs::write(
        daemon.home.config_file(),
        config.replace(
            "[tiers]",
            "[agents.glm-1]\ncli = \"claude\"\n[tiers]\nworkers = [\"glm-1\"]",
        ),
    )
    .unwrap();
    let worktree = daemon.scenario(requester, "hold");
    git(&worktree, &["init", "-b", "main"]);
    git(&worktree, &["add", ".fake-scenario"]);
    git(&worktree, &["commit", "-m", "Test repository"]);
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

#[tokio::test]
async fn a_pool_request_after_its_member_round_closed_is_failed_without_a_run() {
    rejected(2).await;
}

#[tokio::test]
async fn a_coordinator_outside_round_does_not_exempt_its_pool_worker() {
    rejected(1).await;
}

/// Rejects an actual pool dispatch and checks the task-specific event and human notice.
async fn rejected(requester: u32) {
    let (daemon, _scripts, request) = fixture(false, requester);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let subscriber = tracing_subscriber::registry().with(events.clone());
    owner
        .try_dispatch_pool_request(&"glm-1".parse().unwrap(), &request)
        .with_subscriber(subscriber)
        .await
        .unwrap();
    assert_eq!(owner.in_flight.len(), 0, "an outside-round pool run started");
    assert!(owner.answered_requests.contains(&request.id));
    assert_eq!(daemon.notifications().len(), 1);
    let events = events.0.lock().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["when"], "start");
    assert_eq!(events[0]["agent"], "glm-1");
    assert_eq!(events[0]["team"], team_id(0).to_string());
    assert_eq!(events[0]["rounds"], "none");
    assert_eq!(events[0].len(), 7);
}

#[tokio::test]
async fn an_active_pool_run_is_stopped_when_the_requesters_last_round_closes() {
    let (daemon, _scripts, request) = fixture(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .try_dispatch_pool_request(&"glm-1".parse().unwrap(), &request)
        .await
        .unwrap();
    assert_eq!(owner.in_flight.len(), 1);
    owner.stop_pool_runs_outside_rounds(&team_id(0)).await.unwrap();
    assert_eq!(owner.in_flight.len(), 1, "the open itemless round admits the worker");
    owner
        .parts
        .state
        .close_round(&round(), at(3), RoundEnd::Abandoned)
        .unwrap();
    let events = Events::default();
    let subscriber = tracing_subscriber::registry().with(events.clone());
    owner
        .stop_pool_runs_outside_rounds(&team_id(0))
        .with_subscriber(subscriber)
        .await
        .unwrap();
    assert_eq!(owner.in_flight.len(), 0, "the pool run survived its round");
    assert_eq!(daemon.notifications().len(), 1);
    assert!(owner.answered_requests.contains(&request.id));
    let events = events.0.lock().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["when"], "running");
    assert_eq!(events[0]["agent"], "glm-1");
}

#[tokio::test]
async fn pool_outside_round_records_its_stop_cause_in_run_ended() {
    let (daemon, _scripts, request) = fixture(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let log = crate::daemon::owner::stop_log::StopLog::default();
    let _capture = log.subscribe();
    owner
        .try_dispatch_pool_request(&"glm-1".parse().unwrap(), &request)
        .await
        .unwrap();
    assert_eq!(owner.in_flight.len(), 1);
    owner
        .parts
        .state
        .close_round(&round(), at(3), RoundEnd::Abandoned)
        .unwrap();

    owner.stop_pool_runs_outside_rounds(&team_id(0)).await.unwrap();

    assert_eq!(log.causes(), vec!["outside_round"]);
}

#[tokio::test]
async fn a_roster_notice_error_does_not_skip_stopping_an_outside_pool_run() {
    let (daemon, _scripts, request) = fixture(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .parts
        .state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(agent_core::status::TaskStatus::Stopped)
        .unwrap();
    owner.start_queued().await.unwrap();
    owner
        .try_dispatch_pool_request(&"glm-1".parse().unwrap(), &request)
        .await
        .unwrap();
    assert_eq!(owner.in_flight.len(), 2);
    let directory = daemon.home.task_dir(&task(2));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("outside-round-notice.json"), "not valid JSON").unwrap();
    owner
        .parts
        .state
        .close_round(&round(), at(3), RoundEnd::Abandoned)
        .unwrap();

    let error = owner.stop_all_runs_outside_rounds(&team_id(0)).await.unwrap_err();

    assert!(matches!(error, crate::daemon::owner::OwnerError::OutsideRoundNotice(_)));
    assert_eq!(owner.in_flight.len(), 0, "a notice error skipped stopping the pool run");
    assert_eq!(
        owner.parts.state.find_task(&task(2)).unwrap().member.status(),
        agent_core::status::TaskStatus::Stopped
    );
    assert!(owner.answered_requests.contains(&request.id));
}

#[tokio::test]
async fn interrupted_pool_run_without_stop_cause_omits_run_ended() {
    let (daemon, _scripts, request) = fixture(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let log = crate::daemon::owner::stop_log::StopLog::default();
    let _capture = log.subscribe();
    owner
        .try_dispatch_pool_request(&"glm-1".parse().unwrap(), &request)
        .await
        .unwrap();
    let worker_task = owner.serving.keys().next().unwrap().clone();
    owner.cancels.get(&worker_task).unwrap().cancel();
    let joined = owner.runs.join_next_with_id().await.unwrap();
    assert!(matches!(
        &joined,
        Ok((_, Ok(agent_runtime::run::RunVerdict::Interrupted { .. })))
    ));

    owner.settle_joined(joined).await.unwrap();

    assert_eq!(log.causes(), Vec::<String>::new());
}

#[tokio::test]
async fn finished_pool_run_discards_stop_cause_without_logging_stopped() {
    let (daemon, _scripts, request) = fixture(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let log = crate::daemon::owner::stop_log::StopLog::default();
    let _capture = log.subscribe();
    owner
        .try_dispatch_pool_request(&"glm-1".parse().unwrap(), &request)
        .await
        .unwrap();
    let worker_task = owner.serving.keys().next().unwrap().clone();
    owner
        .stop_causes
        .insert(worker_task.clone(), agent_core::state::StopCause::OutsideRound);
    let worktree = agent_runtime::request_workspace::worktree_of(&daemon.home, &repo(), &worker_task).unwrap();
    std::fs::write(worktree.as_path().join(".fake-continue"), "").unwrap();
    let joined = owner.runs.join_next_with_id().await.unwrap();
    assert!(matches!(
        &joined,
        Ok((_, Ok(agent_runtime::run::RunVerdict::Finished(_))))
    ));

    owner.settle_joined(joined).await.unwrap();

    assert_eq!(log.causes(), Vec::<String>::new());
    assert_eq!(owner.stop_causes.get(&worker_task), None);
}
