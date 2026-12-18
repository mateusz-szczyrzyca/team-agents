//! A delegated step keeps a sleeping team awake and owns the idle round's wait.

use agent_core::config::{AbsolutePath, Program, Secrets};
use agent_core::ids::{TaskId, TeamId};
use agent_core::log::LogLevel;
use agent_core::protocol::{Client, Command, Reply, ShowRequest, Target};
use agent_core::state::{MergeMode, Timestamp};
use agent_core::status::TaskStatus;
use agent_runtime::agentbus::{AgentBus, DelegationRequest, DelegationStatus};
use agent_runtime::history::HistoryLayer;

use super::rig::{ONE, PATIENCE, Rig, investigator, normal};
use crate::daemon::owner::fixture::agentbus_binary;

/// The unstructured lookup needs no commit from the worker.
const REQUEST: &str = r#"{"goal":"a look-up","workdir":"/tmp","steps":"ls","returns":"the list"}"#;

#[tokio::test]
async fn an_unreadable_bus_preserves_the_team_asleep_wake_and_reports_the_failure() {
    let (mut rig, team, _tasks, _request) = delegated_team().await;
    let directory = rig.home.root().join("bus");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("bus.lock"))
        .unwrap();
    // Transactions save by rename: holding their lock prevents a pending save repairing the corruption.
    lock.lock().unwrap();
    let saved = std::fs::read(directory.join("state.json")).unwrap();
    std::fs::write(directory.join("state.json"), "not json").unwrap();
    lock.unlock().unwrap();

    advance_and_look(&rig, 8).await;
    let wakes = rig.state().escalations().asleep_wakes(&team);

    lock.lock().unwrap();
    std::fs::write(directory.join("state.json"), saved).unwrap();
    lock.unlock().unwrap();
    rig.stop().await.unwrap();
    let reader = agent_runtime::history::Reader::open(&rig.home.history_file()).unwrap();
    let warnings: Vec<_> = reader
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|entry| {
            entry.event() == agent_core::log::LogEvent::BusDown
                && entry.team() == Some(&team)
                && entry.message()
                    == "the requests of the bus cannot be read: checking the sleeping team without worker requests"
        })
        .collect();
    assert!(wakes > 0, "an unreadable bus keeps the ordinary team-asleep behavior");
    assert!(
        !warnings.is_empty(),
        "the fallback reports the failed bus read with the team scope"
    );
    for warning in warnings {
        assert!(
            warning
                .fields()
                .get("error")
                .and_then(serde_json::Value::as_str)
                .is_some()
        );
    }
}

/// The bus used by the fake CLIs and by the daemon.
fn bus(rig: &Rig) -> AgentBus {
    AgentBus::new(
        agentbus_binary().to_str().unwrap().parse::<Program>().unwrap(),
        rig.home.root().to_str().unwrap().parse::<AbsolutePath>().unwrap(),
    )
}

