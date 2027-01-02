//! A proposal is saved before its private wake event is published.
use crate::daemon::owner::{Message, fixture::Daemon};
use agent_core::{
    history::MaxTextBytes,
    protocol::{Command, EventKind},
    state::State,
};
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Setup, TracingReporter};
use std::sync::Arc;

use crate::daemon::owner::Owner;
use crate::daemon::owner::fixture::pair_state;
use crate::daemon::owner::teams::Served;
use crate::fixtures::{at, repo, task, team_id};
use agent_core::ids::RoundId;
use agent_core::protocol::{
    AcceptRequest, AddRequest, AgentList, ControlRequest, Event, Failure, FailureKind, RemoveRequest, RunRequest,
    SayRequest, SwapRequest, Target,
};
use agent_core::state::{MergeMode, Proposal, ProposalId, RoomAuthor, RoomText, TaskListText, Timestamp, Vote};
use agent_runtime::agentbus::RequestId;
use agent_runtime::history::Started;
use std::num::NonZeroU64;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn a_saved_proposal_publishes_a_vote_free_event() {
    let daemon = Daemon::new(&pair_state(), None);
    daemon.append_config("\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervisors.alpha]\ncli = \"claude\"\n[supervisors.beta]\ncli = \"claude\"\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let started = History::start(
        HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    owner.history = started.history.clone();
    let mut events = owner.parts.events.subscribe();
    let (reply, result) = tokio::sync::oneshot::channel();
    owner
        .handle(Message::CheckAction {
            by: "alpha".parse().unwrap(),
            command: Command::Stop(ControlRequest {
                target: Target::Task(task(2)),
            }),
            reply,
        })
        .await
        .unwrap();
    assert_eq!(result.await.unwrap(), Ok(Some("P-1".parse().unwrap())));
    assert_eq!(owner.parts.store.load().await.unwrap(), owner.parts.state);
    let event = match events.try_recv() {
        Ok(event) => Some(event.event),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty) => None,
        Err(error) => panic!("proposal event stream failed: {error}"),
    };
    assert_eq!(
        event,
        Some(EventKind::Proposal {
            id: "P-1".parse().unwrap(),
            by: "alpha".parse().unwrap(),
            command: "stop".into(),
        })
    );
    started.writer.close().unwrap();
}

/// A failed room entry for a human approval is a side effect: the committed yes still runs the command.
#[tokio::test]
async fn a_failed_resolution_room_entry_still_runs_the_approved_command() {
    let mut checked = checked_owner_with_stop_permission(&pair_state()).await;
    let id = offer(
        &mut checked.owner,
        "alpha",
        Command::Stop(ControlRequest {
            target: Target::Task(task(2)),
        }),
    )
    .await
    .unwrap()
    .unwrap();
    checked.started.writer.close().unwrap();
    let (reply, result) = tokio::sync::oneshot::channel();
    checked
        .owner
        .handle(Message::Request {
            client: agent_core::protocol::Client::Cli,
            command: Command::Vote {
                proposal: id,
                yes: true,
                reason: RoomText::try_from("approved after the audit closed".to_owned()).unwrap(),
            },
            authority: agent_core::decide::control::Authority::Owner,
            reply,
        })
        .await
        .unwrap();
    let outcome = result.await.unwrap();
    assert_eq!(
        outcome,
        Ok(agent_core::protocol::Reply::Applied {
            tasks: vec![task(2)],
            entry: None,
        }),
        "the human's yes still runs the approved stop"
    );
    let proposal = &checked.owner.parts.state.proposals()[0];
    assert!(
        proposal
            .votes
            .iter()
            .any(|vote| matches!(vote.by, RoomAuthor::Human { .. }) && vote.yes),
        "the human's yes stays persisted"
    );
}

/// A failed room entry for a human rejection is a side effect: the committed no still resolves the proposal.
#[tokio::test]
async fn a_failed_resolution_room_entry_still_accepts_the_human_rejection() {
    let mut checked = checked_owner_with_stop_permission(&pair_state()).await;
    let id = offer(
        &mut checked.owner,
        "alpha",
        Command::Stop(ControlRequest {
            target: Target::Task(task(2)),
        }),
    )
    .await
    .unwrap()
    .unwrap();
    checked.started.writer.close().unwrap();
    let (reply, result) = tokio::sync::oneshot::channel();
    checked
        .owner
        .handle(Message::Request {
            client: agent_core::protocol::Client::Cli,
            command: Command::Vote {
                proposal: id,
                yes: false,
                reason: RoomText::try_from("rejected after the audit closed".to_owned()).unwrap(),
            },
            authority: agent_core::decide::control::Authority::Owner,
            reply,
        })
        .await
        .unwrap();
    let outcome = result.await.unwrap();
    assert_eq!(
        outcome,
        Ok(agent_core::protocol::Reply::Applied {
            tasks: Vec::new(),
            entry: None,
        }),
        "the human's no is still recorded"
    );
    let proposal = &checked.owner.parts.state.proposals()[0];
    assert!(
        proposal
            .votes
            .iter()
            .any(|vote| matches!(vote.by, RoomAuthor::Human { .. }) && !vote.yes),
        "the human's no stays persisted"
    );
}

/// The open round of the table's state, which `add` names.
const OPEN_ROUND: &str = "round-20261231-040000-c3d4";

/// An owner under test with everything its action checks need.
struct Checked {
    /// The owner, called one message at a time.
    owner: Owner,
    /// The started history of the home, closed at the end of the test.
    started: Started,
    /// The events published while the test runs.
    events: broadcast::Receiver<Event>,
    /// The home; kept alive so the owner's store keeps its files.
    daemon: Daemon,
}

