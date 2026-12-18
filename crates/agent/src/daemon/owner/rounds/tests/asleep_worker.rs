//! A delegated step keeps a sleeping team awake and owns the idle round's wait.

use agent_core::config::{AbsolutePath, Program, Secrets};
use agent_core::ids::{TaskId, TeamId};
use agent_core::log::LogLevel;
use agent_core::protocol::{Client, Command, Reply, ShowRequest, StatusRequest, Target};
use agent_core::state::{MergeMode, RunEnd};
use agent_core::status::{RunOutcome, TaskStatus};
use agent_runtime::agentbus::{AgentBus, DelegationRequest, DelegationStatus, DelegationUpdate};
use agent_runtime::history::{HistoryLayer, Reader};

use super::rig::{ONE, PATIENCE, Rig, investigator, normal};
use crate::daemon::owner::fixture::agentbus_binary;

/// The unstructured lookup needs no commit from the worker.
const REQUEST: &str = r#"{"goal":"a look-up","workdir":"/tmp","steps":"ls","returns":"the list"}"#;

/// The bus used by the fake CLIs and by the daemon.
fn bus(rig: &Rig) -> AgentBus {
    AgentBus::new(
        agentbus_binary().to_str().unwrap().parse::<Program>().unwrap(),
        rig.home.root().to_str().unwrap().parse::<AbsolutePath>().unwrap(),
    )
}

/// Status requests are served between owner turns, so their replies fence another look at the teams.
async fn looked_again(rig: &Rig) {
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
        .replace("hang_minutes = 1\n", "hang_minutes = 100000\n")
        .replace("asleep_minutes = 100000\n", "asleep_minutes = 10000\n")
        .replace(
            "[tiers]\n",
            &format!(
                "[agents.glm-1]\ncli = \"claude\"\nargs = [\"--scenario\", \"hold\", \"--as\", \"glm-1\", \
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
    looked_again(&rig).await;
    (rig, team, tasks, request)
}

/// End the fake worker's process asleep; its bus request remains open until the test completes the step.
async fn let_worker_sleep(rig: &Rig, request: &DelegationRequest) {
    let task = request.helper_task.as_ref().unwrap();
    std::fs::write(rig.worktree(task).join(".fake-continue"), "continue\n").unwrap();
    rig.wait_for("the pool worker ended SLEEPING", || {
        Reader::open(&rig.home.history_file())
            .unwrap()
            .runs_of_task(task)
            .unwrap()
            .iter()
            .any(|run| {
                matches!(
                    run.end.as_ref().map(|end| &end.value.end),
                    Some(RunEnd::Reported {
                        outcome: RunOutcome::Sleeping
                    })
                )
            })
    })
    .await;
    looked_again(rig).await;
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
    let (mut rig, team, tasks, request) = delegated_team().await;
    rig.advance_history_days(8);
    looked_again(&rig).await;
    let_worker_sleep(&rig, &request).await;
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
    let (mut rig, team, _, request) = delegated_team().await;
    rig.advance_history_days(8);
    looked_again(&rig).await;
    let_worker_sleep(&rig, &request).await;
    // Complete just the bus step, without delivering a result: the holder has not run again, so its old run cannot
    // accidentally provide the new quiet timestamp this regression demands.
    bus(&rig)
        .helper_set(
            request.id,
            &DelegationUpdate {
                status: Some(DelegationStatus::Done),
                task: None,
                summary: Some("the lookup ended".to_owned()),
            },
        )
        .await
        .unwrap();
    looked_again(&rig).await;
    let immediately = rig.state().escalations().asleep_wakes(&team);
    rig.advance_history_days(3);
    looked_again(&rig).await;
    let before_timeout = rig.state().escalations().asleep_wakes(&team);
    rig.advance_history_days(5);
    looked_again(&rig).await;
    rig.state_where("the full new asleep timeout elapsed", |state| {
        state.escalations().asleep_wakes(&team) > 0
    })
    .await;
    rig.stop().await.unwrap();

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