/// A later heartbeat proves the look queued by the first heartbeat finished.
async fn looked_after(rig: &Rig, mark: Timestamp) {
    let alive = || match std::fs::read_to_string(rig.home.daemon_alive_file()) {
        Ok(text) => Some(text.trim().parse::<Timestamp>().unwrap()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => panic!("cannot read daemon heartbeat: {error}"),
    };
    rig.wait_for("a heartbeat after the clock advance", || {
        alive().is_some_and(|at| at >= mark)
    })
    .await;
    let first = alive().unwrap();
    rig.wait_for("a heartbeat after the queued look", || {
        alive().is_some_and(|at| at > first)
    })
    .await;
}

/// Advance the injected clock and wait for a complete look at the new time.
async fn advance_and_look(rig: &Rig, days: u32) {
    rig.advance_history_days(days);
    looked_after(rig, Timestamp::now(rig.clock_of()).unwrap()).await;
}

/// A sleeping lead and holder with one real bus request and a fake pool worker still running it.
async fn delegated_team() -> (Rig, TeamId, Vec<TaskId>, DelegationRequest) {
    let mut rig = Rig::new(
        &[
            normal("claude-lead", "sleep"),
            normal("claude-1", "ask-worker-unplanned:member"),
            investigator("inv-r1", "sleep"),
            investigator("inv-r2", "sleep"),
        ],
        1,
        true,
    )
    .await;
    rig.pin_turn_limit_clock();
    let root = rig.home.root().display();
    let config = std::fs::read_to_string(rig.home.config_file()).unwrap();
    let config = config
        .replace("[repos.example]\n", "[limits]\nwake_ups_per_message = 0\n[repos.example]\n")
        .replace("hang_minutes = 1\n", "hang_minutes = 100000\n")
        .replace("asleep_minutes = 100000\n", "asleep_minutes = 10000\n")
        .replace(
            "[tiers]\n",
            &format!(
                "[agents.glm-1]\ncli = \"claude\"\nargs = [\"--scenario\", \"hold-done:Looked it up.\", \"--as\", \"glm-1\", \
                 \"--home\", \"{root}\", \"--bus-bin\", \"{}\", \"--bus-dir\", \"{root}/bus\"]\n\
                 [tiers]\nworkers = [\"glm-1\"]\n",
                agentbus_binary().display(),
            ),
        );
    std::fs::write(rig.home.config_file(), config).unwrap();
    std::fs::create_dir(rig.home.root().join("fake-requests")).unwrap();
    std::fs::write(
        rig.home.root().join("fake-requests/member.jsonl"),
        format!("{REQUEST}\n"),
    )
    .unwrap();
    let layer = HistoryLayer::deferred(LogLevel::Info, rig.history_test_clock(), Secrets::default());
    rig.start_with_log_layer(layer).await;
    let (team, tasks) = rig
        .run(
            &["claude-lead", "claude-1"],
            ONE,
            MergeMode::Autopilot,
            Some("claude-lead"),
        )
        .await;
    for task in &tasks {
        rig.status_is(task, TaskStatus::Waiting).await;
    }
    let bus = bus(&rig);
    let request = tokio::time::timeout(PATIENCE, async {
        loop {
            let requests = bus.helper_dump(&tasks[1]).await.unwrap();
            if let Some(request) = requests
                .into_iter()
                .find(|request| request.status == DelegationStatus::Running)
            {
                let request = bus.helper_get(request.id).await.unwrap();
                if request.helper_task.is_some() {
                    break request;
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the fake pool worker started the holder's request");
    let task = request.helper_task.as_ref().unwrap();
    rig.wait_for("the pool worker entered its fake CLI", || rig.runs(task) == 1)
        .await;
    (rig, team, tasks, request)
}

/// Let the daemon settle the worker, then observe the same request read that recorded the quiet floor.
async fn finish_worker(rig: &Rig, team: &TeamId, request: &DelegationRequest) {
    std::fs::write(rig.home.root().join("fake-continue"), "continue\n").unwrap();
    let round = rig
        .state()
        .team(team)
        .unwrap()
        .round_of("1.1".parse().unwrap())
        .unwrap()
        .id()
        .clone();
    tokio::time::timeout(PATIENCE, async {
        loop {
            let reply = crate::client::Connection::connect(&rig.home.socket_file())
                .await
                .unwrap()
                .request(
                    Client::Cli,
                    Command::Show(ShowRequest {
                        target: Target::Round(round.clone()),
                    }),
                )
                .await
                .unwrap();
            let Reply::Round { round } = reply else {
                panic!("expected a round, got {reply:?}")
            };
            if !round
                .waiting
                .as_deref()
                .is_some_and(|line| line.starts_with("a pool worker's step"))
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the completed worker step was observed");
    assert_eq!(
        bus(rig).helper_get(request.id).await.unwrap().status,
        DelegationStatus::Done
    );
}

/// How many team-asleep notifications reached the human.
fn asleep_notices(rig: &Rig) -> usize {
    rig.notifications()
        .iter()
        .filter(|notice| notice.contains("sleeps with item 1.1 unfinished"))
        .count()
}

#[tokio::test]
async fn a_holder_waiting_for_its_running_worker_keeps_the_team_awake() {
    let (mut rig, team, tasks, _) = delegated_team().await;
    advance_and_look(&rig, 8).await;
    let wakes = rig.state().escalations().asleep_wakes(&team);
    let lead_runs = rig.state().find_task(&tasks[0]).unwrap().member.runs().len();
    let notices = asleep_notices(&rig);
    rig.stop().await.unwrap();

    assert_eq!(wakes, 0);
    assert_eq!(lead_runs, 1);
    assert_eq!(notices, 0);
}

#[tokio::test]
async fn the_asleep_count_starts_when_the_last_worker_step_ends() {
    let (mut rig, team, tasks, request) = delegated_team().await;
    advance_and_look(&rig, 8).await;
    let while_running = rig.state().escalations().asleep_wakes(&team);
    finish_worker(&rig, &team, &request).await;
    let immediately = rig.state().escalations().asleep_wakes(&team);
    advance_and_look(&rig, 3).await;
    let before_timeout = rig.state().escalations().asleep_wakes(&team);
    let holder_runs = rig.state().find_task(&tasks[1]).unwrap().member.runs().len();
    advance_and_look(&rig, 5).await;
    rig.state_where("the full new asleep timeout elapsed", |state| {
        state.escalations().asleep_wakes(&team) > 0
    })
    .await;
    rig.stop().await.unwrap();

    assert_eq!(while_running, 0);
    assert_eq!(holder_runs, 1, "a fresh holder run would hide the quiet floor");
    assert_eq!(immediately, 0);
    assert_eq!(before_timeout, 0);
    assert!(rig.state().escalations().asleep_wakes(&team) > 0);
}

#[tokio::test]
async fn a_round_with_a_worker_step_out_waits_for_the_worker() {
    let (mut rig, team, _, _) = delegated_team().await;
    let round = rig
        .state()
        .team(&team)
        .unwrap()
        .round_of("1.1".parse().unwrap())
        .unwrap()
        .id()
        .clone();
    let reply = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(
            Client::Cli,
            Command::Show(ShowRequest {
                target: Target::Round(round),
            }),
        )
        .await
        .unwrap();
    rig.stop().await.unwrap();
    let Reply::Round { round } = reply else {
        panic!("expected a round, got {reply:?}")
    };

    assert_eq!(
        round
            .waiting
            .as_deref()
            .map(|line| line.split(", owed by ").next().unwrap()),
        Some("a pool worker's step")
    );
}
