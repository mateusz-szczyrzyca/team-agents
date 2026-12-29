//! Automatic assignment against a real bus, real repositories and an injected harness CLI.

use std::os::unix::fs::PermissionsExt as _;
use std::str::FromStr as _;
use std::sync::Arc;
use std::time::Duration;

use agent_core::config::{AbsolutePath, Program};
use agent_core::decide::worker_steps::{WorkerStep, WorkerSteps};
use agent_core::ids::RoundId;
use agent_core::state::split::{PartDefinition, SplitPlan};
use agent_core::state::{Crew, Member, MergeMode, NewRun, State, TaskListText, Team, TeamMembers};
use agent_runtime::agentbus::{BusTier, DelegationStatus, DelegationUpdate, MemberState, NewMember, NewTeam};
use agent_runtime::process::Supervisor;
use agent_runtime::run::{EngineParts, RunEngine, RunTimings};

use crate::daemon::owner::fixture::{Daemon, agentbus_binary, pair_state};
use crate::daemon::owner::{MAX_RUNS, Owner};
use crate::fixtures::{LIST, at, member, normal, run};
use crate::fixtures::{repo, task, team_id};

/// A permitted worker step with a machine-verifiable result.
const PLAN: &str = "Write files.\n\n1. Work\n[ ] 1.1 Write the first file\n    By: worker\n    Files: first.txt\n    Check: exists first.txt\n";

/// The same step without its `By: worker` mark: only the repository's `worker_paths` may give it to a worker.
const UNMARKED_PLAN: &str =
    "Write files.\n\n1. Work\n[ ] 1.1 Update the documentation\n    Files: README.md\n    Check: grep -q x README.md\n";

/// Creates the real worktree and a fake dispatcher whose delegation check accepts the plan.
fn setup(pool: bool, limit: u32) -> (Daemon, Program) {
    let daemon = Daemon::new(&pair_state(), Some(agentbus_binary()));
    let mut config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    if pool {
        config = config.replace(
            "[tiers]\n",
            "[agents.glm-1]\ncli = \"claude\"\n[tiers]\nworkers = [\"glm-1\"]\n",
        );
    }
    config = format!("{config}\n[workers]\nsteps_per_task = {limit}\n");
    std::fs::write(daemon.home.config_file(), config).unwrap();
    let worktree = daemon.home.worktree_dir(&repo(), &task(2));
    crate::recorded_worktree::create(&daemon.home, &worktree, "fixture\n");
    std::fs::create_dir_all(worktree.join(".agent")).unwrap();
    super::super::rig::git(&worktree, &["commit", "-q", "--allow-empty", "-m", "Base"]);
    std::fs::write(worktree.join(".agent/plan.md"), PLAN).unwrap();
    std::fs::create_dir_all(daemon.home.records_dir(&task(2))).unwrap();
    let dispatcher = daemon.home.root().join("agent");
    std::fs::write(&dispatcher, "#!/bin/sh\ncase \"$1\" in\n_delegation-check) printf 'ACCEPTED\\nThe marked step.\\n';;\n_dispatch-helpers) exit 0;;\nesac\n").unwrap();
    std::fs::set_permissions(&dispatcher, std::fs::Permissions::from_mode(0o755)).unwrap();
    (daemon, dispatcher.to_str().unwrap().parse().unwrap())
}

/// Registers the holder on the real bus; the pool worker is supplied by the configuration.
async fn register(owner: &Owner, daemon: &Daemon) {
    owner
        .parts
        .bus
        .team_create(&NewTeam {
            id: team_id(0),
            repo: repo(),
            lead: Some("claude-1".parse().unwrap()),
            members: [(
                "claude-2".parse().unwrap(),
                NewMember {
                    task: task(2),
                    branch: "main".parse().unwrap(),
                    worktree: daemon
                        .home
                        .worktree_dir(&repo(), &task(2))
                        .to_str()
                        .unwrap()
                        .parse()
                        .unwrap(),
                    tier: BusTier::Normal,
                    state: MemberState::Active,
                    provider: None,
                },
            )]
            .into(),
        })
        .await
        .unwrap();
}

/// Reads the persisted protocol, rather than private daemon state.
fn record(daemon: &Daemon) -> WorkerSteps {
    assert!(
        daemon.home.records_dir(&task(2)).join("worker-steps.json").exists(),
        "the harness must persist the worker-step record"
    );
    serde_json::from_slice(&std::fs::read(daemon.home.records_dir(&task(2)).join("worker-steps.json")).unwrap())
        .unwrap()
}

/// All bus messages, retained for assertions on the holder's notice.
fn messages(daemon: &Daemon) -> String {
    std::fs::read_to_string(daemon.home.root().join("bus/messages.jsonl")).unwrap()
}

#[tokio::test]
async fn member_gets_one_request_record_and_holder_notice() {
    let (daemon, dispatcher) = setup(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

    let requests = owner.parts.bus.helper_dump(&task(2)).await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].step, Some("1.1".parse().unwrap()));
    assert!(
        matches!(record(&daemon).steps.get(&"1.1".parse().unwrap()), Some(WorkerStep::Out { request, .. }) if request.0 == requests[0].id.number())
    );
    let notice = messages(&daemon);
    assert!(
        notice.contains("The harness gave step 1.1 of your plan to a worker (request H1)"),
        "{notice}"
    );
    assert!(notice.contains("first.txt"), "{notice}");
}

#[tokio::test]
async fn two_allowed_steps_are_given_one_per_look() {
    let (daemon, dispatcher) = setup(true, 2);
    let path = daemon.home.worktree_dir(&repo(), &task(2)).join(".agent/plan.md");
    std::fs::write(
        path,
        format!(
            "{PLAN}[ ] 1.2 Write the second file\n    By: worker\n    Files: second.txt\n    Check: exists second.txt\n"
        ),
    )
    .unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    let requests = owner.parts.bus.helper_dump(&task(2)).await.unwrap();
    assert_eq!(requests.len(), 1);
    owner
        .parts
        .bus
        .helper_set(
            requests[0].id,
            &DelegationUpdate {
                status: Some(DelegationStatus::Unclear),
                task: None,
                summary: Some("The holder must decide".to_owned()),
            },
        )
        .await
        .unwrap();
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    let requests = owner.parts.bus.helper_dump(&task(2)).await.unwrap();
    assert_eq!(
        requests.iter().map(|r| r.step).collect::<Vec<_>>(),
        vec![Some("1.1".parse().unwrap()), Some("1.2".parse().unwrap())]
    );
}

#[tokio::test]
async fn zero_limit_does_not_read_or_submit_worker_steps() {
    let (daemon, dispatcher) = setup(true, 0);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 0);
    assert!(!daemon.home.records_dir(&task(2)).join("worker-steps.json").exists());
}

#[tokio::test]
async fn missing_worker_tier_does_not_submit_steps() {
    let (daemon, dispatcher) = setup(false, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 0);
    assert!(!daemon.home.records_dir(&task(2)).join("worker-steps.json").exists());
}

#[tokio::test]
async fn no_free_worker_retains_first_waiting_time_without_a_request() {
    let (daemon, dispatcher) = setup(true, 2);
    // A task directory is the pool's admission fence for a worker occupied by another request.
    let busy = daemon.home.root().join("tasks/task-20261111-153101-busy");
    std::fs::create_dir_all(&busy).unwrap();
    std::fs::write(
        busy.join("request-workspace-1.json"),
        r#"{"worker":"glm-1","stage":"working"}"#,
    )
    .unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 0);
    let first = record(&daemon);
    assert!(
        matches!(first.steps.get(&"1.1".parse().unwrap()), Some(WorkerStep::Waiting { last_refusal, .. }) if last_refusal == "no_free_worker")
    );
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert_eq!(record(&daemon), first);
}