/// An owner of `state` with two supervisors, a started history and the receiver of its events.
async fn checked_owner(state: &State) -> Checked {
    let daemon = Daemon::new(state, None);
    daemon.append_config(
        "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervisors.alpha]\ncli = \"claude\"\n[supervisors.beta]\ncli = \"claude\"\n",
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let started = History::start(
        HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    owner.history = started.history.clone();
    let events = owner.parts.events.subscribe();
    Checked {
        owner,
        started,
        events,
        daemon,
    }
}

/// An owner of `state` whose `alpha` supervisor may stop tasks, for approved resolution tests.
async fn checked_owner_with_stop_permission(state: &State) -> Checked {
    let daemon = Daemon::new(state, None);
    daemon.append_config(
        "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.beta]\ncli = \"claude\"\n",
    );
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let started = History::start(
        HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    owner.history = started.history.clone();
    let events = owner.parts.events.subscribe();
    Checked {
        owner,
        started,
        events,
        daemon,
    }
}

/// Offers `command` to the room as supervisor `by` and waits for the preflight's answer.
async fn offer(owner: &mut Owner, by: &str, command: Command) -> Result<Option<ProposalId>, Failure> {
    let (reply, answer) = tokio::sync::oneshot::channel();
    owner
        .handle(Message::CheckAction {
            by: by.parse().unwrap(),
            command,
            reply,
        })
        .await
        .unwrap();
    answer.await.unwrap()
}

/// The events published so far, draining the receiver.
fn drained(events: &mut broadcast::Receiver<Event>) -> Vec<EventKind> {
    let mut published = Vec::new();
    loop {
        match events.try_recv() {
            Ok(event) => published.push(event.event),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => return published,
            Err(error) => panic!("the event stream failed: {error}"),
        }
    }
}

/// One changing command per eligibility arm of the room, each with a target the state of [`pair_state`] knows.
fn live_commands() -> Vec<Command> {
    let member_task = task(2);
    let target = Target::Task(member_task.clone());
    vec![
        Command::Stop(ControlRequest { target: target.clone() }),
        Command::Pause(ControlRequest { target: target.clone() }),
        Command::Unpause(ControlRequest { target: target.clone() }),
        Command::Resume(ControlRequest { target: target.clone() }),
        Command::Renew(ControlRequest { target }),
        Command::Say(SayRequest {
            target: Target::Task(member_task.clone()),
            text: "please look".to_owned().try_into().unwrap(),
        }),
        Command::Swap(SwapRequest {
            task: member_task,
            agent: "claude-1".parse().unwrap(),
        }),
        Command::Remove(RemoveRequest {
            team: team_id(0),
            force: false,
        }),
        Command::Accept(AcceptRequest { team: team_id(0) }),
        Command::Add(AddRequest {
            round: OPEN_ROUND.parse().unwrap(),
            agent: "claude-2".parse().unwrap(),
        }),
        Command::Run(RunRequest {
            allow_unpushed_base: false,
            repo: repo(),
            checkout: "/tmp/agent-proposal-checkout".parse().unwrap(),
            agents: AgentList::try_from(vec!["claude-1".parse().unwrap()]).unwrap(),
            task_list: TaskListText::new("Fix the typo in the README.\n".to_owned()).unwrap(),
            coordinator: None,
            merge: MergeMode::Autopilot,
        }),
    ]
}

/// Every changing command with a target the state knows is kept for agreement, and no target changes.
#[tokio::test]
async fn a_change_with_a_known_target_is_a_proposal_and_leaves_its_target() {
    let mut state = pair_state();
    state
        .open_round(&team_id(0), OPEN_ROUND.parse::<RoundId>().unwrap(), None, at(1))
        .unwrap();
    let mut checked = checked_owner(&state).await;
    let before = checked.owner.parts.state.teams().to_vec();
    let commands = live_commands();
    let count = commands.len();
    for (index, command) in commands.into_iter().enumerate() {
        let expected: ProposalId = format!("P-{}", index + 1).parse().unwrap();
        assert_eq!(
            offer(&mut checked.owner, "alpha", command.clone()).await,
            Ok(Some(expected)),
            "the command {index} of the table is kept for agreement"
        );
        assert_eq!(
            checked
                .owner
                .parts
                .state
                .proposals()
                .last()
                .map(|proposal| proposal.command.clone()),
            Some(command),
            "the proposal keeps the command that was offered"
        );
    }
    assert_eq!(checked.owner.parts.state.proposals().len(), count);
    assert_eq!(
        checked.owner.parts.state.teams(),
        before.as_slice(),
        "no target of the table changed"
    );
    let published_ids: Vec<String> = drained(&mut checked.events)
        .iter()
        .map(|event| match event {
            EventKind::Proposal { id, .. } => id.to_string(),
            other => panic!("an unexpected event was published: {other:?}"),
        })
        .collect();
    assert_eq!(
        published_ids,
        (1..=count).map(|number| format!("P-{number}")).collect::<Vec<_>>()
    );
    checked.started.writer.close().unwrap();
}

/// The stop of a served pool worker's task is kept for agreement too: the state does not know the task, the serving does.
#[tokio::test]
async fn the_stop_of_a_served_pool_worker_is_a_proposal_and_keeps_its_run() {
    let mut checked = checked_owner(&pair_state()).await;
    let worker_task = task(4);
    let run = CancellationToken::new();
    checked.owner.serving.insert(
        worker_task.clone(),
        Served {
            request: RequestId::new(NonZeroU64::MIN),
            requester: "claude-1".parse().unwrap(),
            requester_task: task(1),
            worker: "claude-2".parse().unwrap(),
            started: at(0),
            base: None,
        },
    );
    checked.owner.cancels.insert(worker_task.clone(), run.clone());

    let outcome = offer(
        &mut checked.owner,
        "alpha",
        Command::Stop(ControlRequest {
            target: Target::Task(worker_task),
        }),
    )
    .await;

    assert_eq!(
        outcome,
        Ok(Some("P-1".parse().unwrap())),
        "the stop of a served pool worker waits for agreement"
    );
    assert!(!run.is_cancelled(), "the preflight must not stop the worker's run");
    assert_eq!(
        drained(&mut checked.events),
        vec![EventKind::Proposal {
            id: "P-1".parse().unwrap(),
            by: "alpha".parse().unwrap(),
            command: "stop".to_owned(),
        }]
    );
    checked.started.writer.close().unwrap();
}

/// A proposal that cannot be saved is answered as a daemon failure, and the proposals saved before stay as they were.
#[tokio::test]
async fn a_save_failure_answers_internal_and_keeps_the_saved_proposals() {
    let mut checked = checked_owner(&pair_state()).await;
    assert_eq!(
        offer(
            &mut checked.owner,
            "alpha",
            Command::Stop(ControlRequest {
                target: Target::Task(task(2))
            })
        )
        .await,
        Ok(Some("P-1".parse().unwrap()))
    );
    assert_eq!(
        drained(&mut checked.events).len(),
        1,
        "the saved proposal published its event"
    );

    // The store cannot save: its state file is a directory now.
    let state_file = checked.daemon.home.state_file();
    std::fs::remove_file(&state_file).unwrap();
    std::fs::create_dir(&state_file).unwrap();

    let saved_before = checked.owner.parts.state.proposals().to_vec();
    let outcome = offer(
        &mut checked.owner,
        "alpha",
        Command::Stop(ControlRequest {
            target: Target::Task(task(1)),
        }),
    )
    .await;

    assert!(
        matches!(&outcome, Err(failure) if failure.kind == FailureKind::Internal),
        "the failed save answered {outcome:?}"
    );
    let proposals = checked.owner.parts.state.proposals();
    assert_eq!(proposals.len(), 1, "the unsaved proposal was rolled back");
    assert_eq!(proposals[0].id, "P-1".parse().unwrap());
    assert_eq!(proposals, saved_before);
    assert_eq!(
        drained(&mut checked.events),
        Vec::<EventKind>::new(),
        "a failed save publishes no proposal event"
    );
    checked.started.writer.close().unwrap();
}

/// A history failure while writing the open room entry must not strand the saved proposal or skip its wake.
#[tokio::test]
async fn a_failed_open_room_entry_keeps_the_saved_proposal_and_publishes_its_wake() {
    let mut checked = checked_owner(&pair_state()).await;
    checked.started.writer.close().unwrap();
    let outcome = offer(
        &mut checked.owner,
        "alpha",
        Command::Stop(ControlRequest {
            target: Target::Task(task(2)),
        }),
    )
    .await;
    assert_eq!(outcome, Ok(Some("P-1".parse().unwrap())));
    assert_eq!(checked.owner.parts.state.proposals().len(), 1);
    assert_eq!(
        drained(&mut checked.events),
        vec![EventKind::Proposal {
            id: "P-1".parse().unwrap(),
            by: "alpha".parse().unwrap(),
            command: "stop".to_owned(),
        }]
    );
}

/// Operation-level retained supervisor proposal capacity: count.
///
/// Seeds 127 saved Stop proposals with distinct sequential IDs, saves and drains prior
/// events, then accepts one more (total 128) and refuses the next (129).
#[tokio::test]
async fn a_count_cap_128_refuses_at_128() {
    let mut checked = checked_owner(&pair_state()).await;
    let clock = checked.owner.parts.clock.clone();
    let mut proposals = Vec::new();
    for number in 1..=127 {
        proposals.push(Proposal {
            id: format!("P-{number}").parse().unwrap(),
            by: "alpha".parse().unwrap(),
            command: Command::Stop(ControlRequest {
                target: Target::Task(task(2)),
            }),
            reason: RoomText::try_from(String::new()).unwrap(),
            at: Timestamp::now(&clock).unwrap(),
            votes: vec![Vote {
                by: RoomAuthor::Supervisor("alpha".parse().unwrap()),
                yes: true,
                reason: RoomText::try_from(String::new()).unwrap(),
                at: Timestamp::now(&clock).unwrap(),
            }],
        });
    }
    checked.owner.parts.state.set_proposals(proposals);

    let before = checked.owner.parts.state.proposals().to_vec();
    assert_eq!(before.len(), 127);
    assert_eq!(
        drained(&mut checked.events),
        Vec::<EventKind>::new(),
        "seeded proposals publish no events"
    );

    // One more should be accepted (total 128).
    let expected_128: ProposalId = "P-128".parse().unwrap();
    assert_eq!(
        offer(
            &mut checked.owner,
            "alpha",
            Command::Stop(ControlRequest {
                target: Target::Task(task(1))
            })
        )
        .await,
        Ok(Some(expected_128)),
        "127 retained accepts one more"
    );

    // The 129th should be refused with unchanged state.
    assert_eq!(
        drained(&mut checked.events),
        vec![EventKind::Proposal {
            id: checked.owner.parts.state.proposals().last().unwrap().id.clone(),
            by: "alpha".parse().unwrap(),
            command: checked
                .owner
                .parts
                .state
                .proposals()
                .last()
                .unwrap()
                .command
                .name()
                .into(),
        }]
    );
    let state_before = checked.owner.parts.state.clone();
    let bytes_before = std::fs::read(checked.daemon.home.state_file()).unwrap();
    let outcome = offer(
        &mut checked.owner,
        "alpha",
        Command::Stop(ControlRequest {
            target: Target::Task(task(1)),
        }),
    )
    .await;

    let Err(failure) = &outcome else {
        panic!("the 129th proposal at 128 was not refused but {outcome:?}")
    };
    assert_eq!(failure.kind, FailureKind::Refused, "the 129th is refused");
    let proposals = checked.owner.parts.state.proposals();
    assert_eq!(proposals.len(), 128, "the refused proposal kept the previous 128");
    assert_eq!(checked.owner.parts.state, state_before);
    assert_eq!(checked.owner.parts.store.load().await.unwrap(), state_before);
    assert_eq!(std::fs::read(checked.daemon.home.state_file()).unwrap(), bytes_before);
    assert_eq!(
        drained(&mut checked.events),
        Vec::<EventKind>::new(),
        "a refused count cap publishes no events"
    );
    checked.started.writer.close().unwrap();
}

/// Operation-level retained supervisor proposal capacity: aggregate Unicode payload overflow.
///
/// Two Run commands with 600 000-byte Unicode task lists each; the second is refused
/// because the aggregate exceeds the 1 MiB limit.
#[tokio::test]
async fn two_600k_run_payloads_overflow_the_aggregate_limit() {
    let mut checked = checked_owner(&pair_state()).await;
    let payload: String = "\u{1F600}".repeat(150_000); // ~600 000 bytes (😀 = 4 bytes UTF-8)
    let task_list_1 = TaskListText::new(payload.clone()).unwrap();
    let task_list_2 = TaskListText::new(payload).unwrap();
    assert_eq!(task_list_1.text().len(), 600_000);

    let first = Command::Run(RunRequest {
        allow_unpushed_base: false,
        repo: repo(),
        checkout: "/tmp/agent-proposal-checkout".parse().unwrap(),
        agents: AgentList::try_from(vec!["claude-1".parse().unwrap()]).unwrap(),
        task_list: task_list_1,
        coordinator: None,
        merge: MergeMode::Autopilot,
    });
    let second = Command::Run(RunRequest {
        allow_unpushed_base: false,
        repo: repo(),
        checkout: "/tmp/agent-proposal-checkout".parse().unwrap(),
        agents: AgentList::try_from(vec!["claude-1".parse().unwrap()]).unwrap(),
        task_list: task_list_2,
        coordinator: None,
        merge: MergeMode::Autopilot,
    });

    let expected: ProposalId = "P-1".parse().unwrap();
    assert_eq!(
        offer(&mut checked.owner, "alpha", first).await,
        Ok(Some(expected)),
        "the first oversized Run is accepted"
    );

    assert_eq!(
        drained(&mut checked.events),
        vec![EventKind::Proposal {
            id: checked.owner.parts.state.proposals().last().unwrap().id.clone(),
            by: "alpha".parse().unwrap(),
            command: checked
                .owner
                .parts
                .state
                .proposals()
                .last()
                .unwrap()
                .command
                .name()
                .into(),
        }]
    );
    let state_before = checked.owner.parts.state.clone();
    let bytes_before = std::fs::read(checked.daemon.home.state_file()).unwrap();
    let outcome = offer(&mut checked.owner, "alpha", second).await;

    let Err(failure) = &outcome else {
        panic!("the second Run at aggregate overflow was not refused but {outcome:?}")
    };
    assert_eq!(failure.kind, FailureKind::Refused, "aggregate overflow is refused");
    let proposals = checked.owner.parts.state.proposals();
    assert_eq!(proposals.len(), 1, "the refused Run kept only the first");
    assert_eq!(checked.owner.parts.state, state_before);
    assert_eq!(checked.owner.parts.store.load().await.unwrap(), state_before);
    assert_eq!(std::fs::read(checked.daemon.home.state_file()).unwrap(), bytes_before);
    assert_eq!(
        drained(&mut checked.events),
        Vec::<EventKind>::new(),
        "an aggregate overflow refusal publishes no events"
    );
    checked.started.writer.close().unwrap();
}

/// Operation-level retained supervisor proposal capacity: a single oversized Run.
///
/// A single Run command with a 1 048 576-byte task list is refused immediately.
#[tokio::test]
async fn a_single_1m_byte_run_is_refused() {
    let mut checked = checked_owner(&pair_state()).await;
    let payload: String = "\u{1F600}".repeat(262_144); // ~1 048 576 bytes (😀 = 4 bytes UTF-8)
    let task_list = TaskListText::new(payload).unwrap();
    assert_eq!(task_list.text().len(), 1_048_576);

    let huge = Command::Run(RunRequest {
        allow_unpushed_base: false,
        repo: repo(),
        checkout: "/tmp/agent-proposal-checkout".parse().unwrap(),
        agents: AgentList::try_from(vec!["claude-1".parse().unwrap()]).unwrap(),
        task_list,
        coordinator: None,
        merge: MergeMode::Autopilot,
    });

    checked.owner.save().await.unwrap();
    let state_before = checked.owner.parts.state.clone();
    let bytes_before = std::fs::read(checked.daemon.home.state_file()).unwrap();
    let outcome = offer(&mut checked.owner, "alpha", huge).await;

    let Err(failure) = &outcome else {
        panic!("the 1 MiB Run was not refused but {outcome:?}")
    };
    assert_eq!(failure.kind, FailureKind::Refused, "1 MiB Run is refused");
    let proposals = checked.owner.parts.state.proposals();
    assert!(proposals.is_empty(), "the refused Run kept no proposal");
    assert_eq!(checked.owner.parts.state, state_before);
    assert_eq!(checked.owner.parts.store.load().await.unwrap(), state_before);
    assert_eq!(std::fs::read(checked.daemon.home.state_file()).unwrap(), bytes_before);
    assert_eq!(
        drained(&mut checked.events),
        Vec::<EventKind>::new(),
        "an oversized-run refusal publishes no events"
    );
    checked.started.writer.close().unwrap();
}

/// The last proposal identifier leaves no successor: the change is refused and nothing is kept or published.
#[tokio::test]
async fn the_last_proposal_id_refuses_the_next_change_without_keeping_it() {
    let mut checked = checked_owner(&pair_state()).await;
    let last: ProposalId = "P-18446744073709551615".parse().unwrap();
    let reason = RoomText::try_from(String::new()).unwrap();
    checked.owner.parts.state.set_proposals(vec![Proposal {
        id: last.clone(),
        by: "alpha".parse().unwrap(),
        command: Command::Stop(ControlRequest {
            target: Target::Task(task(2)),
        }),
        reason: reason.clone(),
        at: at(0),
        votes: vec![Vote {
            by: RoomAuthor::Supervisor("alpha".parse().unwrap()),
            yes: true,
            reason,
            at: at(0),
        }],
    }]);

    let saved_before = checked.owner.parts.state.proposals().to_vec();
    let outcome = offer(
        &mut checked.owner,
        "alpha",
        Command::Stop(ControlRequest {
            target: Target::Task(task(1)),
        }),
    )
    .await;

    let Err(failure) = &outcome else {
        panic!("the exhausted proposal sequence answered {outcome:?}")
    };
    assert_eq!(failure.kind, FailureKind::Refused);
    let proposals = checked.owner.parts.state.proposals();
    assert_eq!(proposals.len(), 1, "the refused change kept no proposal");
    assert_eq!(proposals[0].id, last);
    assert_eq!(proposals, saved_before);
    assert_eq!(
        drained(&mut checked.events),
        Vec::<EventKind>::new(),
        "a refused change publishes no proposal event"
    );
    checked.started.writer.close().unwrap();
}

/// Starts an owner like [`checked_owner`], with the supervisors of `supervisors` in its configuration.
async fn checked_owner_with(state: &State, supervisors: &str) -> Checked {
    let daemon = Daemon::new(state, None);
    daemon.append_config(supervisors);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let started = History::start(
        HistoryDb::open(&daemon.home.history_file(), MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    owner.history = started.history.clone();
    let events = owner.parts.events.subscribe();
    Checked {
        owner,
        started,
        events,
        daemon,
    }
}

/// An agreed proposal whose room record cannot be written is not settled: the vote and the settlement are rolled back,
/// so the supervisors' later votes or the human's decision can still settle it.
#[tokio::test]
async fn a_failed_room_record_of_an_agreed_run_leaves_the_proposal_open() {
    use super::voting::Routed;
    use crate::daemon::owner::Client;
    use agent_core::decide::control::Authority;

    let mut checked = checked_owner_with(
        &pair_state(),
        "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.beta]\ncli = \"claude\"\npermissions = [\"stop\"]\n",
    )
    .await;
    let id = offer(
        &mut checked.owner,
        "beta",
        Command::Stop(ControlRequest {
            target: Target::Task(task(2)),
        }),
    )
    .await
    .unwrap()
    .unwrap();

    // The history can no longer record the room entry that the agreed run needs.
    let saved = checked.owner.parts.state.proposals().to_vec();
    checked.started.writer.close().unwrap();

    let vote = Command::Vote {
        proposal: id.clone(),
        yes: true,
        reason: RoomText::try_from(String::new()).unwrap(),
    };
    let routed = checked
        .owner
        .route_proposal(
            &Client::Cli,
            vote,
            Authority::Supervisor {
                name: "alpha".parse().unwrap(),
            },
        )
        .await;
    assert!(
        matches!(&routed, Routed::Answered(Err(failure)) if failure.kind == FailureKind::Internal),
        "the unrecorded run is answered as an internal failure"
    );

    let state = &checked.owner.parts.state;
    assert_eq!(
        state.proposal_settlement(&id),
        None,
        "a run that was not recorded leaves the proposal unsettled"
    );
    assert_eq!(
        state.proposals(),
        saved.as_slice(),
        "the failed vote is rolled back to the proposal as it was saved"
    );
    let stored = checked.owner.parts.store.load().await.unwrap();
    assert_eq!(
        stored.proposal_settlement(&id),
        None,
        "the rolled-back settlement is saved, not only held in memory"
    );
    assert_eq!(
        stored.proposals(),
        saved.as_slice(),
        "the rolled-back proposal is saved, not only held in memory"
    );
}

/// How many notification files of the home name proposal `id`.
fn notices_about(daemon: &Daemon, id: &ProposalId) -> usize {
    let marker = id.to_string();
    std::fs::read_dir(daemon.home.notifications_dir()).map_or(0, |entries| {
        entries
            .flatten()
            .filter(|entry| std::fs::read_to_string(entry.path()).is_ok_and(|text| text.contains(&marker)))
            .count()
    })
}

/// A proposal that no supervisor settles is told to the human once, at its deadline, however often the owner judges it.
#[tokio::test]
async fn an_unresolved_proposal_notifies_the_human_once() {
    let mut checked = checked_owner_with(
        &pair_state(),
        "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervision]\nagreement = \"consensus_or_human\"\n[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.beta]\ncli = \"claude\"\npermissions = [\"stop\"]\n",
    )
    .await;
    let id = offer(
        &mut checked.owner,
        "alpha",
        Command::Stop(ControlRequest {
            target: Target::Task(task(2)),
        }),
    )
    .await
    .unwrap()
    .unwrap();

    let before_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    checked.owner.expire_proposals(before_deadline).await.unwrap();
    assert_eq!(
        notices_about(&checked.daemon, &id),
        0,
        "a proposal before its deadline is not announced"
    );

    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();
    assert_eq!(
        notices_about(&checked.daemon, &id),
        1,
        "the unresolved proposal is announced once, however often it is judged"
    );
    let stored = checked.owner.parts.store.load().await.unwrap();
    assert_eq!(
        stored.proposal_escalations(),
        std::slice::from_ref(&id),
        "the announcement is saved, so a restart does not announce it again"
    );
}

/// The configuration of a `consensus_or_human` room with the supervisors `names`, each allowed to stop tasks.
fn consensus_config(names: &[&str]) -> String {
    use std::fmt::Write as _;
    let mut text = String::from(
        "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervision]\nagreement = \"consensus_or_human\"\n",
    );
    for name in names {
        write!(
            text,
            "[supervisors.{name}]\ncli = \"claude\"\npermissions = [\"stop\"]\n"
        )
        .unwrap();
    }
    text
}

/// The proposal of `alpha` to stop task 2, in a room of `alpha` and `beta` with consensus.
async fn stop_proposal(checked: &mut Checked) -> ProposalId {
    offer(
        &mut checked.owner,
        "alpha",
        Command::Stop(ControlRequest {
            target: Target::Task(task(2)),
        }),
    )
    .await
    .unwrap()
    .unwrap()
}

/// Casts `by`'s vote on proposal `id` through the route a request takes.
async fn vote_on(
    owner: &mut Owner,
    by: &str,
    id: &ProposalId,
    yes: bool,
    reason: &str,
) -> crate::daemon::owner::room::voting::Routed {
    owner
        .route_proposal(
            &crate::daemon::owner::Client::Cli,
            Command::Vote {
                proposal: id.clone(),
                yes,
                reason: RoomText::try_from(reason.to_owned()).unwrap(),
            },
            agent_core::decide::control::Authority::Supervisor {
                name: by.parse().unwrap(),
            },
        )
        .await
}

/// The texts of the notifications of the home that name proposal `id`.
fn notice_texts(daemon: &Daemon, id: &ProposalId) -> Vec<String> {
    let marker = id.to_string();
    std::fs::read_dir(daemon.home.notifications_dir()).map_or_else(
        |_| Vec::new(),
        |entries| {
            entries
                .flatten()
                .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
                .filter(|text| text.contains(&marker))
                .collect()
        },
    )
}

/// The notice of an unresolved proposal names every vote with its reason, the command and both ways to decide it.
#[tokio::test]
async fn the_unresolved_notice_names_every_vote_with_its_reason_and_the_commands() {
    let mut checked = checked_owner_with(&pair_state(), &consensus_config(&["alpha", "beta"])).await;
    let id = stop_proposal(&mut checked).await;
    let routed = vote_on(&mut checked.owner, "beta", &id, false, "too early for beta").await;
    assert!(
        !matches!(routed, crate::daemon::owner::room::voting::Routed::Dispatch(..)),
        "a no vote runs nothing: {routed:?}"
    );

    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();

    let texts = notice_texts(&checked.daemon, &id);
    assert_eq!(texts.len(), 1, "one notice names the proposal: {texts:?}");
    let text = &texts[0];
    assert!(
        text.contains("beta no \"too early for beta\""),
        "the vote and its reason: {text}"
    );
    assert!(text.contains("stop"), "the command: {text}");
    assert!(text.contains("agent vote P-1 yes"), "the way to run it: {text}");
    assert!(text.contains("agent vote P-1 no"), "the way to drop it: {text}");
}

/// The owner's tick judges the open proposals at their deadline: the announcement comes through `on_tick`.
#[tokio::test]
async fn an_unresolved_proposal_is_announced_by_the_owner_tick() {
    let mut checked = checked_owner_with(&pair_state(), &consensus_config(&["alpha", "beta"])).await;
    let id = stop_proposal(&mut checked).await;

    checked.daemon.clock.advance(time::Duration::minutes(16));
    let mut alive_at = None;
    checked.owner.on_tick(&mut alive_at).await.unwrap();
    checked.owner.on_tick(&mut alive_at).await.unwrap();

    assert_eq!(
        notices_about(&checked.daemon, &id),
        1,
        "the tick announces the unresolved proposal once"
    );
}

/// A vote that arrives after the human was handed the proposal is recorded, but it does not run the command.
#[tokio::test]
async fn a_vote_after_the_handoff_does_not_run_the_proposal() {
    let mut checked = checked_owner_with(&pair_state(), &consensus_config(&["alpha", "beta"])).await;
    let id = stop_proposal(&mut checked).await;
    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();
    assert_eq!(
        checked.owner.parts.state.proposal_escalations(),
        std::slice::from_ref(&id)
    );

    let routed = vote_on(&mut checked.owner, "beta", &id, true, "agreed after all").await;

    assert!(
        !matches!(routed, crate::daemon::owner::room::voting::Routed::Dispatch(..)),
        "the human decides: a late yes does not run the command: {routed:?}"
    );
    assert_eq!(checked.owner.parts.state.proposal_settlement(&id), None);
}

/// A notice that cannot be written is not announced, so the next judgement sends it.
#[tokio::test]
async fn an_unresolved_notice_that_cannot_be_written_is_sent_on_a_later_judgement() {
    let mut checked = checked_owner_with(&pair_state(), &consensus_config(&["alpha", "beta"])).await;
    let id = stop_proposal(&mut checked).await;
    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();

    let dir = checked.daemon.home.notifications_dir();
    if dir.exists() {
        std::fs::remove_dir_all(&dir).unwrap();
    }
    std::fs::write(&dir, "a file where the notifications directory belongs").unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();
    assert!(
        checked.owner.parts.state.proposal_escalations().is_empty(),
        "a notice that was not written is not announced"
    );

    std::fs::remove_file(&dir).unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();
    assert_eq!(notices_about(&checked.daemon, &id), 1, "the later judgement sends it");
    let stored = checked.owner.parts.store.load().await.unwrap();
    assert_eq!(
        stored.proposal_escalations(),
        std::slice::from_ref(&id),
        "the announcement is saved once the notice is sent"
    );
}

/// The handoff is a room entry that names the proposal and leaves the blind votes out of the room.
#[tokio::test]
async fn a_handoff_is_recorded_in_the_room_without_the_votes() {
    let mut checked = checked_owner_with(&pair_state(), &consensus_config(&["alpha", "beta"])).await;
    let id = stop_proposal(&mut checked).await;
    vote_on(&mut checked.owner, "beta", &id, false, "reason-kept-blind-4711").await;
    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();

    let room: Vec<String> = checked
        .owner
        .parts
        .state
        .room()
        .iter()
        .map(|entry| entry.text.as_str().to_owned())
        .collect();
    assert!(
        room.iter().any(|text| text.contains("P-1") && text.contains("human")),
        "the handoff is a room entry: {room:?}"
    );
    assert!(
        room.iter().all(|text| !text.contains("reason-kept-blind-4711")),
        "the room does not show the blind vote: {room:?}"
    );
}

/// Every vote and reason of a long proposal still reaches the human: the notice keeps each of them within its limit.
#[tokio::test]
async fn a_notice_with_long_reasons_from_every_supervisor_still_goes_out() {
    let names = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta"];
    let mut checked = checked_owner_with(&pair_state(), &consensus_config(&names)).await;
    let id = stop_proposal(&mut checked).await;
    let long = "🙂".repeat(4000);
    for by in &names[1..] {
        vote_on(&mut checked.owner, by, &id, false, &long).await;
    }
    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();

    let texts = notice_texts(&checked.daemon, &id);
    assert_eq!(texts.len(), 1, "the long notice is written: {} notices", texts.len());
    for by in &names[1..] {
        assert!(
            texts[0].contains(&format!("{by} no")),
            "the vote of {by} is named: {}",
            texts[0]
        );
    }
}

/// Many supervisors who all vote with long reasons still get one notice: the vote lines take their own bytes from the body.
#[tokio::test]
async fn a_notice_from_a_hundred_supervisors_still_goes_out() {
    let names: Vec<String> = std::iter::once("alpha".to_owned())
        .chain((1..100).map(|index| format!("s{index:03}{}", "x".repeat(33))))
        .collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut checked = checked_owner_with(&pair_state(), &consensus_config(&refs)).await;
    let id = stop_proposal(&mut checked).await;
    let long = "r".repeat(1000);
    for by in &names[1..] {
        vote_on(&mut checked.owner, by, &id, false, &long).await;
    }
    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();

    assert_eq!(
        notices_about(&checked.daemon, &id),
        1,
        "the notice of a hundred supervisors is written within the body limit"
    );
}

/// The text of the notification about `id`: its title on the first line, then its body.
fn notice_text(daemon: &Daemon, id: &ProposalId) -> String {
    let marker = id.to_string();
    let entries = std::fs::read_dir(daemon.home.notifications_dir()).unwrap();
    entries
        .flatten()
        .map(|entry| std::fs::read_to_string(entry.path()).unwrap())
        .find(|text| text.contains(&marker))
        .unwrap()
}

/// A notice that cannot list every vote within the body limit still goes out: the votes that do not fit are counted
/// and left to `agent proposals`, and every vote is either listed or counted.
#[tokio::test]
async fn a_notice_with_more_votes_than_the_body_holds_counts_the_rest() {
    let names: Vec<String> = std::iter::once("alpha".to_owned())
        .chain((1..700).map(|index| format!("s{index:03}{}", "x".repeat(33))))
        .collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut checked = checked_owner_with(&pair_state(), &consensus_config(&refs)).await;
    let id = stop_proposal(&mut checked).await;
    let long = "r".repeat(1000);
    for by in &names[1..] {
        vote_on(&mut checked.owner, by, &id, false, &long).await;
    }
    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();

    assert_eq!(
        notices_about(&checked.daemon, &id),
        1,
        "the notice is written within the body limit"
    );
    let text = notice_text(&checked.daemon, &id);
    let listed = text
        .lines()
        .filter(|line| line.starts_with("- s") || line.starts_with("- alpha"))
        .count();
    let counted: usize = text
        .lines()
        .find(|line| line.ends_with("agent proposals shows them all"))
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    assert!(counted > 0, "the votes past the budget are counted");
    assert_eq!(listed + counted, names.len(), "every vote is either listed or counted");
}

/// Each judgement of the deadlines tells the human about at most one unresolved proposal: a notification command that
/// hangs then holds the owner's loop for one notice at a time, and the rest wait for the next tick.
#[tokio::test]
async fn a_tick_notifies_at_most_one_unresolved_proposal() {
    let mut checked = checked_owner_with(
        &pair_state(),
        "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervision]\nagreement = \"consensus_or_human\"\n[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.beta]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.gamma]\ncli = \"claude\"\npermissions = [\"stop\"]\n",
    )
    .await;
    let mut ids = Vec::new();
    for by in ["alpha", "beta", "gamma"] {
        let id = offer(
            &mut checked.owner,
            by,
            Command::Stop(ControlRequest {
                target: Target::Task(task(2)),
            }),
        )
        .await
        .unwrap()
        .unwrap();
        ids.push(id);
    }

    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    let notified = |daemon: &Daemon| ids.iter().map(|id| notices_about(daemon, id)).sum::<usize>();
    for judgement in 1..=3 {
        checked.owner.expire_proposals(at_deadline).await.unwrap();
        assert_eq!(
            notified(&checked.daemon),
            judgement,
            "judgement {judgement} notifies one more proposal, not all of them at once"
        );
    }
    for id in &ids {
        assert_eq!(notices_about(&checked.daemon, id), 1, "{id} is notified once");
    }
}

/// A notification command that does not finish holds the owner's loop for one delivery budget, not for the command's
/// own timeout: the owner keeps answering requests, and a later judgement sends the notice again.
#[tokio::test(start_paused = true)]
async fn a_hanging_notification_command_holds_the_owner_for_the_budget_only() {
    let mut checked = checked_owner_with(
        &pair_state(),
        "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[notifications]\ncommand = [\"sh\", \"-c\", \"sleep 600\", \"x\"]\n[supervision]\nagreement = \"consensus_or_human\"\n[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.beta]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.gamma]\ncli = \"claude\"\npermissions = [\"stop\"]\n",
    )
    .await;
    offer(
        &mut checked.owner,
        "alpha",
        Command::Stop(ControlRequest {
            target: Target::Task(task(2)),
        }),
    )
    .await
    .unwrap()
    .unwrap();

    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    let started = tokio::time::Instant::now();
    checked.owner.expire_proposals(at_deadline).await.unwrap();

    assert_one_budget(started.elapsed());
}

/// Checks the owner's wait for one delivery: the budget, plus the reaping of the stopped command. The paused clock counts
/// that reaping wait (at most ten seconds) in full, so the wait is the budget up to that bound. A command that ran to its
/// own 30-second limit would take longer than the bound, and fails this check.
fn assert_one_budget(elapsed: std::time::Duration) {
    let budget = std::time::Duration::from_secs(5);
    let reaping = std::time::Duration::from_secs(10);
    assert!(
        elapsed >= budget && elapsed <= budget + reaping,
        "one judgement waits one budget, not {elapsed:?}"
    );
}

/// A notice whose command timed out counts as sent, since its file exists: the next judgements neither run the command
/// nor write a second file, and the owner's loop is held for one budget per retry interval, not at every tick.
#[tokio::test(start_paused = true)]
async fn a_timed_out_notice_waits_before_its_next_attempt() {
    let mut checked = checked_owner_with(
        &pair_state(),
        "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[notifications]\ncommand = [\"sh\", \"-c\", \"sleep 600\", \"x\"]\n[supervision]\nagreement = \"consensus_or_human\"\n[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.beta]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.gamma]\ncli = \"claude\"\npermissions = [\"stop\"]\n",
    )
    .await;
    let id = offer(
        &mut checked.owner,
        "alpha",
        Command::Stop(ControlRequest {
            target: Target::Task(task(2)),
        }),
    )
    .await
    .unwrap()
    .unwrap();

    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();
    assert_eq!(
        notices_about(&checked.daemon, &id),
        1,
        "the first attempt writes its notice"
    );

    let started = tokio::time::Instant::now();
    checked.owner.expire_proposals(at_deadline).await.unwrap();
    assert_eq!(
        started.elapsed(),
        std::time::Duration::ZERO,
        "the next judgement does not run the command"
    );
    assert_eq!(
        notices_about(&checked.daemon, &id),
        1,
        "the next judgement writes no notice"
    );

    for _ in 0..20 {
        checked.owner.expire_proposals(at_deadline).await.unwrap();
    }
    assert_eq!(
        notices_about(&checked.daemon, &id),
        1,
        "a timed-out notice has its file: a later judgement does not write a second one"
    );
    assert!(
        checked.owner.parts.state.proposal_escalations().contains(&id),
        "the timed-out notice counts as sent, so the proposal is handed to the human"
    );
}

/// With several unresolved proposals and a command that hangs, one judgement returns within the delivery budget, and
/// the notices that are left go out on later judgements once the command answers.
#[tokio::test(start_paused = true)]
async fn the_notices_left_after_a_hanging_command_go_out_once_it_answers() {
    let mut checked = checked_owner_with(
        &pair_state(),
        "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[notifications]\ncommand = [\"sh\", \"-c\", \"if [ -e answer ]; then exit 0; fi; sleep 600\", \"x\"]\n[supervision]\nagreement = \"consensus_or_human\"\n[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.beta]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.gamma]\ncli = \"claude\"\npermissions = [\"stop\"]\n",
    )
    .await;
    let mut ids = Vec::new();
    for by in ["alpha", "beta", "gamma"] {
        let id = offer(
            &mut checked.owner,
            by,
            Command::Stop(ControlRequest {
                target: Target::Task(task(2)),
            }),
        )
        .await
        .unwrap()
        .unwrap();
        ids.push(id);
    }

    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    let started = tokio::time::Instant::now();
    checked.owner.expire_proposals(at_deadline).await.unwrap();
    assert_one_budget(started.elapsed());

    // The command answers by a real process: the paused clock would run its timeout first, so real time resumes here.
    tokio::time::resume();
    let notices = checked.daemon.home.notifications_dir();
    std::fs::create_dir_all(&notices).unwrap();
    std::fs::write(notices.join("answer"), "").unwrap();
    for _ in 0..40 {
        checked.owner.expire_proposals(at_deadline).await.unwrap();
    }
    for id in &ids {
        assert!(
            checked.owner.parts.state.proposal_escalations().contains(id),
            "{id} is handed to the human once the command answers"
        );
    }
}

/// A full backlog of unresolved proposals (the room keeps 128) and a notification command that hangs: every judgement
/// of the owner returns within one delivery budget, so the owner keeps answering requests, and no proposal gets a
/// second notice while the others wait for their turn.
#[tokio::test(start_paused = true)]
async fn a_hanging_command_with_a_full_backlog_holds_each_judgement_for_one_budget() {
    let mut checked = checked_owner_with(
        &pair_state(),
        "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[notifications]\ncommand = [\"sh\", \"-c\", \"sleep 600\", \"x\"]\n[supervision]\nagreement = \"consensus_or_human\"\n[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.beta]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.gamma]\ncli = \"claude\"\npermissions = [\"stop\"]\n",
    )
    .await;
    let supervisors = ["alpha", "beta", "gamma"];
    let mut ids = Vec::new();
    for n in 0..128 {
        let by = supervisors[n % supervisors.len()];
        let id = offer(
            &mut checked.owner,
            by,
            Command::Stop(ControlRequest {
                target: Target::Task(task(2)),
            }),
        )
        .await
        .unwrap()
        .unwrap();
        ids.push(id);
    }

    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    for _ in 0..30 {
        let started = tokio::time::Instant::now();
        checked.owner.expire_proposals(at_deadline).await.unwrap();
        let elapsed = started.elapsed();
        if elapsed > std::time::Duration::ZERO {
            assert_one_budget(elapsed);
        }
    }

    let notified: usize = ids.iter().map(|id| notices_about(&checked.daemon, id)).sum();
    assert!(notified >= 1, "the backlog is attempted while the command hangs");
    for id in &ids {
        assert!(
            notices_about(&checked.daemon, id) <= 1,
            "{id} is never given a second notice file"
        );
    }
}

/// A notification command that takes nearly the whole delivery budget and then succeeds still backs the deadlines off:
/// the judgements after it start no command, so a full backlog cannot hold the owner's loop at every tick. The command
/// runs on the real clock: a paused clock would time it out, which already backs off.
#[tokio::test]
async fn a_slow_notification_command_that_succeeds_backs_off_the_next_judgements() {
    let mut checked = checked_owner_with(
        &pair_state(),
        "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[notifications]\ncommand = [\"sh\", \"-c\", \"sleep 4\", \"x\"]\n[supervision]\nagreement = \"consensus_or_human\"\n[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.beta]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.gamma]\ncli = \"claude\"\npermissions = [\"stop\"]\n",
    )
    .await;
    let supervisors = ["alpha", "beta", "gamma"];
    let mut ids = Vec::new();
    for n in 0..128 {
        let by = supervisors[n % supervisors.len()];
        let id = offer(
            &mut checked.owner,
            by,
            Command::Stop(ControlRequest {
                target: Target::Task(task(2)),
            }),
        )
        .await
        .unwrap()
        .unwrap();
        ids.push(id);
    }

    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    let notified = |daemon: &Daemon| ids.iter().map(|id| notices_about(daemon, id)).sum::<usize>();

    checked.owner.expire_proposals(at_deadline).await.unwrap();
    let after_slow = notified(&checked.daemon);
    assert_eq!(after_slow, 1, "the first judgement notifies one proposal");

    for _ in 0..12 {
        let started = tokio::time::Instant::now();
        checked.owner.expire_proposals(at_deadline).await.unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(1),
            "a judgement after a slow delivery starts no command, it took {:?}",
            started.elapsed()
        );
    }
    assert_eq!(
        notified(&checked.daemon),
        after_slow,
        "no notice is written while the backoff lasts"
    );

    checked.owner.expire_proposals(at_deadline).await.unwrap();
    assert_eq!(
        notified(&checked.daemon),
        after_slow + 1,
        "delivery resumes with the next proposal after the backoff"
    );
    for id in &ids {
        assert!(
            notices_about(&checked.daemon, id) <= 1,
            "{id} is never given a second notice file"
        );
    }
}

/// Under `lead` the lead rotates every `lead_hours`: after one hour beta leads, so beta's yes runs gamma's proposal,
/// and alpha's yes, from the former lead, is only recorded.
#[tokio::test]
async fn the_lead_of_the_time_of_the_vote_runs_the_proposal() {
    use super::voting::Routed;

    let mut checked = checked_owner_with(
        &pair_state(),
        "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervision]\nagreement = \"lead\"\nlead_hours = 1\n[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.beta]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.gamma]\ncli = \"claude\"\npermissions = [\"stop\"]\n",
    )
    .await;
    checked.daemon.clock.advance(time::Duration::hours(1));
    let id = offer(
        &mut checked.owner,
        "gamma",
        Command::Stop(ControlRequest {
            target: Target::Task(task(2)),
        }),
    )
    .await
    .unwrap()
    .unwrap();

    let former_lead = vote_on(&mut checked.owner, "alpha", &id, true, "the former lead agrees").await;
    assert!(
        !matches!(former_lead, Routed::Dispatch(..)),
        "the former lead's yes does not run the proposal"
    );
    assert_eq!(
        checked.owner.parts.state.proposal_settlement(&id),
        None,
        "the former lead's yes leaves the proposal open"
    );

    let current_lead = vote_on(&mut checked.owner, "beta", &id, true, "the current lead agrees").await;
    assert!(
        matches!(current_lead, Routed::Dispatch(..)),
        "the current lead's yes runs the proposal"
    );
    checked.started.writer.close().unwrap();
}

/// The configuration of the lead rule with two supervisors, alpha the lead of the first hours.
const LEAD_CONFIG: &str = "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervision]\nagreement = \"lead\"\n[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.beta]\ncli = \"claude\"\npermissions = [\"stop\"]\n";

/// How many room entries of `owner` mention `needle`.
fn room_mentions(owner: &Owner, needle: &str) -> usize {
    owner
        .parts
        .state
        .room()
        .iter()
        .filter(|entry| String::from(entry.text.clone()).contains(needle))
        .count()
}

/// Under the lead rule the lead's own proposal runs at its deadline when no supervisor voted no: it is settled as agreed,
/// recorded in the room once, and not announced to the human.
#[tokio::test]
async fn a_lead_proposal_runs_at_its_deadline_without_a_no() {
    let mut checked = checked_owner_with(&pair_state(), LEAD_CONFIG).await;
    let id = stop_proposal(&mut checked).await;

    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();

    assert_eq!(
        checked.owner.parts.state.proposal_settlement(&id),
        Some(agent_core::state::Settlement::Agreed),
        "the lead's proposal is agreed at its deadline"
    );
    assert_eq!(
        room_mentions(&checked.owner, "executing"),
        1,
        "the run is recorded once in the room"
    );
    assert_eq!(
        notices_about(&checked.daemon, &id),
        0,
        "an agreed proposal is not announced to the human"
    );
    checked.started.writer.close().unwrap();
}

/// A proposal agreed at its deadline is settled in the saved state, so an owner started again from that state does not
/// run it a second time.
#[tokio::test]
async fn a_lead_proposal_run_at_the_deadline_is_not_run_again_after_a_restart() {
    let mut checked = checked_owner_with(&pair_state(), LEAD_CONFIG).await;
    let id = stop_proposal(&mut checked).await;
    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();
    checked.started.writer.close().unwrap();

    let saved = checked.owner.parts.store.load().await.unwrap();
    let mut restarted = checked_owner_with(&saved, LEAD_CONFIG).await;
    restarted.daemon.clock.advance(time::Duration::minutes(16));
    let later = Timestamp::now(&restarted.owner.parts.clock).unwrap();
    restarted.owner.expire_proposals(later).await.unwrap();

    assert_eq!(
        restarted.owner.parts.state.proposal_settlement(&id),
        Some(agent_core::state::Settlement::Agreed),
        "the restarted owner keeps the settlement"
    );
    assert_eq!(
        room_mentions(&restarted.owner, "executing"),
        1,
        "the restarted owner does not run it again: the saved room keeps the one run of the first owner"
    );
    restarted.started.writer.close().unwrap();
}

/// A lead's proposal whose target no longer exists at its deadline is dropped and logged, never run late.
#[tokio::test]
async fn a_lead_proposal_whose_target_is_gone_at_the_deadline_is_dropped() {
    let mut checked = checked_owner_with(&pair_state(), LEAD_CONFIG).await;
    let id = offer(
        &mut checked.owner,
        "alpha",
        Command::Stop(ControlRequest {
            target: Target::Task(task(2)),
        }),
    )
    .await
    .unwrap()
    .unwrap();
    {
        let (_, mut member) = checked.owner.parts.state.find_task_mut(&task(2)).unwrap();
        member.transition(agent_core::status::TaskStatus::Running).unwrap();
        member.transition(agent_core::status::TaskStatus::Done).unwrap();
    }

    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();

    assert_eq!(
        checked.owner.parts.state.proposal_settlement(&id),
        Some(agent_core::state::Settlement::Dropped),
        "a proposal whose target is gone is dropped at its deadline"
    );
    assert_eq!(
        room_mentions(&checked.owner, "executing"),
        0,
        "a dropped proposal runs nothing"
    );
    checked.started.writer.close().unwrap();
}

/// The status of task 2 in `checked`'s state.
fn task_two_status(checked: &Checked) -> agent_core::status::TaskStatus {
    checked.owner.parts.state.find_task(&task(2)).unwrap().member.status()
}

/// The lead's proposal to stop task 2 is applied at its deadline: the run is the proposer's request, not only a record.
#[tokio::test]
async fn a_lead_stop_is_applied_at_its_deadline() {
    let mut checked = checked_owner_with(&pair_state(), LEAD_CONFIG).await;
    let id = stop_proposal(&mut checked).await;
    assert_ne!(task_two_status(&checked), agent_core::status::TaskStatus::Stopped);

    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();

    assert_eq!(
        checked.owner.parts.state.proposal_settlement(&id),
        Some(agent_core::state::Settlement::Agreed),
        "the lead's proposal is agreed at its deadline"
    );
    assert_eq!(
        task_two_status(&checked),
        agent_core::status::TaskStatus::Stopped,
        "the agreed stop is applied to task 2 at the deadline"
    );
    checked.started.writer.close().unwrap();
}

/// A proposal whose proposer is no longer configured when its deadline comes is dropped, recorded in the room, and its
/// command is not applied.
#[tokio::test]
async fn a_proposal_of_a_removed_proposer_is_dropped_at_its_deadline() {
    let mut checked = checked_owner_with(&pair_state(), LEAD_CONFIG).await;
    let id = offer(
        &mut checked.owner,
        "beta",
        Command::Stop(ControlRequest {
            target: Target::Task(task(2)),
        }),
    )
    .await
    .unwrap()
    .unwrap();
    let saved = checked.owner.parts.state.clone();
    checked.started.writer.close().unwrap();

    let without_beta = "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervision]\nagreement = \"lead\"\n[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"stop\"]\n";
    let mut restarted = checked_owner_with(&saved, without_beta).await;
    restarted.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&restarted.owner.parts.clock).unwrap();
    restarted.owner.expire_proposals(at_deadline).await.unwrap();

    assert_eq!(
        restarted.owner.parts.state.proposal_settlement(&id),
        Some(agent_core::state::Settlement::Dropped),
        "a proposal of a removed proposer is dropped at its deadline"
    );
    assert_eq!(
        room_mentions(&restarted.owner, &format!("{id} dropped")),
        1,
        "the drop is recorded in the room once"
    );
    assert_eq!(
        task_two_status(&restarted),
        agent_core::status::TaskStatus::Queued,
        "a dropped proposal does not stop task 2"
    );
    restarted.started.writer.close().unwrap();
}

/// A proposal agreed at its deadline is saved, so an owner started from the stored state does not run it again.
#[tokio::test]
async fn a_lead_proposal_run_at_the_deadline_is_saved_before_a_restart() {
    let mut checked = checked_owner_with(&pair_state(), LEAD_CONFIG).await;
    let id = stop_proposal(&mut checked).await;
    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();
    checked.started.writer.close().unwrap();

    let stored = checked.owner.parts.store.load().await.unwrap();
    assert_eq!(
        stored.proposal_settlement(&id),
        Some(agent_core::state::Settlement::Agreed),
        "the settlement is on disk once the run is recorded"
    );
    let mut restarted = checked_owner_with(&stored, LEAD_CONFIG).await;
    restarted.daemon.clock.advance(time::Duration::minutes(16));
    let later = Timestamp::now(&restarted.owner.parts.clock).unwrap();
    restarted.owner.expire_proposals(later).await.unwrap();
    assert_eq!(
        room_mentions(&restarted.owner, "executing"),
        1,
        "the owner started from the stored state runs nothing again"
    );
    restarted.started.writer.close().unwrap();
}

/// A notice that cannot be written does not hold back an agreed proposal: the run happens at the same judgement.
#[tokio::test]
async fn a_failed_notice_does_not_hold_back_an_agreed_run() {
    let mut checked = checked_owner_with(&pair_state(), LEAD_CONFIG).await;
    let unresolved = offer(
        &mut checked.owner,
        "beta",
        Command::Stop(ControlRequest {
            target: Target::Task(task(2)),
        }),
    )
    .await
    .unwrap()
    .unwrap();
    let agreed = stop_proposal(&mut checked).await;
    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();

    let dir = checked.daemon.home.notifications_dir();
    if dir.exists() {
        std::fs::remove_dir_all(&dir).unwrap();
    }
    std::fs::write(&dir, "a file where the notifications directory belongs").unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();

    assert_eq!(
        checked.owner.parts.state.proposal_settlement(&agreed),
        Some(agent_core::state::Settlement::Agreed),
        "the agreed proposal runs although the notice of the other one was not written"
    );
    assert_eq!(
        checked.owner.parts.state.proposal_settlement(&unresolved),
        None,
        "the unresolved proposal stays open"
    );
    std::fs::remove_file(&dir).unwrap();
    checked.started.writer.close().unwrap();
}

/// An unresolved proposal whose notice cannot be written stays open over several judgements, and a proposal agreed later
/// still runs: the notice does not hold back the runs of the judgements that follow.
#[tokio::test]
async fn an_undeliverable_notice_does_not_hold_back_a_run_over_several_judgements() {
    let mut checked = checked_owner_with(&pair_state(), LEAD_CONFIG).await;
    let unresolved = offer(
        &mut checked.owner,
        "beta",
        Command::Stop(ControlRequest {
            target: Target::Task(task(2)),
        }),
    )
    .await
    .unwrap()
    .unwrap();
    checked.daemon.clock.advance(time::Duration::minutes(16));
    let first_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();

    let dir = checked.daemon.home.notifications_dir();
    if dir.exists() {
        std::fs::remove_dir_all(&dir).unwrap();
    }
    std::fs::write(&dir, "a file where the notifications directory belongs").unwrap();
    for _ in 0..4 {
        checked.owner.expire_proposals(first_deadline).await.unwrap();
    }
    assert_eq!(
        checked.owner.parts.state.proposal_settlement(&unresolved),
        None,
        "the unresolved proposal stays open while its notice cannot be written"
    );

    let agreed = stop_proposal(&mut checked).await;
    checked.daemon.clock.advance(time::Duration::minutes(16));
    let later = Timestamp::now(&checked.owner.parts.clock).unwrap();
    checked.owner.expire_proposals(later).await.unwrap();

    assert_eq!(
        checked.owner.parts.state.proposal_settlement(&agreed),
        Some(agent_core::state::Settlement::Agreed),
        "the agreed proposal runs after four judgements with an undeliverable notice"
    );
    assert_eq!(
        checked.owner.parts.state.proposal_settlement(&unresolved),
        None,
        "the unresolved proposal is still open: its notice still cannot be written"
    );
    std::fs::remove_file(&dir).unwrap();
    checked.started.writer.close().unwrap();
}

/// The deadline's settlement records the votes with their reasons in the room, so the supervisors read them once the
/// proposal is resolved.
#[tokio::test]
async fn the_deadline_resolution_records_every_vote_with_its_reason() {
    let mut checked = checked_owner_with(&pair_state(), LEAD_CONFIG).await;
    let id = stop_proposal(&mut checked).await;
    let _routed = vote_on(&mut checked.owner, "beta", &id, true, "looks fine").await;

    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();

    assert_eq!(
        checked.owner.parts.state.proposal_settlement(&id),
        Some(agent_core::state::Settlement::Agreed)
    );
    assert_eq!(
        room_mentions(&checked.owner, "looks fine"),
        1,
        "beta's reason is in the room once the proposal is settled"
    );
    checked.started.writer.close().unwrap();
}

/// The lead at a deadline is the lead of the proposal's opening: a proposal opened under the former lead is not run by
/// the new lead's silence, and the former lead's objection time is not cut short by the rotation.
#[tokio::test]
async fn a_deadline_reads_the_lead_of_the_opening() {
    let mut checked = checked_owner_with(
        &pair_state(),
        "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n[supervision]\nagreement = \"lead\"\nlead_hours = 1\n[supervisors.alpha]\ncli = \"claude\"\npermissions = [\"stop\"]\n[supervisors.beta]\ncli = \"claude\"\npermissions = [\"stop\"]\n",
    )
    .await;
    checked.daemon.clock.advance(time::Duration::minutes(55));
    let id = offer(
        &mut checked.owner,
        "beta",
        Command::Stop(ControlRequest {
            target: Target::Task(task(2)),
        }),
    )
    .await
    .unwrap()
    .unwrap();
    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();

    assert_eq!(
        checked.owner.parts.state.proposal_settlement(&id),
        None,
        "alpha led when beta proposed: without alpha's yes the proposal is not run at the deadline"
    );
    assert_eq!(
        notices_about(&checked.daemon, &id),
        1,
        "the unresolved proposal is handed to the human"
    );
    checked.started.writer.close().unwrap();
}

/// A notification command that is backing off does not hold back an agreed run: only the notices wait.
#[tokio::test]
async fn an_agreed_run_is_not_held_by_a_notice_backoff() {
    let mut checked = checked_owner_with(&pair_state(), LEAD_CONFIG).await;
    let id = stop_proposal(&mut checked).await;
    checked.owner.notice_retry_skips = 12;
    checked.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&checked.owner.parts.clock).unwrap();
    checked.owner.expire_proposals(at_deadline).await.unwrap();

    assert_eq!(
        checked.owner.parts.state.proposal_settlement(&id),
        Some(agent_core::state::Settlement::Agreed),
        "a backoff of the notices does not delay the deadline's run"
    );
    checked.started.writer.close().unwrap();
}

/// A proposal dropped at its deadline when no supervisor is configured any more is saved: with no room to write, the
/// settlement is the only record, and an owner started from the stored state does not judge it again.
#[tokio::test]
async fn a_drop_with_no_supervisor_left_is_saved_at_its_deadline() {
    let mut checked = checked_owner_with(&pair_state(), LEAD_CONFIG).await;
    let id = stop_proposal(&mut checked).await;
    let saved = checked.owner.parts.state.clone();
    checked.started.writer.close().unwrap();

    let no_supervisors = "\n[control]\nrequire_token = true\n[sandbox]\nmode = \"full\"\n";
    let mut restarted = checked_owner_with(&saved, no_supervisors).await;
    restarted.daemon.clock.advance(time::Duration::minutes(16));
    let at_deadline = Timestamp::now(&restarted.owner.parts.clock).unwrap();
    restarted.owner.expire_proposals(at_deadline).await.unwrap();

    let stored = restarted.owner.parts.store.load().await.unwrap();
    assert_eq!(
        stored.proposal_settlement(&id),
        Some(agent_core::state::Settlement::Dropped),
        "the drop is on disk"
    );
    restarted.started.writer.close().unwrap();
}
