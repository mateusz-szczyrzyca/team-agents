//! Regressions for swap accounting and runs ending during a halt.

use super::super::fixture::Daemon;
use super::super::takeover::Takeover;
use super::*;
use crate::fixtures::{solo_state, task};
use agent_core::protocol::FailureKind;

#[tokio::test]
async fn harness_takeover_follows_a_human_swap() {
    let daemon = Daemon::new(&solo_state(), None);
    daemon.configure("[replacement]\nagents = [\"claude-1\"]\nreplacements = 1\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let reply = owner
        .swap_request(
            &Client::Cli,
            SwapRequest {
                task: task(1),
                agent: "claude-2".parse().unwrap(),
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
    let result = owner.take_over(&task(1), Role::Solo, Trouble::NoStatus).unwrap();
    assert_ne!(result, Takeover::Nobody);
    let member = owner.parts.state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.agent().name(), "claude-1");
    assert_eq!(
        member
            .past_holders()
            .iter()
            .map(|held| held.agent.name())
            .collect::<Vec<_>>(),
        ["claude-1", "claude-2"]
    );
    assert_eq!(member.harness_takeovers(), 1);
}
/// Leaves a naturally completed run queued for settlement while its task still appears running.
async fn swap_after_run_finished(scenario: &str) -> (super::super::Owner, Result<Reply, Failure>) {
    let daemon = Daemon::new(&solo_state(), None);
    let questions = daemon.home.task_dir(&task(1)).join("questions-1.md");
    daemon.scenario(1, &scenario.replace("QUESTIONS_PATH", &questions.to_string_lossy()));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.start_queued().await.unwrap();
    let (old_id, verdict) = tokio::time::timeout(std::time::Duration::from_secs(30), owner.runs.join_next_with_id())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let task_id = owner.running.remove(&old_id).unwrap();
    let handle = owner.runs.spawn(async move { verdict });
    owner.running.insert(handle.id(), task_id);
    let result = owner
        .swap_request(
            &Client::Cli,
            SwapRequest {
                task: task(1),
                agent: "claude-2".parse().unwrap(),
            },
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .expect("a run finishing during a swap must not stop the owner");
    (owner, result)
}

#[tokio::test]
async fn swap_refuses_a_run_that_finishes_done_during_halt() {
    let (owner, reply) = swap_after_run_finished("done").await;
    assert_eq!(reply, Err(SwapRefusal::Done { task: task(1) }.into()));
    let member = owner.parts.state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Done);
    assert_eq!(member.agent().name(), "claude-1");
    assert_eq!(member.past_holders(), []);
}

#[tokio::test]
async fn swap_preserves_questions_from_a_run_finishing_during_halt() {
    let (owner, reply) = swap_after_run_finished("questions QUESTIONS_PATH").await;
    assert_eq!(
        reply,
        Ok(Reply::Applied {
            tasks: vec![task(1)],
            entry: None,
        })
    );
    let member = owner.parts.state.find_task(&task(1)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Questions);
    assert_eq!(member.agent().name(), "claude-2");
    assert_eq!(member.questions().len(), 1);
    assert!(member.current_run().is_none());
}

#[tokio::test]
async fn swap_records_who_stopped_the_old_run_in_steps_and_control_history() {
    use agent_core::cli::ActivityEvent;
    use agent_core::history::{HistoryEvent, Record};
    use agent_core::protocol::{ControlAction, Target};
    use agent_runtime::history::Reader;

    for client in [
        Client::Cli,
        Client::Dashboard {
            login: "operator@example.com".parse().unwrap(),
        },
    ] {
        let daemon = Daemon::new(&solo_state(), None);
        daemon.scenario(1, "busy");
        let (owner, _sinks) = daemon.bare_owner().await;
        let settings = agent_runtime::settings::Settings::load(&daemon.home).await.unwrap();
        let opened = crate::daemon::history::open(&settings, &daemon.home).await;
        let mut owner = owner.with_history(opened.history);
        owner.start_queued().await.unwrap();
        let found = owner.parts.state.find_task(&task(1)).unwrap();
        let run = found.member.current_run().unwrap().id().clone();
        let team = found.team.id().clone();
        let reply = owner
            .swap_request(
                &client,
                SwapRequest {
                    task: task(1),
                    agent: "claude-2".parse().unwrap(),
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
        opened.writer.unwrap().close().unwrap();
        let reader = Reader::open(&daemon.home.history_file()).unwrap();
        let controls: Vec<_> = reader
            .steps(&run)
            .unwrap()
            .into_iter()
            .filter_map(|step| matches!(step.value.event, ActivityEvent::Control { .. }).then_some(step.value.event))
            .collect();
        assert_eq!(
            controls,
            [ActivityEvent::Control {
                action: ControlAction::Stop,
                by: client.clone()
            }]
        );
        let controls: Vec<_> = reader
            .team_records(&team)
            .unwrap()
            .into_iter()
            .filter_map(|row| match row.record {
                Record::Event(event) if matches!(event.event, HistoryEvent::Controlled { .. }) => Some(event.event),
                _ => None,
            })
            .collect();
        assert_eq!(
            controls,
            [HistoryEvent::Controlled {
                action: ControlAction::Stop,
                target: Target::Task(task(1)),
                by: client,
                tasks: vec![task(1)],
                decided_by: None,
            }]
        );
    }
}

#[tokio::test]
async fn swap_tests_refuses_a_closed_team_with_a_queued_task() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let found = owner.parts.state.find_task(&task(1)).unwrap();
    assert_eq!(found.member.status(), TaskStatus::Queued);
    let team = found.team.id().clone();
    owner.closed.insert(team);
    let request = SwapRequest {
        task: task(1),
        agent: "claude-2".parse().unwrap(),
    };
    assert_eq!(
        owner.check_swap_refusal(&request),
        Err(SwapRefusal::Done { task: task(1) }.into())
    );
}

#[tokio::test]
async fn swap_tests_refuses_a_done_task_in_an_open_team() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let team = owner.parts.state.find_task(&task(1)).unwrap().team.id().clone();
    assert!(!owner.closed.contains(&team));
    let (_, mut member) = owner.member_mut(&task(1)).unwrap();
    member.transition(TaskStatus::Running).unwrap();
    member.transition(TaskStatus::Done).unwrap();
    let request = SwapRequest {
        task: task(1),
        agent: "claude-2".parse().unwrap(),
    };
    assert_eq!(
        owner.check_swap_refusal(&request),
        Err(SwapRefusal::Done { task: task(1) }.into())
    );
}

#[tokio::test]
async fn swap_tests_names_the_request_of_a_worker_task_that_is_being_served() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let worker_task = task(4);
    owner.serving.insert(
        worker_task.clone(),
        super::super::teams::Served {
            request: agent_runtime::agentbus::RequestId::new(std::num::NonZeroU64::new(7).unwrap()),
            requester: "claude-1".parse().unwrap(),
            requester_task: task(1),
            worker: "claude-2".parse().unwrap(),
            started: crate::fixtures::at(0),
            base: None,
        },
    );
    let request = SwapRequest {
        task: worker_task.clone(),
        agent: "claude-2".parse().unwrap(),
    };
    assert_eq!(
        owner.check_swap_refusal(&request),
        Err(Failure {
            kind: FailureKind::NotFound,
            message: format!("{worker_task} is a worker's task (request H7 of claude-1): see `agent status --running`"),
        })
    );
    let made_up = SwapRequest {
        task: task(5),
        agent: "claude-2".parse().unwrap(),
    };
    assert_eq!(
        owner.check_swap_refusal(&made_up),
        Err(Failure {
            kind: FailureKind::NotFound,
            message: format!("there is no task {}", task(5)),
        })
    );
}

#[tokio::test]
async fn swap_records_its_stop_cause_in_run_ended() {
    let daemon = Daemon::new(&solo_state(), None);
    daemon.scenario(1, "busy");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let log = super::super::stop_log::StopLog::default();
    let _capture = log.subscribe();
    owner.start_queued().await.unwrap();

    let reply = owner
        .swap_request(
            &Client::Cli,
            SwapRequest {
                task: task(1),
                agent: "claude-2".parse().unwrap(),
            },
            agent_core::decide::control::DecidedBy::Human,
        )
        .await
        .unwrap()
        .unwrap();

    assert!(matches!(reply, Reply::Applied { .. }));
    assert_eq!(log.causes(), vec!["swap"]);
}

/// Configures account ownership without starting a daemon or a model CLI.
fn account_swap_daemon(target_account: &str) -> Daemon {
    let daemon = Daemon::new(&solo_state(), None);
    let path = daemon.config_file();
    let config = std::fs::read_to_string(&path).unwrap();
    assert!(config.contains("[agents.claude-1]\n"));
    assert!(config.contains("[agents.claude-2]\n"));
    let config = config
        .replace("[agents.claude-1]\n", "[agents.claude-1]\naccount = \"claude-main\"\n")
        .replace(
            "[agents.claude-2]\n",
            &format!("[agents.claude-2]\naccount = \"{target_account}\"\n"),
        );
    std::fs::write(path, config).unwrap();
    daemon.configure("[accounts.claude-main]\nowner = \"claude\"\nhold_at = 0.5\n");
    if target_account != "claude-main" {
        daemon.configure("[accounts.claude-other]\nowner = \"claude\"\nhold_at = 0.5\n");
    }
    daemon
}

/// Records an account refusal and the caller's corresponding task transition.
async fn pause_swap_account(owner: &mut Owner) -> Timestamp {
    use agent_core::state::RunEnd;

    let now = Timestamp::now(&owner.parts.clock).unwrap();
    let until = Timestamp::from_utc(now.as_utc().checked_add(time::Duration::hours(3)).unwrap()).unwrap();
    let located = owner.locate(&task(1)).unwrap();
    let handled = owner
        .pause_account(
            &task(1),
            &located,
            &RunEnd::QuotaExhausted { resets_at: Some(until) },
            now,
        )
        .await
        .unwrap();
    assert!(matches!(handled, super::super::accounts::AccountHandled::Paused { until: end, .. } if end >= until));
    let until = owner.wakes[&task(1)];
    owner
        .move_to(&task(1), &located.team, TaskStatus::Paused, &mut Vec::new())
        .unwrap();
    assert_eq!(owner.status_of(&task(1)).unwrap(), TaskStatus::Paused);
    assert!(owner.parts.state.tasks_held_by_account().any(|id| id == &task(1)));
    until
}

/// Swaps the fixture's solo task and checks the public request's applied reply.
async fn swap_paused_task(owner: &mut Owner) {
    let reply = owner
        .swap_request(
            &Client::Cli,
            SwapRequest {
                task: task(1),
                agent: "claude-2".parse().unwrap(),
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
    assert_eq!(
        owner.parts.state.find_task(&task(1)).unwrap().member.agent().name(),
        "claude-2"
    );
}

#[tokio::test]
async fn a_swap_of_an_account_paused_task_to_a_free_account_queues_it() {
    let daemon = account_swap_daemon("claude-other");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let until = pause_swap_account(&mut owner).await;

    swap_paused_task(&mut owner).await;

    assert_eq!(owner.status_of(&task(1)).unwrap(), TaskStatus::Queued);
    assert!(!owner.parts.state.tasks_held_by_account().any(|id| id == &task(1)));
    assert_eq!(owner.wakes.get(&task(1)), None);
    assert_eq!(
        owner
            .parts
            .state
            .account_pause(&"claude-main".parse().unwrap())
            .unwrap()
            .until,
        until
    );
}

#[tokio::test]
async fn a_swap_to_an_agent_of_the_same_paused_account_keeps_the_pause() {
    let daemon = account_swap_daemon("claude-main");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let until = pause_swap_account(&mut owner).await;

    swap_paused_task(&mut owner).await;

    assert_eq!(owner.status_of(&task(1)).unwrap(), TaskStatus::Paused);
    assert!(owner.parts.state.tasks_held_by_account().any(|id| id == &task(1)));
    assert_eq!(owner.wakes.get(&task(1)), Some(&until));
}

#[tokio::test]
async fn a_swap_to_an_agent_of_a_held_account_keeps_the_pause() {
    let daemon = account_swap_daemon("claude-other");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let until = pause_swap_account(&mut owner).await;
    owner
        .parts
        .state
        .record_account_hold("claude-other".parse().unwrap(), Some(until));

    swap_paused_task(&mut owner).await;

    assert_eq!(owner.status_of(&task(1)).unwrap(), TaskStatus::Paused);
    assert!(owner.parts.state.tasks_held_by_account().any(|id| id == &task(1)));
    assert_eq!(owner.wakes.get(&task(1)), Some(&until));
}

#[tokio::test]
async fn a_task_the_human_paused_stays_paused_after_a_swap() {
    use crate::daemon::control::Steer;
    use agent_core::protocol::Target;

    let daemon = account_swap_daemon("claude-other");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let reply = owner
        .control_request(
            &Client::Cli,
            Steer::Pause,
            &Target::Task(task(1)),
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

    swap_paused_task(&mut owner).await;

    assert_eq!(owner.status_of(&task(1)).unwrap(), TaskStatus::Paused);
    assert!(!owner.parts.state.tasks_held_by_account().any(|id| id == &task(1)));
    assert_eq!(owner.wakes.get(&task(1)), None);
}

#[tokio::test]
async fn a_swap_to_an_agent_of_another_paused_account_keeps_the_pause() {
    use agent_core::decide::limit::Limit;
    use agent_core::state::AccountPause;

    let daemon = account_swap_daemon("claude-other");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let until = pause_swap_account(&mut owner).await;
    owner.parts.state.record_account_pause(
        "claude-other".parse().unwrap(),
        Some(AccountPause {
            until,
            reason: Limit::RateLimit,
        }),
    );

    swap_paused_task(&mut owner).await;

    assert_eq!(owner.status_of(&task(1)).unwrap(), TaskStatus::Paused);
    assert!(owner.parts.state.tasks_held_by_account().any(|id| id == &task(1)));
    assert_eq!(owner.wakes.get(&task(1)), Some(&until));
}