#[tokio::test]
async fn restart_after_bus_acceptance_recovers_out_without_a_second_request() {
    let (daemon, dispatcher) = setup(true, 2);
    let (mut owner, sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 1);
    // Recreate a crash after bus acceptance, before the Out record and submission claim are settled.
    std::fs::write(
        daemon.home.records_dir(&task(2)).join("worker-step-claims.json"),
        r#"["1.1"]"#,
    )
    .unwrap();
    std::fs::remove_file(daemon.home.records_dir(&task(2)).join("worker-steps.json")).unwrap();
    drop(owner);
    drop(sinks);
    let (mut restarted, _sinks) = daemon.bare_owner().await;
    restarted.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert_eq!(restarted.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 1);
    assert!(matches!(
        record(&daemon).steps.get(&"1.1".parse().unwrap()),
        Some(WorkerStep::Out { .. })
    ));
}

/// Provokes both automatic assignment events through production and checks their history rows.
pub(super) async fn record_worker_step_events(observed: &mut std::collections::BTreeSet<agent_core::log::LogEvent>) {
    use agent_core::config::Secrets;
    use agent_core::history::MaxTextBytes;
    use agent_core::log::{LogEvent, LogLevel};
    use agent_runtime::clock::SharedClock;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup, TracingReporter};
    use std::sync::Arc;
    use tracing::instrument::WithSubscriber as _;
    use tracing_subscriber::prelude::*;

    let (daemon, dispatcher) = setup(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    let path = daemon.home.root().join("assignment-events.db");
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
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    async {
        let busy = daemon.home.root().join("tasks/task-20261111-153101-busy");
        std::fs::create_dir_all(&busy).unwrap();
        let fence = busy.join("request-workspace-1.json");
        std::fs::write(&fence, r#"{"worker":"glm-1","stage":"working"}"#).unwrap();
        owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
        owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
        std::fs::remove_file(fence).unwrap();
        owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    }
    .with_subscriber(dispatch)
    .await;
    started.writer.close().unwrap();
    let rows = Reader::open(&path).unwrap().daemon_logs().unwrap();
    for event in [LogEvent::WorkerStepGiven, LogEvent::WorkerStepWaiting] {
        let matching: Vec<_> = rows.iter().filter(|row| row.event() == event).collect();
        assert_eq!(matching.len(), 1, "{rows:?}");
        assert_eq!(matching[0].level(), LogLevel::Info);
        assert_eq!(matching[0].task(), Some(&task(2)));
        observed.insert(event);
    }
}

#[tokio::test]
async fn permanent_refusal_is_retried_only_after_the_plan_changes() {
    let (daemon, dispatcher) = setup(true, 2);
    let calls = daemon.home.root().join("calls");
    let script = format!(
        "#!/bin/sh\nprintf 'call\\n' >> '{}'\nprintf 'REFUSED missing-files\\nInvalid files\\n'\n",
        calls.display()
    );
    std::fs::write(daemon.home.root().join("agent"), script).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);
    std::fs::write(
        daemon.home.worktree_dir(&repo(), &task(2)).join(".agent/plan.md"),
        format!("{PLAN}\n"),
    )
    .unwrap();
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 2);
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 0);
}

#[tokio::test]
async fn unrated_result_waits_without_submitting_the_next_step() {
    let (daemon, dispatcher) = setup(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    let first = owner.parts.bus.helper_dump(&task(2)).await.unwrap().remove(0);
    owner
        .parts
        .bus
        .helper_set(
            first.id,
            &DelegationUpdate {
                status: Some(DelegationStatus::Done),
                summary: Some("Committed the result".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    std::fs::write(
        daemon.home.worktree_dir(&repo(), &task(2)).join(".agent/plan.md"),
        format!(
            "{PLAN}[ ] 1.2 Write another file\n    By: worker\n    Files: second.txt\n    Check: exists second.txt\n"
        ),
    )
    .unwrap();
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 1);
    assert!(
        matches!(record(&daemon).steps.get(&"1.2".parse().unwrap()), Some(WorkerStep::Waiting { last_refusal, .. }) if last_refusal == "unrated_result")
    );
}

#[tokio::test]
async fn recovery_delivers_a_missing_holder_notice_before_another_assignment() {
    let (daemon, dispatcher) = setup(true, 2);
    let (mut owner, sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    // Recreate a crash after bus acceptance, before the Out record and submission claim are settled.
    std::fs::write(
        daemon.home.records_dir(&task(2)).join("worker-step-claims.json"),
        r#"["1.1"]"#,
    )
    .unwrap();
    for name in ["worker-steps.json", "worker-step-notices.json"] {
        let path = daemon.home.records_dir(&task(2)).join(name);
        if path.exists() {
            std::fs::remove_file(path).unwrap();
        }
    }
    let message_path = daemon.home.root().join("bus/messages.jsonl");
    std::fs::remove_file(&message_path).unwrap();
    drop(owner);
    drop(sinks);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert!(
        message_path.exists(),
        "recovering a queued step must also tell its holder"
    );
    let notice = messages(&daemon);
    assert!(notice.contains("The harness gave step 1.1 of your plan to a worker (request H1)"));
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert_eq!(messages(&daemon), notice);
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 1);
}

#[tokio::test]
async fn explicit_delegation_is_not_adopted_or_announced_by_automatic_recovery() {
    use agent_runtime::agentbus::{Delegation, StepRequest};

    let (daemon, dispatcher) = setup(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    let worktree = daemon.home.worktree_dir(&repo(), &task(2));
    let request = Delegation {
        team: team_id(0),
        requester: "claude-2".parse().unwrap(),
        task: task(2),
        repo: repo(),
        branch: "main".parse().unwrap(),
        worktree: worktree.to_str().unwrap().parse().unwrap(),
        dispatcher: dispatcher.clone(),
        request: "Write the first file".to_owned(),
        context: String::new(),
        step: Some(StepRequest {
            plan: worktree.join(".agent/plan.md").to_str().unwrap().parse().unwrap(),
            step: "1.1".parse().unwrap(),
            files: "first.txt".to_owned(),
            check: "exists first.txt".to_owned(),
            doing: "Write the first file".to_owned(),
            goal: "Write files".to_owned(),
            steps: "Write the first file".to_owned(),
            returns: "Commit first.txt".to_owned(),
        }),
    };
    owner
        .parts
        .bus
        .delegate_with_workers(&request, owner.parts.settings.config.worker_agents())
        .await
        .unwrap();
    let before = messages(&daemon);

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

    assert!(!daemon.home.records_dir(&task(2)).join("worker-steps.json").exists());
    assert_eq!(messages(&daemon), before);
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 1);
}

#[tokio::test]
async fn transient_bus_failure_is_retried_on_the_next_look() {
    let (daemon, dispatcher) = setup(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    let healthy_bus = owner.parts.bus.clone();
    owner.parts.bus = agent_runtime::agentbus::AgentBus::new(
        daemon
            .home
            .root()
            .join("temporarily-unavailable-bus")
            .to_str()
            .unwrap()
            .parse()
            .unwrap(),
        daemon.home.absolute_root().clone(),
    );

    let result = owner.give_worker_steps(&team_id(0), &dispatcher).await;

    assert!(
        matches!(result, Ok(())),
        "a holder's bus failure must not end the owner look: {result:?}"
    );
    owner.parts.bus = healthy_bus;
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 0);
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 1);
}

#[tokio::test]
async fn unreadable_plan_is_skipped_and_retried_after_repair() {
    let (daemon, dispatcher) = setup(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    let path = daemon.home.worktree_dir(&repo(), &task(2)).join(".agent/plan.md");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();

    let result = owner.give_worker_steps(&team_id(0), &dispatcher).await;

    assert!(
        matches!(result, Ok(())),
        "an unreadable plan must not end the owner look: {result:?}"
    );
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 0);
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(path, PLAN).unwrap();
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 1);
}

#[tokio::test]
async fn unreadable_or_invalid_sidecars_are_skipped_and_retried_after_repair() {
    for name in [
        "worker-steps.json",
        "worker-step-claims.json",
        "worker-step-refusals.json",
        "worker-step-notices.json",
    ] {
        for invalid_json in [false, true] {
            let (daemon, dispatcher) = setup(true, 2);
            let (mut owner, _sinks) = daemon.bare_owner().await;
            register(&owner, &daemon).await;
            let path = daemon.home.records_dir(&task(2)).join(name);
            if invalid_json {
                std::fs::write(&path, "{").unwrap();
            } else {
                std::fs::create_dir(&path).unwrap();
            }

            let result = owner.give_worker_steps(&team_id(0), &dispatcher).await;

            assert!(
                matches!(result, Ok(())),
                "{name} must not end the owner look: {result:?}"
            );
            assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 0);
            if invalid_json {
                std::fs::remove_file(&path).unwrap();
            } else {
                std::fs::remove_dir(&path).unwrap();
            }
            owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
            assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 1);
        }
    }
}

#[tokio::test]
async fn inactive_holders_do_not_receive_worker_steps() {
    use agent_core::status::TaskStatus;

    for status in [
        TaskStatus::Stopped,
        TaskStatus::Paused,
        TaskStatus::Failed,
        TaskStatus::Done,
    ] {
        let (daemon, dispatcher) = setup(true, 2);
        let (mut owner, _sinks) = daemon.bare_owner().await;
        register(&owner, &daemon).await;
        let (_, mut holder) = owner.parts.state.find_task_mut(&task(2)).unwrap();
        holder.transition(TaskStatus::Running).unwrap();
        holder.transition(status).unwrap();

        owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

        assert_eq!(
            owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(),
            0,
            "{status}"
        );
        assert!(
            !daemon
                .home
                .records_dir(&task(2))
                .join("worker-step-claims.json")
                .exists(),
            "{status}"
        );
    }
}

#[tokio::test]
async fn stopped_teams_do_not_receive_worker_steps() {
    use agent_core::status::TaskStatus;

    let (daemon, dispatcher) = setup(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    for id in [task(1), task(2)] {
        owner
            .parts
            .state
            .find_task_mut(&id)
            .unwrap()
            .1
            .transition(TaskStatus::Stopped)
            .unwrap();
    }
    assert!(crate::daemon::owner::round_state::is_stopped(
        owner.parts.state.team(&team_id(0)).unwrap()
    ));

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 0);
    assert!(
        !daemon
            .home
            .records_dir(&task(2))
            .join("worker-step-claims.json")
            .exists()
    );
}

#[tokio::test]
async fn successful_assignment_retires_submission_claims_including_after_restart() {
    let (daemon, dispatcher) = setup(true, 2);
    let (mut owner, sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    let path = daemon.home.records_dir(&task(2)).join("worker-step-claims.json");
    assert_eq!(
        serde_json::from_slice::<std::collections::BTreeSet<agent_core::ids::ItemId>>(&std::fs::read(&path).unwrap())
            .unwrap(),
        std::collections::BTreeSet::new()
    );
    // Recreate a stop after saving Out, before retiring the claim.
    std::fs::write(&path, r#"["1.1"]"#).unwrap();
    drop(owner);
    drop(sinks);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

    assert_eq!(
        serde_json::from_slice::<std::collections::BTreeSet<agent_core::ids::ItemId>>(&std::fs::read(path).unwrap())
            .unwrap(),
        std::collections::BTreeSet::new()
    );
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 1);
}

#[tokio::test]
async fn permanent_refusal_retires_the_submission_claim() {
    let (daemon, dispatcher) = setup(true, 2);
    std::fs::write(
        daemon.home.root().join("agent"),
        "#!/bin/sh\nprintf 'REFUSED missing-files\\nInvalid files\\n'\n",
    )
    .unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

    let path = daemon.home.records_dir(&task(2)).join("worker-step-claims.json");
    assert_eq!(
        serde_json::from_slice::<std::collections::BTreeSet<agent_core::ids::ItemId>>(&std::fs::read(path).unwrap())
            .unwrap(),
        std::collections::BTreeSet::new()
    );
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 0);
}

#[tokio::test]
async fn waiting_refusal_does_not_adopt_a_later_explicit_delegation() {
    use agent_runtime::agentbus::{Delegation, StepRequest};

    let (daemon, dispatcher) = setup(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    let busy = daemon.home.root().join("tasks/task-20261111-153101-busy");
    std::fs::create_dir_all(&busy).unwrap();
    let fence = busy.join("request-workspace-1.json");
    std::fs::write(&fence, r#"{"worker":"glm-1","stage":"working"}"#).unwrap();
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    let before = record(&daemon);
    let claims = daemon.home.records_dir(&task(2)).join("worker-step-claims.json");
    assert_eq!(
        serde_json::from_slice::<std::collections::BTreeSet<agent_core::ids::ItemId>>(&std::fs::read(claims).unwrap())
            .unwrap(),
        std::collections::BTreeSet::new()
    );
    std::fs::remove_file(fence).unwrap();
    let worktree = daemon.home.worktree_dir(&repo(), &task(2));
    let request = Delegation {
        team: team_id(0),
        requester: "claude-2".parse().unwrap(),
        task: task(2),
        repo: repo(),
        branch: "main".parse().unwrap(),
        worktree: worktree.to_str().unwrap().parse().unwrap(),
        dispatcher: dispatcher.clone(),
        request: "Write the first file".to_owned(),
        context: String::new(),
        step: Some(StepRequest {
            plan: worktree.join(".agent/plan.md").to_str().unwrap().parse().unwrap(),
            step: "1.1".parse().unwrap(),
            files: "first.txt".to_owned(),
            check: "exists first.txt".to_owned(),
            doing: "Write the first file".to_owned(),
            goal: "Write files".to_owned(),
            steps: "Write the first file".to_owned(),
            returns: "Commit first.txt".to_owned(),
        }),
    };
    owner
        .parts
        .bus
        .delegate_with_workers(&request, owner.parts.settings.config.worker_agents())
        .await
        .unwrap();
    let notice = messages(&daemon);

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

    assert_eq!(record(&daemon), before);
    assert_eq!(messages(&daemon), notice);
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 1);
}

#[tokio::test]
async fn owner_look_uses_the_configured_harness_binary_directory() {
    use agent_runtime::process::Supervisor;
    use agent_runtime::run::{EngineParts, RunEngine, RunTimings};
    use std::sync::Arc;
    use std::time::Duration;

    let (daemon, _dispatcher) = setup(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    let marker = daemon.home.root().join("configured-dispatcher-used");
    std::fs::write(
        daemon.home.root().join("agent"),
        format!("#!/bin/sh\ncase \"$1\" in\n_delegation-check) printf 'configured\\n' > '{}'; printf 'ACCEPTED\\nThe marked step.\\n';;\n_dispatch-helpers) exit 0;;\nesac\n", marker.display()),
    ).unwrap();
    owner.parts.engine = RunEngine::new(EngineParts {
        store: Arc::clone(&owner.parts.store),
        texts: Arc::clone(&owner.parts.texts),
        config: Arc::new(owner.parts.settings.config.clone()),
        secrets: Arc::new(owner.parts.settings.secrets.clone()),
        supervisor: Supervisor::new(crate::daemon::owner::MAX_RUNS),
        clock: owner.parts.clock.clone(),
        local_offset: time::UtcOffset::UTC,
        timings: RunTimings {
            poll: Duration::from_millis(20),
            hang: Duration::from_secs(1),
            stop_grace: Duration::from_secs(5),
        },
        agent_binary_dir: daemon.home.absolute_root().clone(),
    });

    owner.look_at_worker_steps(&team_id(0)).await.unwrap();

    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 1);
    assert_eq!(std::fs::read_to_string(marker).unwrap(), "configured\n");
    assert!(matches!(
        record(&daemon).steps.get(&"1.1".parse().unwrap()),
        Some(WorkerStep::Out { .. })
    ));
}

/// Occupies the only pool worker without launching a real agent CLI.
fn occupy_hand_back_worker(daemon: &Daemon) -> std::path::PathBuf {
    let busy = daemon.home.root().join("tasks/task-20261111-153101-busy");
    std::fs::create_dir_all(&busy).unwrap();
    let fence = busy.join("request-workspace-1.json");
    std::fs::write(&fence, r#"{"worker":"glm-1","stage":"working"}"#).unwrap();
    fence
}

#[tokio::test]
async fn automatic_worker_steps_waiting_deadline_returns_once_across_restart() {
    use agent_core::decide::worker_steps::HandBack;

    let (daemon, dispatcher) = setup(true, 2);
    let fence = occupy_hand_back_worker(&daemon);
    let (mut owner, sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    daemon.clock.advance(time::Duration::minutes(29));
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert!(matches!(
        record(&daemon).steps.get(&"1.1".parse().unwrap()),
        Some(WorkerStep::Waiting { .. })
    ));
    let before = messages(&daemon);
    daemon.clock.advance(time::Duration::minutes(1));
    // A worker becoming free at the deadline must not take the returned step.
    std::fs::remove_file(fence).unwrap();

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

    assert!(matches!(
        record(&daemon).steps.get(&"1.1".parse().unwrap()),
        Some(WorkerStep::HandedBack {
            why: HandBack::NoWorker,
            ..
        })
    ));
    let notice = messages(&daemon);
    assert_eq!(notice.lines().count(), before.lines().count() + 1);
    assert!(notice.contains("Step 1.1 of your plan is yours again: no worker was free for 30 minutes (last answer: no_free_worker). Do it yourself; the harness will not give it to a worker again."), "{notice}");
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 0);
    drop(owner);
    drop(sinks);
    let (mut restarted, _sinks) = daemon.bare_owner().await;
    restarted.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert_eq!(messages(&daemon), notice);
    assert_eq!(restarted.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 0);
    assert!(matches!(
        record(&daemon).steps.get(&"1.1".parse().unwrap()),
        Some(WorkerStep::HandedBack {
            why: HandBack::NoWorker,
            ..
        })
    ));
}

#[tokio::test]
async fn automatic_worker_steps_failed_last_try_returns_with_request_reason() {
    use agent_core::decide::worker_steps::HandBack;

    let (daemon, dispatcher) = setup(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    let requests = owner.parts.bus.helper_dump(&task(2)).await.unwrap();
    owner
        .parts
        .bus
        .helper_set(
            requests[0].id,
            &DelegationUpdate {
                status: Some(DelegationStatus::Failed),
                task: None,
                summary: Some("Both worker results were wrong".to_owned()),
            },
        )
        .await
        .unwrap();
    let before = messages(&daemon);

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

    assert!(matches!(
        record(&daemon).steps.get(&"1.1".parse().unwrap()),
        Some(WorkerStep::HandedBack {
            why: HandBack::TriesFailed,
            ..
        })
    ));
    let notice = messages(&daemon);
    assert_eq!(notice.lines().count(), before.lines().count() + 1);
    assert!(notice.contains("Step 1.1 of your plan is yours again: two workers' results were wrong — read the result messages of request H1. Do it yourself; the harness will not give it to a worker again."), "{notice}");
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert_eq!(messages(&daemon), notice);
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 1);
}

#[tokio::test]
async fn automatic_worker_steps_zero_wait_keeps_waiting_and_allows_later_assignment() {
    let (daemon, dispatcher) = setup(true, 2);
    let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    std::fs::write(daemon.home.config_file(), format!("{config}step_wait_minutes = 0\n")).unwrap();
    let fence = occupy_hand_back_worker(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    let first = record(&daemon);
    let before = messages(&daemon);
    daemon.clock.advance(time::Duration::days(365));

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

    assert_eq!(record(&daemon), first);
    assert_eq!(messages(&daemon), before);
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 0);
    std::fs::remove_file(fence).unwrap();
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert!(matches!(
        record(&daemon).steps.get(&"1.1".parse().unwrap()),
        Some(WorkerStep::Out { .. })
    ));
}

/// Provokes the hand-back event through a real owner look for the exhaustive log test.
pub(super) async fn record_worker_step_hand_back_event(
    observed: &mut std::collections::BTreeSet<agent_core::log::LogEvent>,
) {
    use agent_core::config::Secrets;
    use agent_core::history::MaxTextBytes;
    use agent_core::log::{LogEvent, LogLevel};
    use agent_runtime::clock::SharedClock;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup, TracingReporter};
    use std::sync::Arc;
    use tracing::instrument::WithSubscriber as _;
    use tracing_subscriber::prelude::*;

    let (daemon, dispatcher) = setup(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    let path = daemon.home.root().join("hand-back-event.db");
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
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    async {
        let fence = occupy_hand_back_worker(&daemon);
        owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
        daemon.clock.advance(time::Duration::minutes(30));
        std::fs::remove_file(fence).unwrap();
        owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
        owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    }
    .with_subscriber(dispatch)
    .await;
    started.writer.close().unwrap();
    let rows = Reader::open(&path).unwrap().daemon_logs().unwrap();
    let matching: Vec<_> = rows
        .iter()
        .filter(|row| row.event() == LogEvent::WorkerStepHandedBack)
        .collect();
    assert_eq!(matching.len(), 1, "{rows:?}");
    assert_eq!(matching[0].level(), LogLevel::Info);
    assert_eq!(matching[0].task(), Some(&task(2)));
    observed.insert(LogEvent::WorkerStepHandedBack);
}

#[tokio::test]
async fn automatic_worker_steps_explicit_non_failed_request_survives_waiting_deadline() {
    use agent_runtime::agentbus::{Delegation, StepRequest};

    for status in [
        DelegationStatus::Queued,
        DelegationStatus::Starting,
        DelegationStatus::Running,
        DelegationStatus::Done,
        DelegationStatus::Unclear,
    ] {
        let (daemon, dispatcher) = setup(true, 2);
        let (mut owner, sinks) = daemon.bare_owner().await;
        register(&owner, &daemon).await;
        let fence = occupy_hand_back_worker(&daemon);
        owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
        let before = record(&daemon);
        std::fs::remove_file(fence).unwrap();
        let worktree = daemon.home.worktree_dir(&repo(), &task(2));
        let request = Delegation {
            team: team_id(0),
            requester: "claude-2".parse().unwrap(),
            task: task(2),
            repo: repo(),
            branch: "main".parse().unwrap(),
            worktree: worktree.to_str().unwrap().parse().unwrap(),
            dispatcher: dispatcher.clone(),
            request: "Write the first file".to_owned(),
            context: String::new(),
            step: Some(StepRequest {
                plan: worktree.join(".agent/plan.md").to_str().unwrap().parse().unwrap(),
                step: "1.1".parse().unwrap(),
                files: "first.txt".to_owned(),
                check: "exists first.txt".to_owned(),
                doing: "Write the first file".to_owned(),
                goal: "Write files".to_owned(),
                steps: "Write the first file".to_owned(),
                returns: "Commit first.txt".to_owned(),
            }),
        };
        let id = owner
            .parts
            .bus
            .delegate_with_workers(&request, owner.parts.settings.config.worker_agents())
            .await
            .unwrap();
        owner
            .parts
            .bus
            .helper_set(
                id,
                &DelegationUpdate {
                    status: Some(status),
                    task: None,
                    summary: None,
                },
            )
            .await
            .unwrap();
        let requests = owner.parts.bus.helper_dump(&task(2)).await.unwrap();
        let notice = messages(&daemon);
        daemon.clock.advance(time::Duration::minutes(30));

        owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

        assert_eq!(record(&daemon), before, "{status:?}");
        assert_eq!(messages(&daemon), notice, "{status:?}");
        assert_eq!(
            owner.parts.bus.helper_dump(&task(2)).await.unwrap(),
            requests,
            "{status:?}"
        );
        assert!(
            !daemon
                .home
                .records_dir(&task(2))
                .join("worker-step-returns.json")
                .exists()
        );
        drop(owner);
        drop(sinks);
        let (mut restarted, _sinks) = daemon.bare_owner().await;
        restarted.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
        assert_eq!(record(&daemon), before, "{status:?}");
        assert_eq!(messages(&daemon), notice, "{status:?}");
        assert_eq!(
            restarted.parts.bus.helper_dump(&task(2)).await.unwrap(),
            requests,
            "{status:?}"
        );
    }
}

#[tokio::test]
async fn automatic_worker_steps_do_not_return_steps_no_longer_todo_in_the_plan() {
    for changed_plan in [
        PLAN.replace("[ ]", "[x]"),
        PLAN.replace("[ ]", "[-]"),
        PLAN.replace("[ ]", "[>]"),
        "Write files.\n\n1. Work\n[x] 1.2 A different completed step\n".to_owned(),
    ] {
        for failed_request in [false, true] {
            let (daemon, dispatcher) = setup(true, 2);
            let (mut owner, sinks) = daemon.bare_owner().await;
            register(&owner, &daemon).await;
            if !failed_request {
                occupy_hand_back_worker(&daemon);
            }
            owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
            if failed_request {
                let request = owner.parts.bus.helper_dump(&task(2)).await.unwrap()[0].id;
                owner
                    .parts
                    .bus
                    .helper_set(
                        request,
                        &DelegationUpdate {
                            status: Some(DelegationStatus::Failed),
                            task: None,
                            summary: Some("Both worker results were wrong".to_owned()),
                        },
                    )
                    .await
                    .unwrap();
            }
            let before = record(&daemon);
            let notices = messages(&daemon);
            let requests = owner.parts.bus.helper_dump(&task(2)).await.unwrap();
            std::fs::write(
                daemon.home.worktree_dir(&repo(), &task(2)).join(".agent/plan.md"),
                &changed_plan,
            )
            .unwrap();
            daemon.clock.advance(time::Duration::minutes(30));

            owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

            assert_eq!(record(&daemon), before, "{changed_plan} failed={failed_request}");
            assert_eq!(messages(&daemon), notices, "{changed_plan} failed={failed_request}");
            assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap(), requests);
            assert!(
                !daemon
                    .home
                    .records_dir(&task(2))
                    .join("worker-step-returns.json")
                    .exists()
            );
            drop(owner);
            drop(sinks);
            let (mut restarted, _sinks) = daemon.bare_owner().await;
            restarted.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
            assert_eq!(record(&daemon), before, "{changed_plan} failed={failed_request}");
            assert_eq!(messages(&daemon), notices, "{changed_plan} failed={failed_request}");
            assert_eq!(restarted.parts.bus.helper_dump(&task(2)).await.unwrap(), requests);
        }
    }
}

#[tokio::test]
async fn records_worker_assignment_refreshes_an_untrusted_guard_copy() {
    let (daemon, dispatcher) = setup(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    std::fs::create_dir_all(daemon.home.task_dir(&task(2))).unwrap();
    let copy = daemon.home.task_dir(&task(2)).join("worker-steps.json");
    std::fs::write(&copy, "forged copy").unwrap();
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    let trusted = record(&daemon);
    assert_eq!(
        serde_json::from_slice::<WorkerSteps>(&std::fs::read(&copy).unwrap()).unwrap(),
        trusted
    );
    std::fs::write(&copy, "forged again").unwrap();
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert_eq!(record(&daemon), trusted);
    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 1);
}

/// An unmarked step whose files are all named by the repository's `worker_paths` is given to a worker as if marked.
#[tokio::test]
async fn unmarked_documentation_step_goes_to_a_worker() {
    let (daemon, dispatcher) = setup(true, 2);
    daemon.append_config(&format!("[repos.{}.checks]\nworker_paths = [\"README.md\"]\n", repo()));
    let path = daemon.home.worktree_dir(&repo(), &task(2)).join(".agent/plan.md");
    std::fs::write(&path, UNMARKED_PLAN).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

    let requests = owner.parts.bus.helper_dump(&task(2)).await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].step, Some("1.1".parse().unwrap()));
    assert!(
        matches!(record(&daemon).steps.get(&"1.1".parse().unwrap()), Some(WorkerStep::Out { request, .. }) if request.0 == requests[0].id.number())
    );
    let notice = messages(&daemon);
    assert!(
        notice.contains("The harness gave step 1.1 of your plan to a worker (request H1)"),
        "{notice}"
    );
    assert!(notice.contains("README.md"), "{notice}");
}

/// Without `worker_paths` in its repository's configuration, an unmarked step stays with its holder.
#[tokio::test]
async fn unmarked_step_stays_without_worker_paths() {
    let (daemon, dispatcher) = setup(true, 2);
    let path = daemon.home.worktree_dir(&repo(), &task(2)).join(".agent/plan.md");
    std::fs::write(&path, UNMARKED_PLAN).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

    assert_eq!(owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(), 0);
    assert!(!daemon.home.records_dir(&task(2)).join("worker-steps.json").exists());
}

#[tokio::test]
async fn a_finished_request_of_an_earlier_item_does_not_hold_back_the_same_step_number() {
    let (daemon, dispatcher) = setup(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;
    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    let first = owner.parts.bus.helper_dump(&task(2)).await.unwrap().remove(0);
    owner
        .parts
        .bus
        .helper_set(
            first.id,
            &DelegationUpdate {
                status: Some(DelegationStatus::Done),
                task: None,
                summary: Some("The earlier item's step is done".to_owned()),
            },
        )
        .await
        .unwrap();
    // The holder rated it while it worked on the earlier item: an unrated result would refuse every new request.
    owner
        .parts
        .bus
        .helper_rate(
            first.id,
            agent_runtime::agentbus::HelperVerdict::Used,
            "Used as it came",
        )
        .await
        .unwrap();
    // The holder moved to the next item: the harness forgot the step records and kept the floor (#1007).
    let directory = daemon.home.records_dir(&task(2));
    for name in [
        "worker-step-claims.json",
        "worker-steps.json",
        "worker-step-notices.json",
        "worker-step-returns.json",
    ] {
        match std::fs::remove_file(directory.join(name)) {
            Ok(()) => {}
            // Not every record exists after one assignment; the next item starts without all of them.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("cannot remove {name}: {error}"),
        }
    }
    std::fs::write(
        directory.join("worker-step-floor.json"),
        format!(r#"{{"request":{}}}"#, first.id.number()),
    )
    .unwrap();

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

    let requests = owner.parts.bus.helper_dump(&task(2)).await.unwrap();
    assert_eq!(
        requests.iter().map(|r| r.step).collect::<Vec<_>>(),
        vec![Some("1.1".parse().unwrap()), Some("1.1".parse().unwrap())]
    );
    assert!(
        matches!(record(&daemon).steps.get(&"1.1".parse().unwrap()), Some(WorkerStep::Out { request, .. }) if request.0 == requests[1].id.number())
    );
}

// Rule: `[workers] steps_per_task = 2` in the rules file of the repository gives its plan's worker step to a worker,
// although the global configuration allows no worker step.
#[tokio::test]
async fn the_steps_per_task_of_the_rules_file_give_the_worker_step() {
    let (daemon, dispatcher) = setup(true, 0);
    daemon.rules("[workers]\nsteps_per_task = 2\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

    let requests = owner.parts.bus.helper_dump(&task(2)).await.unwrap();
    assert_eq!(
        requests.len(),
        1,
        "the rules file of the repository allows one worker step"
    );
}

// Rule: `[workers] steps_per_task = 0` in the rules file of another repository does not stop the worker step of this
// repository, which keeps the global limit of two.
#[tokio::test]
async fn the_steps_per_task_of_another_repositorys_rules_file_keep_the_global_limit() {
    let (daemon, dispatcher) = setup(true, 2);
    daemon.append_config("\n[repos.other]\nbase_branch = \"main\"\ngate = [\"true\"]\n");
    std::fs::create_dir_all(daemon.home.rules_dir()).unwrap();
    std::fs::write(
        daemon.home.rules_dir().join("other.toml"),
        "[workers]\nsteps_per_task = 0\n",
    )
    .unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

    let requests = owner.parts.bus.helper_dump(&task(2)).await.unwrap();
    assert_eq!(requests.len(), 1, "the global limit of two gives the step");
}

// Rule: `[workers] steps_per_task = 0` in the rules file of the repository gives no worker step to its plan, although
// the global configuration allows two: the delegation of the team's steps is off for that repository.
#[tokio::test]
async fn the_zero_steps_per_task_of_the_rules_file_gives_no_worker_step() {
    let (daemon, dispatcher) = setup(true, 2);
    daemon.rules("[workers]\nsteps_per_task = 0\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

    let requests = owner.parts.bus.helper_dump(&task(2)).await.unwrap();
    assert_eq!(
        requests.len(),
        0,
        "the rules file of the repository allows no worker step"
    );
}

// Rule: the look at the worker steps of a team reads the same `steps_per_task = 0` of its repository's rules file, so it
// gives no worker step either.
#[tokio::test]
async fn the_zero_steps_per_task_of_the_rules_file_is_seen_by_the_look_at_the_steps() {
    let (daemon, _dispatcher) = setup(true, 2);
    daemon.rules("[workers]\nsteps_per_task = 0\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;

    owner.look_at_worker_steps(&team_id(0)).await.unwrap();

    let requests = owner.parts.bus.helper_dump(&task(2)).await.unwrap();
    assert_eq!(
        requests.len(),
        0,
        "the look gives no worker step when the rules file allows none"
    );
}

/// Writes the worker-step record of task 2 as the harness would have left it before the rules file gave `steps_per_task = 0`.
fn seed_record(
    daemon: &Daemon,
    steps: std::collections::BTreeMap<agent_core::decide::worker_steps::StepId, WorkerStep>,
) {
    let bytes = serde_json::to_vec(&WorkerSteps { steps }).unwrap();
    std::fs::write(daemon.home.records_dir(&task(2)).join("worker-steps.json"), bytes).unwrap();
}

// Rule: `[workers] steps_per_task = 0` in the rules of `team-agents` stops the team's worker steps even for an accepted
// assignment whose holder notice is still pending: nothing is delivered. The global limit of 2 would deliver it.
#[tokio::test]
async fn the_zero_steps_per_task_of_the_rules_file_keeps_a_pending_assignment_notice_undelivered() {
    let (daemon, dispatcher) = setup(true, 2);
    daemon.rules("[workers]\nsteps_per_task = 0\n");
    let request = agent_core::decide::worker_steps::RequestId(std::num::NonZeroU64::new(7).unwrap());
    let steps = std::collections::BTreeMap::from([(
        "1.1".parse().unwrap(),
        WorkerStep::Out {
            request,
            given: crate::fixtures::at(0),
        },
    )]);
    seed_record(&daemon, steps.clone());
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

    assert_eq!(record(&daemon), WorkerSteps { steps }, "the record changed");
    assert!(
        !daemon
            .home
            .records_dir(&task(2))
            .join("worker-step-notices.json")
            .exists(),
        "the holder notice of the assignment was delivered"
    );
}

// Rule: the look at the worker steps reads the same `steps_per_task = 0` of the rules file, so a hand-back whose notice is
// still pending is not sent to the holder. The global limit of 2 would send it.
#[tokio::test]
async fn the_zero_steps_per_task_of_the_rules_file_keeps_a_pending_hand_back_notice_unsent() {
    let (daemon, _dispatcher) = setup(true, 2);
    daemon.rules("[workers]\nsteps_per_task = 0\n");
    let steps = std::collections::BTreeMap::from([(
        "1.1".parse().unwrap(),
        WorkerStep::HandedBack {
            at: crate::fixtures::at(0),
            why: agent_core::decide::worker_steps::HandBack::NoWorker,
        },
    )]);
    seed_record(&daemon, steps.clone());
    let returns = agent_core::decide::worker_steps::WorkerStepReturns {
        notices: std::collections::BTreeMap::from([(
            "1.1".parse().unwrap(),
            agent_core::decide::worker_steps::ReturnNotice {
                at: crate::fixtures::at(0),
                why: agent_core::decide::worker_steps::HandBack::NoWorker,
                reason: "no worker took the step".to_owned(),
                delivery: agent_core::decide::worker_steps::ReturnDelivery::Pending,
            },
        )]),
    };
    let returns_path = daemon.home.records_dir(&task(2)).join("worker-step-returns.json");
    std::fs::write(&returns_path, serde_json::to_vec(&returns).unwrap()).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;

    owner.look_at_worker_steps(&team_id(0)).await.unwrap();

    let kept: agent_core::decide::worker_steps::WorkerStepReturns =
        serde_json::from_slice(&std::fs::read(&returns_path).unwrap()).unwrap();
    assert_eq!(kept, returns, "the notice of the hand-back changed");
    assert!(
        !messages(&daemon).contains("no worker took the step"),
        "the hand-back notice was sent to the holder"
    );
}

/// Points the owner's run engine at `dir`, where the fake `agent` of the test is: the look at the worker steps starts its
/// dispatcher from the engine's directory, and a test process has no `agent` beside its own executable.
fn point_the_engine_at(owner: &mut Owner, dir: &std::path::Path) {
    let dir = AbsolutePath::from_str(dir.to_str().expect("the test directory is UTF-8"))
        .expect("the test directory is absolute");
    owner.parts.engine = RunEngine::new(EngineParts {
        store: Arc::clone(&owner.parts.store),
        texts: Arc::clone(&owner.parts.texts),
        config: Arc::new(owner.parts.settings.config.clone()),
        secrets: Arc::new(owner.parts.settings.secrets.clone()),
        supervisor: Supervisor::new(MAX_RUNS),
        clock: owner.parts.clock.clone(),
        local_offset: time::UtcOffset::UTC,
        timings: RunTimings {
            poll: Duration::from_millis(20),
            hang: Duration::from_secs(5),
            stop_grace: Duration::from_secs(5),
        },
        agent_binary_dir: dir,
    });
}

// Rule: `[workers] steps_per_task = 2` in the rules file of the repository lets the look at the steps give its worker
// step, although the global configuration allows none: the look reads the repository's bound before it gives anything.
#[tokio::test]
async fn the_steps_per_task_of_the_rules_file_let_the_look_give_the_worker_step() {
    let (daemon, _dispatcher) = setup(true, 0);
    daemon.rules("[workers]\nsteps_per_task = 2\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    point_the_engine_at(&mut owner, daemon.home.root());
    register(&owner, &daemon).await;

    owner.look_at_worker_steps(&team_id(0)).await.unwrap();

    let requests = owner.parts.bus.helper_dump(&task(2)).await.unwrap();
    assert_eq!(
        requests.len(),
        1,
        "the look gives one worker step when the rules file of the repository allows one"
    );
}

/// The plan of the next part of a split: the same step number, another step.
const NEXT_PART_PLAN: &str = "Write files.\n\n1. Work\n[ ] 1.1 Write the second file\n    By: worker\n    Files: second.txt\n    Check: exists second.txt\n";

/// The round of the first part of the split of item 1.1.
fn round_of_first_part() -> RoundId {
    "round-20261111-153001-k3x9".parse().unwrap()
}

/// The round of the second part of the split of item 1.1.
fn round_of_second_part() -> RoundId {
    "round-20261111-153002-k3x9".parse().unwrap()
}

/// The round of item 1.2, the item after the split one.
fn round_of_next_item() -> RoundId {
    "round-20261111-153003-k3x9".parse().unwrap()
}

/// A state whose member works on the parts of a split of item 1.1 and on item 1.2.
///
/// The split and the rounds of its parts cannot be made by the checked operations of the state: a split needs an item
/// in progress, and the next part needs the first one merged. They are written as the state writes them.
fn split_state() -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("claude-1")),
        members: vec![Member::new(task(2), normal("claude-2"))],
        workers: vec![],
    })
    .unwrap();
    let team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new(LIST.to_owned()).unwrap(),
        crew,
    );
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state
        .open_round(&team_id(0), round_of_first_part(), Some("1.1".parse().unwrap()), at(1))
        .unwrap();
    state
        .begin_run(
            &task(2),
            NewRun {
                id: run(1),
                at: at(1),
                session: None,
                rounds: vec![round_of_first_part()],
            },
        )
        .unwrap();
    let mut value = serde_json::to_value(&state).unwrap();
    let parts = ["First part", "Second part"]
        .into_iter()
        .map(|title| PartDefinition {
            title: title.into(),
            delivers: "A document".into(),
            checks: "Review the document".into(),
            depends_on: vec![],
        })
        .collect();
    let split = SplitPlan::new("1.1".parse().unwrap(), parts).unwrap();
    value["teams"][0]["splits"] = serde_json::to_value(vec![split]).unwrap();
    let rounds = value["teams"][0]["rounds"].as_array_mut().unwrap();
    let opened_at = rounds[0]["opened_at"].clone();
    rounds[0]["part"] = serde_json::json!({"status": "working", "key": "a"});
    rounds[0]["state"] = serde_json::json!({"status": "closed", "at": opened_at, "how": "abandoned"});
    let mut second = rounds[0].clone();
    second["id"] = serde_json::json!("round-20261111-153002-k3x9");
    second["part"] = serde_json::json!({"status": "working", "key": "b"});
    second["state"] = serde_json::json!({"status": "open"});
    rounds.push(second);
    let mut other = rounds[0].clone();
    other["id"] = serde_json::json!("round-20261111-153003-k3x9");
    other["item"] = serde_json::json!("1.2");
    other["part"] = serde_json::json!(null);
    other["state"] = serde_json::json!({"status": "open"});
    rounds.push(other);
    serde_json::from_value(value).unwrap()
}

/// Creates the real worktree of a team whose member works on the parts of a split, with the fake dispatcher.
fn setup_split(pool: bool, limit: u32) -> (Daemon, Program) {
    let daemon = Daemon::new(&split_state(), Some(agentbus_binary()));
    let mut config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    if pool {
        config = config.replace(
            "[tiers]\n",
            "[agents.glm-1]\ncli = \"claude\"\n[tiers]\nworkers = [\"glm-1\"]\n",
        );
    }
    config = format!("{config}\n[workers]\nsteps_per_task = {limit}\n");
    std::fs::write(daemon.home.config_file(), config).unwrap();
    let worktree = daemon.home.worktree_dir(&repo(), &task(2));
    crate::recorded_worktree::create(&daemon.home, &worktree, "fixture\n");
    std::fs::create_dir_all(worktree.join(".agent")).unwrap();
    super::super::rig::git(&worktree, &["commit", "-q", "--allow-empty", "-m", "Base"]);
    std::fs::write(worktree.join(".agent/plan.md"), PLAN).unwrap();
    std::fs::create_dir_all(daemon.home.records_dir(&task(2))).unwrap();
    let dispatcher = daemon.home.root().join("agent");
    std::fs::write(&dispatcher, "#!/bin/sh\ncase \"$1\" in\n_delegation-check) printf 'ACCEPTED\\nThe marked step.\\n';;\n_dispatch-helpers) exit 0;;\nesac\n").unwrap();
    std::fs::set_permissions(&dispatcher, std::fs::Permissions::from_mode(0o755)).unwrap();
    (daemon, dispatcher.to_str().unwrap().parse().unwrap())
}

/// The next part of a split numbers its steps as the item did: the step number an earlier part used must be free
/// again, or the new part's step is never given to a worker.
#[tokio::test]
async fn the_next_part_gets_a_step_number_an_earlier_part_used() {
    let (daemon, dispatcher) = setup_split(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    let first = owner.parts.bus.helper_dump(&task(2)).await.unwrap().remove(0);
    assert_eq!(first.step, Some("1.1".parse().unwrap()));
    // The worker of the first part is done and its result is rated: the next request is not refused.
    owner
        .parts
        .bus
        .helper_set(
            first.id,
            &DelegationUpdate {
                status: Some(DelegationStatus::Done),
                task: None,
                summary: Some("The first part's step is done".to_owned()),
            },
        )
        .await
        .unwrap();
    owner
        .parts
        .bus
        .helper_rate(
            first.id,
            agent_runtime::agentbus::HelperVerdict::Used,
            "Used as it came",
        )
        .await
        .unwrap();

    // The holder works on the next part of the split now.
    owner
        .forget_worker_steps_of_another_item(&task(2), &[round_of_second_part()])
        .await
        .unwrap();
    assert!(
        !daemon.home.records_dir(&task(2)).join("worker-steps.json").exists(),
        "the records of the part the holder leaves were kept"
    );
    // The holder writes the plan of the new part, whose steps are numbered as the old ones.
    std::fs::write(
        daemon.home.worktree_dir(&repo(), &task(2)).join(".agent/plan.md"),
        NEXT_PART_PLAN,
    )
    .unwrap();

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();

    let requests = owner.parts.bus.helper_dump(&task(2)).await.unwrap();
    assert_eq!(requests.len(), 2, "the new part's step was not given to a worker");
    assert_eq!(requests[1].step, Some("1.1".parse().unwrap()));
    assert!(
        matches!(record(&daemon).steps.get(&"1.1".parse().unwrap()), Some(WorkerStep::Out { request, .. }) if request.0 == requests[1].id.number())
    );
}

/// A run of the same part of a split works on the same steps: their records are kept.
#[tokio::test]
async fn a_new_run_of_the_same_part_keeps_the_worker_records() {
    let (daemon, dispatcher) = setup_split(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    let before = record(&daemon);

    // The holder runs again for the same part: nothing is forgotten.
    owner
        .forget_worker_steps_of_another_item(&task(2), &[round_of_first_part()])
        .await
        .unwrap();

    assert_eq!(record(&daemon), before, "the records of the same part were forgotten");
    assert!(
        !daemon
            .home
            .records_dir(&task(2))
            .join("worker-step-floor.json")
            .exists(),
        "the floor was raised for the same part"
    );

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    assert_eq!(
        owner.parts.bus.helper_dump(&task(2)).await.unwrap().len(),
        1,
        "the step of the part was given to a worker twice"
    );
}

/// The records of an item's steps are forgotten when the holder moves to another item, and the floor rises above the
/// requests of the item it leaves.
#[tokio::test]
async fn a_new_item_still_raises_the_floor() {
    let (daemon, dispatcher) = setup_split(true, 2);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    register(&owner, &daemon).await;

    owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
    let first = owner.parts.bus.helper_dump(&task(2)).await.unwrap().remove(0);

    // The holder works on the next item now.
    owner
        .forget_worker_steps_of_another_item(&task(2), &[round_of_next_item()])
        .await
        .unwrap();

    let floor = std::fs::read_to_string(daemon.home.records_dir(&task(2)).join("worker-step-floor.json")).unwrap();
    assert_eq!(
        floor,
        format!(r#"{{"request":{}}}"#, first.id.number()),
        "the floor was not raised"
    );
    assert!(
        !daemon.home.records_dir(&task(2)).join("worker-steps.json").exists(),
        "the records of the item the holder leaves were kept"
    );
}

/// Scope changes pin the old plan and clear every record; another run of the same part preserves existing files.
#[tokio::test]
async fn worker_scope_reset_pins_the_plan_and_preserves_same_part_files() {
    use agent_core::decide::worker_steps::{RefusedSteps, RequestFloor, RequestId};

    for next in [round_of_first_part(), round_of_second_part()] {
        let same_part = next == round_of_first_part();
        let (daemon, dispatcher) = setup_split(true, 2);
        let (mut owner, _sinks) = daemon.bare_owner().await;
        register(&owner, &daemon).await;
        owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
        let request = owner.parts.bus.helper_dump(&task(2)).await.unwrap().remove(0);
        let directory = daemon.home.records_dir(&task(2));
        std::fs::write(directory.join("worker-step-claims.json"), "[]").unwrap();
        std::fs::write(directory.join("worker-step-returns.json"), r#"{"notices":{}}"#).unwrap();
        let names = [
            "worker-step-claims.json",
            "worker-steps.json",
            "worker-step-notices.json",
            "worker-step-returns.json",
        ];
        let before: Vec<_> = names
            .iter()
            .map(|name| std::fs::read(directory.join(name)).unwrap())
            .collect();
        let floor = RequestFloor {
            request: Some(RequestId(request.id.number())),
        };
        let floor_path = directory.join("worker-step-floor.json");
        let refused_path = directory.join("worker-step-refusals.json");
        let old_refusal = RefusedSteps {
            plan: "An earlier plan".into(),
            steps: std::collections::BTreeSet::default(),
        };
        if same_part {
            std::fs::write(&floor_path, serde_json::to_vec(&floor).unwrap()).unwrap();
            std::fs::write(&refused_path, serde_json::to_vec(&old_refusal).unwrap()).unwrap();
        }

        owner
            .forget_worker_steps_of_another_item(&task(2), &[next])
            .await
            .unwrap();

        if same_part {
            let after: Vec<_> = names
                .iter()
                .map(|name| std::fs::read(directory.join(name)).unwrap())
                .collect();
            assert_eq!(after, before);
            assert_eq!(std::fs::read(&floor_path).unwrap(), serde_json::to_vec(&floor).unwrap());
            assert_eq!(
                std::fs::read(&refused_path).unwrap(),
                serde_json::to_vec(&old_refusal).unwrap()
            );
        } else {
            assert_eq!(names.map(|name| directory.join(name).exists()), [false; 4]);
            let actual: RequestFloor = serde_json::from_slice(&std::fs::read(&floor_path).unwrap()).unwrap();
            assert_eq!(actual, floor);
            let actual: RefusedSteps = serde_json::from_slice(&std::fs::read(&refused_path).unwrap()).unwrap();
            assert_eq!(actual.plan, PLAN);
            assert_eq!(actual.steps, ["1.1".parse().unwrap()].into());
        }
    }
}

/// A roundless message wake cannot hide the last plan scope when worker records are reset or preserved.
#[tokio::test]
async fn a_roundless_wake_keeps_the_last_worker_plan_scope() {
    use agent_core::decide::worker_steps::{RefusedSteps, RequestFloor, RequestId};

    for next in [round_of_first_part(), round_of_second_part(), round_of_next_item()] {
        let same_part = next == round_of_first_part();
        let (daemon, dispatcher) = setup_split(true, 2);
        let (mut owner, _sinks) = daemon.bare_owner().await;
        register(&owner, &daemon).await;
        owner.give_worker_steps(&team_id(0), &dispatcher).await.unwrap();
        let request = owner.parts.bus.helper_dump(&task(2)).await.unwrap().remove(0);
        let directory = daemon.home.records_dir(&task(2));
        std::fs::write(directory.join("worker-step-claims.json"), "[]").unwrap();
        std::fs::write(directory.join("worker-step-returns.json"), r#"{"notices":{}}"#).unwrap();
        let names = [
            "worker-step-claims.json",
            "worker-steps.json",
            "worker-step-notices.json",
            "worker-step-returns.json",
            "worker-step-floor.json",
            "worker-step-refusals.json",
        ];
        let floor = RequestFloor { request: None };
        let refused = RefusedSteps {
            plan: "An earlier plan".into(),
            steps: std::collections::BTreeSet::default(),
        };
        std::fs::write(
            directory.join("worker-step-floor.json"),
            serde_json::to_vec(&floor).unwrap(),
        )
        .unwrap();
        std::fs::write(
            directory.join("worker-step-refusals.json"),
            serde_json::to_vec(&refused).unwrap(),
        )
        .unwrap();
        let before: Vec<_> = names
            .iter()
            .map(|name| std::fs::read(directory.join(name)).unwrap())
            .collect();

        let wake_rounds = start_roundless_worker_wake(&mut owner).await;
        let after_wake: Vec<_> = names
            .iter()
            .map(|name| std::fs::read(directory.join(name)).unwrap())
            .collect();
        assert_eq!(after_wake, before, "a roundless wake changed worker records");
        finish_roundless_worker_wake(&mut owner, wake_rounds);

        owner
            .forget_worker_steps_of_another_item(&task(2), std::slice::from_ref(&next))
            .await
            .unwrap();

        if same_part {
            let after: Vec<_> = names
                .iter()
                .map(|name| std::fs::read(directory.join(name)).unwrap())
                .collect();
            assert_eq!(after, before, "same-part records changed after a roundless wake");
        } else {
            assert_eq!(
                names
                    .iter()
                    .take(4)
                    .map(|name| directory.join(name).exists())
                    .collect::<Vec<_>>(),
                vec![false; 4],
                "records survived a roundless wake before {next}",
            );
            let actual: RequestFloor =
                serde_json::from_slice(&std::fs::read(directory.join("worker-step-floor.json")).unwrap()).unwrap();
            assert_eq!(
                actual,
                RequestFloor {
                    request: Some(RequestId(request.id.number()))
                }
            );
            let actual: RefusedSteps =
                serde_json::from_slice(&std::fs::read(directory.join("worker-step-refusals.json")).unwrap()).unwrap();
            assert_eq!(actual.plan, PLAN);
            assert_eq!(actual.steps, ["1.1".parse().unwrap()].into());
        }
    }
}

/// Ends the scoped run and prepares the idle wake through the real round selector.
async fn start_roundless_worker_wake(owner: &mut Owner) -> Vec<RoundId> {
    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;

    owner
        .parts
        .state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .end_run(
            at(2),
            RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .unwrap();
    let wake_rounds = crate::daemon::owner::round_state::rounds_for(
        &owner.parts.state,
        &task(2),
        Some(&crate::daemon::team::Why::Woken),
    )
    .unwrap();
    assert_eq!(wake_rounds, Vec::<RoundId>::new());
    owner
        .forget_worker_steps_of_another_item(&task(2), &wake_rounds)
        .await
        .unwrap();
    wake_rounds
}

/// Records the idle message wake ending in SLEEPING before the next scoped run.
fn finish_roundless_worker_wake(owner: &mut Owner, wake_rounds: Vec<RoundId>) {
    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;

    owner
        .parts
        .state
        .begin_run(
            &task(2),
            NewRun {
                id: run(2),
                at: at(3),
                session: None,
                rounds: wake_rounds,
            },
        )
        .unwrap();
    owner
        .parts
        .state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .end_run(
            at(4),
            RunEnd::Reported {
                outcome: RunOutcome::Sleeping,
            },
        )
        .unwrap();
}
