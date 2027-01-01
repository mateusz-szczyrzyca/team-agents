//! The run of a task outside an open round is neither started nor kept, the coordinator excepted; the log records it
//! and the human is told once.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use agent_core::decide::visible::RunPermit;
use agent_core::ids::RoundId;
use agent_core::log::{LogEvent, LogLevel};
use agent_core::protocol::{Command, ControlRequest, Reply, StatusRequest, Target};
use agent_core::state::{
    Crew, InvestigationRecord, ItemPhase, MergeMode, NewRun, PrNumber, Review, ReviewOutcome, RoundEnd, RunEnd, State,
    TaskListText, Team, TeamMembers,
};
use agent_core::status::{ReviewVerdict, RunOutcome, TaskStatus};
use agent_runtime::history::Reader;
use tracing_subscriber::layer::SubscriberExt;

use crate::daemon::owner::fixture::{Daemon, agentbus_binary, pair_state};
use crate::fixtures::{at, investigator, member, normal, pr, repo, run, task, team_id};

/// The structured fields of the events a test looks at, as the subscriber receives them.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Events {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        /// The fields of one event.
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

/// The round of these tests.
fn round() -> RoundId {
    "round-20261111-153001-q1w2".parse().unwrap()
}

/// The pair of the fixture (coordinator task 1, member task 2) with one round of no item, `open` or abandoned, that the
/// last run of the member, which is queued, worked for; the coordinator is stopped.
fn pair_with_round(open: bool) -> State {
    let mut state = pair_state();
    state.open_round(&team_id(0), round(), None, at(1)).unwrap();
    worked_for(&mut state, 2, &round());
    state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();
    if !open {
        state.close_round(&round(), at(4), RoundEnd::Abandoned).unwrap();
    }
    state
}

/// A queued member assigned to an item whose round was abandoned; its old round remains attributable.
fn pair_with_abandoned_item_round() -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("claude-1")),
        members: vec![member(2, normal("claude-2"))],
        workers: vec![],
    })
    .unwrap();
    let mut state = State::new();
    state
        .insert_team(Team::new(
            team_id(0),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(LIST.to_owned()).unwrap(),
            crew,
        ))
        .unwrap();
    let item = "1.2".parse().unwrap();
    state.open_round(&team_id(0), round(), Some(item), at(1)).unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-2".parse().unwrap(),
                branch: "agents/claude-2/work".parse().unwrap(),
            },
        )
        .unwrap();
    worked_for(&mut state, 2, &round());
    state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();
    state.close_round(&round(), at(4), RoundEnd::Abandoned).unwrap();
    state
}

/// What a woken-member test leaves the item of the round as.
#[derive(Clone, Copy)]
enum Waiting {
    /// The pull request is open and waits for its reviews.
    InReview,
    /// Both reviews approved and the pull request waits to be merged.
    Approved,
    /// The round was abandoned.
    Abandoned,
}

/// The pair of the fixture (coordinator task 1, member task 2) whose earlier run recorded the round of item 1.2, with
/// the item in review or approved — or its round abandoned; the coordinator is stopped.
fn pair_with_waiting_item(waiting: Waiting) -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("claude-1")),
        members: vec![member(2, normal("claude-2"))],
        workers: vec![],
    })
    .unwrap();
    let mut state = State::new();
    state
        .insert_team(Team::new(
            team_id(0),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(LIST.to_owned()).unwrap(),
            crew,
        ))
        .unwrap();
    let item: agent_core::ids::ItemId = "1.2".parse().unwrap();
    state.open_round(&team_id(0), round(), Some(item), at(1)).unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-2".parse().unwrap(),
                branch: "agents/claude-2/work".parse().unwrap(),
            },
        )
        .unwrap();
    worked_for(&mut state, 2, &round());
    let pr = pr(7);
    let reviews = vec![Review {
        reviewer: "inv-1".parse().unwrap(),
        task: task(3),
        requested_at: at(20),
        outcome: ReviewOutcome::Submitted {
            verdict: ReviewVerdict::Approve,
            at: at(30),
        },
    }];
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.advance_item(
            item,
            ItemPhase::InReview {
                pr: pr.clone(),
                reviews: reviews.clone(),
            },
        )
        .unwrap();
        if matches!(waiting, Waiting::Approved) {
            team.advance_item(item, ItemPhase::Approved { pr, reviews }).unwrap();
        }
    }
    if matches!(waiting, Waiting::Abandoned) {
        state.close_round(&round(), at(4), RoundEnd::Abandoned).unwrap();
    }
    state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();
    state
}

/// Gives task `n` a run that worked for `round` and ended; the task is queued again.
fn worked_for(state: &mut State, n: u32, round: &RoundId) {
    state
        .find_task_mut(&task(n))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .begin_run(
            &task(n),
            NewRun {
                id: run(n),
                at: at(2),
                session: None,
                rounds: vec![round.clone()],
            },
        )
        .unwrap();
    let (_, mut found) = state.find_task_mut(&task(n)).unwrap();
    found
        .end_run(
            at(3),
            RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .unwrap();
    found.transition(TaskStatus::Queued).unwrap();
}

/// Lets the fake CLI of task `n` end the run it holds.
fn release(daemon: &Daemon, n: u32) {
    let dir = daemon.home.worktree_dir(&repo(), &task(n));
    std::fs::write(dir.join(".fake-continue"), "").unwrap();
}

/// The status of task `n` in the owner's state.
fn status(owner: &crate::daemon::owner::Owner, n: u32) -> TaskStatus {
    owner.parts.state.find_task(&task(n)).unwrap().member.status()
}

/// The notifications that tell a run stopped outside an open round.
fn told(daemon: &Daemon) -> Vec<String> {
    daemon
        .notifications()
        .into_iter()
        .filter(|text| text.contains("A run outside an open round was stopped"))
        .collect()
}

/// Lets the daemon go through its queue once more after the state a test has seen.
async fn after_an_admission_pass(daemon: &Daemon) {
    for _ in 0..2 {
        daemon
            .ask(Command::Status(StatusRequest { target: None }))
            .await
            .unwrap();
    }
}

// Rule: a queued member whose round was abandoned is not started: its task is stopped, the log records the stop with
// the round and `when=start`, and the human is told once.
#[tokio::test]
async fn a_queued_member_whose_round_is_closed_is_stopped_and_not_started() {
    let daemon = Daemon::new(&pair_with_abandoned_item_round(), None);
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();

    assert_eq!(status(&owner, 2), TaskStatus::Stopped);
    assert_eq!(owner.parts.state.find_task(&task(2)).unwrap().member.runs().len(), 1);
    let records = events.named("run_outside_round");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["task"], task(2).to_string());
    assert_eq!(records[0]["team"], team_id(0).to_string());
    assert_eq!(records[0]["agent"], "claude-2");
    assert_eq!(records[0]["when"], "start");
    assert_eq!(records[0]["rounds"], round().to_string());
    let notices = told(&daemon);
    assert_eq!(notices.len(), 1, "{:?}", daemon.notifications());
    assert!(notices[0].contains(&task(2).to_string()), "{notices:?}");
}

// Rule: the run of a member that goes on while its round is closed is stopped at the next look of its team: the task is
// stopped and the log records it with `when=running`.
#[tokio::test]
async fn a_running_member_whose_round_closes_is_stopped_at_the_next_look() {
    let daemon = Daemon::new(&pair_with_round(true), None);
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
    owner.start_queued().await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);
    assert_eq!(
        events.named("run_outside_round"),
        Vec::<BTreeMap<String, String>>::new()
    );

    owner
        .parts
        .state
        .close_round(&round(), at(10), RoundEnd::Abandoned)
        .unwrap();
    owner.look_after(&team_id(0)).await.unwrap();

    assert_eq!(status(&owner, 2), TaskStatus::Stopped);
    let records = events.named("run_outside_round");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["when"], "running");
    assert_eq!(records[0]["rounds"], round().to_string());
    assert_eq!(told(&daemon).len(), 1, "{:?}", daemon.notifications());
}

// Rule: the coordinator may run with no open round.
#[tokio::test]
async fn the_coordinator_starts_and_keeps_its_run_with_no_open_round() {
    let mut state = pair_state();
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();
    let daemon = Daemon::new(&state, None);
    daemon.scenario(1, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();
    owner.look_after(&team_id(0)).await.unwrap();

    assert_eq!(status(&owner, 1), TaskStatus::Running);
    assert_eq!(
        events.named("run_outside_round"),
        Vec::<BTreeMap<String, String>>::new()
    );
    assert_eq!(told(&daemon), Vec::<String>::new());
    release(&daemon, 1);
}

// Rule: a member of an open round starts and keeps its run as before.
#[tokio::test]
async fn a_member_of_an_open_round_starts_and_keeps_its_run() {
    let daemon = Daemon::new(&pair_with_round(true), None);
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();
    owner.look_after(&team_id(0)).await.unwrap();

    assert_eq!(status(&owner, 2), TaskStatus::Running);
    assert_eq!(
        events.named("run_outside_round"),
        Vec::<BTreeMap<String, String>>::new()
    );
    assert_eq!(told(&daemon), Vec::<String>::new());
    release(&daemon, 2);
}

/// The task list of the share tests: item 1.1 has a share, item 1.2 none.
const LIST: &str = "\
One share of one item.

1. Work
[ ] 1.1 Rewrite the merge step
    Do it.
    Expected result:
    - about 300 lines
    Checks:
    - run it
    Share: check every claim of this item
[ ] 1.2 Another item
    Do it.
    Expected result:
    - it works
    Checks:
    - run it
";

/// A team of the coordinator `inv-1` (task 1), `claude-1` (task 2), which holds item 1.1 in an open round, and
/// `claude-2` (task 3), which is given the share of that item and whose last run worked for the round of item 1.2 that
/// was abandoned; the tasks 1 and 2 are stopped.
fn team_with_a_share(given: bool) -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, investigator("inv-1")),
        members: vec![member(2, normal("claude-1")), member(3, normal("claude-2"))],
        workers: vec![],
    })
    .unwrap();
    let mut state = State::new();
    state
        .insert_team(Team::new(
            team_id(0),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(LIST.to_owned()).unwrap(),
            crew,
        ))
        .unwrap();
    let held: RoundId = "round-20261111-153002-q1w2".parse().unwrap();
    for (id, item, agent) in [(round(), "1.2", "claude-2"), (held, "1.1", "claude-1")] {
        let item: agent_core::ids::ItemId = item.parse().unwrap();
        state.open_round(&team_id(0), id.clone(), Some(item), at(1)).unwrap();
        state
            .team_mut(&team_id(0))
            .unwrap()
            .advance_item(
                item,
                ItemPhase::InProgress {
                    assignee: agent.parse().unwrap(),
                    branch: format!("agents/{agent}/work").parse().unwrap(),
                },
            )
            .unwrap();
    }
    worked_for(&mut state, 3, &round());
    state.close_round(&round(), at(4), RoundEnd::Abandoned).unwrap();
    for n in [1, 2] {
        state
            .find_task_mut(&task(n))
            .unwrap()
            .1
            .transition(TaskStatus::Stopped)
            .unwrap();
    }
    if given {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.open_shares("1.1".parse().unwrap(), at(5)).unwrap();
        team.give_share("1.1#1".parse().unwrap(), "claude-2".parse().unwrap(), task(3), at(5))
            .unwrap();
    }
    state
}

// Rule: a member that holds a share of an item of an open round is in that round: its run starts, and the next look does
// not stop it. Without the share the same member is outside every open round.
#[tokio::test]
async fn a_member_given_a_share_of_an_item_of_an_open_round_keeps_its_run() {
    let without = Daemon::new(&team_with_a_share(false), None);
    let (owner, _sinks) = without.bare_owner().await;
    assert_eq!(
        owner.run_permitted(&task(3), &[]).unwrap(),
        RunPermit::OutsideRound,
        "without a share the member is outside every open round"
    );
    drop(owner);

    let daemon = Daemon::new(&team_with_a_share(true), None);
    daemon.scenario(3, "hold");
    let (mut owner, _sinks_with) = daemon.bare_owner().await;
    assert_eq!(owner.run_permitted(&task(3), &[]).unwrap(), RunPermit::Allowed);
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();
    owner.look_after(&team_id(0)).await.unwrap();

    assert_eq!(status(&owner, 3), TaskStatus::Running);
    assert_eq!(
        events.named("run_outside_round"),
        Vec::<BTreeMap<String, String>>::new()
    );
    assert_eq!(told(&daemon), Vec::<String>::new());
    release(&daemon, 3);
}

// Rule: a daemon that starts with the queued task of an abandoned round stops it and tells the human once; started again
// it does not start the task and does not tell again.
#[tokio::test]
async fn a_daemon_started_with_such_a_task_queued_stops_it_once_and_again_after_a_restart() {
    let mut daemon = Daemon::new(&pair_with_round(false), None);
    daemon.scenario(2, "hold");
    daemon.start().await;

    let state = daemon.status_is(2, TaskStatus::Stopped).await;
    daemon
        .notification_with("A run outside an open round was stopped")
        .await;
    assert_eq!(state.find_task(&task(2)).unwrap().member.runs().len(), 1);
    daemon.stop().await.unwrap();

    daemon.start().await;
    after_an_admission_pass(&daemon).await;

    let state = daemon.state();
    assert_eq!(state.find_task(&task(2)).unwrap().member.status(), TaskStatus::Stopped);
    assert_eq!(state.find_task(&task(2)).unwrap().member.runs().len(), 1);
    assert_eq!(told(&daemon).len(), 1, "{:?}", daemon.notifications());
    daemon.stop().await.unwrap();
}

/// The request of `agent resume` for task `n`.
fn resume(n: u32) -> Command {
    Command::Resume(ControlRequest {
        target: Target::Task(task(n)),
    })
}

// Rule: `agent resume` of a task that is in no open round stops it again at once and tells the client which one: the
// reply is `ResumedOutsideRound`, no run starts and the human is not told a second time.
#[tokio::test]
async fn a_resume_of_a_member_outside_an_open_round_stops_it_again_and_says_so_without_a_second_notice() {
    let mut daemon = Daemon::new(&pair_with_round(false), None);
    daemon.scenario(2, "hold");
    daemon.start().await;
    daemon.status_is(2, TaskStatus::Stopped).await;
    daemon
        .notification_with("A run outside an open round was stopped")
        .await;

    let reply = daemon.ask(resume(2)).await.unwrap();

    assert_eq!(
        reply,
        Reply::ResumedOutsideRound {
            tasks: vec![task(2)],
            outside: vec![task(2)],
        }
    );
    after_an_admission_pass(&daemon).await;
    let state = daemon.state();
    assert_eq!(state.find_task(&task(2)).unwrap().member.status(), TaskStatus::Stopped);
    assert_eq!(state.find_task(&task(2)).unwrap().member.runs().len(), 1);
    assert_eq!(told(&daemon).len(), 1, "{:?}", daemon.notifications());
    daemon.stop().await.unwrap();
}

// Rule: every other resume answers `Applied`, as before.
#[tokio::test]
async fn a_resume_of_a_member_of_an_open_round_answers_applied_and_starts_its_run() {
    let mut state = pair_with_round(true);
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();
    let mut daemon = Daemon::new(&state, None);
    daemon.scenario(2, "hold");
    daemon.start().await;

    let reply = daemon.ask(resume(2)).await.unwrap();

    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![task(2)],
            entry: None,
        }
    );
    daemon.status_is(2, TaskStatus::Running).await;
    assert_eq!(told(&daemon), Vec::<String>::new());
    release(&daemon, 2);
    daemon.stop().await.unwrap();
}

/// Runs a daemon that stops a queued task outside an open round and records the event the daemon logged for it, for the
/// test that every log event has a production cause.
pub(in crate::daemon::owner) async fn record_run_outside_round(observed: &mut BTreeSet<LogEvent>) {
    let mut daemon = Daemon::new(&pair_with_round(false), None);
    daemon.scenario(2, "hold");
    daemon.start().await;
    daemon.status_is(2, TaskStatus::Stopped).await;
    daemon.stop().await.unwrap();

    let logs = Reader::open(&daemon.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap();
    let found = logs
        .iter()
        .find(|entry| entry.event() == LogEvent::RunOutsideRound)
        .expect("the daemon log has no run_outside_round record");
    assert_eq!(found.level(), LogLevel::Info);
    assert_eq!(found.team(), Some(&team_id(0)));
    observed.insert(LogEvent::RunOutsideRound);
}

// Rule 1 of the deviation from the letter of the item: a task of a team that has never had a round counts as in an open
// round, so that states written before rounds and bare fixtures run as before.
#[tokio::test]
async fn a_member_of_a_team_that_never_had_a_round_starts_its_run() {
    let mut state = pair_state();
    state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();
    let daemon = Daemon::new(&state, None);
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();
    owner.look_after(&team_id(0)).await.unwrap();

    assert_eq!(status(&owner, 2), TaskStatus::Running);
    assert_eq!(
        events.named("run_outside_round"),
        Vec::<BTreeMap<String, String>>::new()
    );
    release(&daemon, 2);
}

// Rule: a member that never ran, in a team whose every round is closed, is in no open round: the exemption of a task
// without a round history is gone.
#[tokio::test]
async fn a_member_with_no_run_in_a_team_whose_rounds_are_all_closed_is_stopped_once() {
    let mut state = pair_state();
    state.open_round(&team_id(0), round(), None, at(1)).unwrap();
    state.close_round(&round(), at(4), RoundEnd::Abandoned).unwrap();
    state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();
    let daemon = Daemon::new(&state, None);
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();

    assert_eq!(status(&owner, 2), TaskStatus::Stopped);
    assert_eq!(owner.parts.state.find_task(&task(2)).unwrap().member.runs(), &[]);
    let records = events.named("run_outside_round");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["when"], "start");
    assert_eq!(told(&daemon).len(), 1, "{:?}", daemon.notifications());
}

/// [`pair_with_round`] with an investigator, task 3, queued for the request 1 of the bus, which task `asker` filed.
async fn investigated_by(asker: u32, open: bool) -> (Daemon, crate::daemon::owner::Owner) {
    let mut state = pair_with_round(open);
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();
    let investigator_task = task(3);
    state
        .add_reviewer(&team_id(0), member(3, investigator("inv-1")))
        .unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .record_investigation(InvestigationRecord {
            id: std::num::NonZeroU32::MIN,
            task: investigator_task.clone(),
            started: at(5),
            failed_with: Vec::new(),
        });
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    daemon.scenario(3, "hold");
    let (owner, _sinks) = daemon.bare_owner().await;
    let id = owner
        .parts
        .bus
        .inv_add_conflict(&agent_runtime::agentbus::NewConflictRequest {
            from_agent: format!("claude-{asker}").parse().unwrap(),
            from_task: task(asker),
            repo: repo(),
            branch: "agents/claude/work".parse().unwrap(),
            item: "1.1".parse().unwrap(),
            question: "Resolve the conflict.".to_owned(),
            pr_url: "https://github.example.com/o/r/pull/1".to_owned(),
            pr_number: PrNumber::new(std::num::NonZeroU32::MIN),
        })
        .await
        .unwrap();
    assert_eq!(id, std::num::NonZeroU32::MIN);
    owner
        .parts
        .bus
        .inv_set(
            id,
            &agent_runtime::agentbus::InvTransition::Running {
                task: investigator_task,
            },
        )
        .await
        .unwrap();
    (daemon, owner)
}

// Rule 2: an investigator is in the rounds of the task that asked it, and the coordinator may run with no open round.
#[tokio::test]
async fn an_investigator_asked_by_the_coordinator_of_a_team_with_no_open_round_runs() {
    let (daemon, mut owner) = investigated_by(1, false).await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();
    owner.look_after(&team_id(0)).await.unwrap();

    assert_eq!(status(&owner, 3), TaskStatus::Running);
    assert_eq!(
        events.named("run_outside_round"),
        Vec::<BTreeMap<String, String>>::new()
    );
    release(&daemon, 3);
}

// Rule 2: an investigator asked by a member that is in no open round is in none either and is stopped at its start.
#[tokio::test]
async fn an_investigator_asked_by_a_member_outside_every_open_round_is_stopped() {
    let (daemon, mut owner) = investigated_by(2, false).await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();

    assert_eq!(status(&owner, 3), TaskStatus::Stopped);
    let records = events.named("run_outside_round");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["task"], task(3).to_string());
    assert_eq!(records[0]["when"], "start");
    assert_eq!(told(&daemon).len(), 1, "{:?}", daemon.notifications());
}

// Rule 2: an investigator asked by a member of an open round runs.
#[tokio::test]
async fn an_investigator_asked_by_a_member_of_an_open_round_runs() {
    let (daemon, mut owner) = investigated_by(2, true).await;

    owner.start_queued().await.unwrap();
    owner.look_after(&team_id(0)).await.unwrap();

    assert_eq!(status(&owner, 3), TaskStatus::Running);
    release(&daemon, 3);
}

// Regression: restart must retain suppression even when a stopped task is queued again.
#[tokio::test]
async fn a_queued_outsider_after_restart_keeps_its_notice_generation() {
    let mut daemon = Daemon::new(&pair_with_round(false), None);
    daemon.scenario(2, "hold");
    daemon.start().await;
    daemon.status_is(2, TaskStatus::Stopped).await;
    daemon
        .notification_with("A run outside an open round was stopped")
        .await;
    daemon.stop().await.unwrap();
    let mut state = daemon.state();
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Queued)
        .unwrap();
    std::fs::write(daemon.home.state_file(), state.to_json().unwrap()).unwrap();
    daemon.start().await;
    let state = daemon.status_is(2, TaskStatus::Stopped).await;
    after_an_admission_pass(&daemon).await;
    assert_eq!(state.find_task(&task(2)).unwrap().member.runs().len(), 1);
    assert_eq!(told(&daemon).len(), 1);
    daemon.stop().await.unwrap();
}

// Regression: resume consults durable notice bookkeeping after restart, twice without another run or notice.
#[tokio::test]
async fn an_outsider_resumed_after_restart_is_reported_without_another_notice() {
    let mut daemon = Daemon::new(&pair_with_round(false), None);
    daemon.scenario(2, "hold");
    daemon.start().await;
    daemon.status_is(2, TaskStatus::Stopped).await;
    daemon
        .notification_with("A run outside an open round was stopped")
        .await;
    daemon.stop().await.unwrap();
    daemon.start().await;
    for _ in 0..2 {
        assert_eq!(
            daemon.ask(resume(2)).await.unwrap(),
            Reply::ResumedOutsideRound {
                tasks: vec![task(2)],
                outside: vec![task(2)],
            }
        );
        let state = daemon.status_is(2, TaskStatus::Stopped).await;
        assert_eq!(state.find_task(&task(2)).unwrap().member.runs().len(), 1);
    }
    assert_eq!(told(&daemon).len(), 1);
    daemon.stop().await.unwrap();
}

/// Registers the fixture's crew on the real bus and wakes the sleeping target with a message.
async fn wake_on_bus(owner: &crate::daemon::owner::Owner, daemon: &Daemon, n: u32) {
    use agent_runtime::agentbus::{BusTier, MemberState, NewMember, NewTeam, Outgoing, Recipient};
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let members = team
        .crew()
        .roster()
        .into_iter()
        .map(|(_, member)| {
            let agent = member.agent().name().parse().unwrap();
            let entry = NewMember {
                task: member.task().clone(),
                branch: format!("agents/{}/work", member.agent().name()).parse().unwrap(),
                worktree: daemon
                    .home
                    .worktree_dir(&repo(), member.task())
                    .to_str()
                    .unwrap()
                    .parse()
                    .unwrap(),
                tier: BusTier::Normal,
                state: MemberState::Sleeping,
                provider: None,
            };
            (agent, entry)
        })
        .collect();
    owner
        .parts
        .bus
        .team_create(&NewTeam {
            id: team_id(0),
            repo: repo(),
            lead: Some(team.crew().roster()[0].1.agent().name().parse().unwrap()),
            members,
        })
        .await
        .unwrap();
    let agent = owner
        .parts
        .state
        .find_task(&task(n))
        .unwrap()
        .member
        .agent()
        .name()
        .parse()
        .unwrap();
    owner
        .parts
        .bus
        .send(
            &"human".parse().unwrap(),
            &Recipient::Agent(agent),
            &Outgoing::Chat {
                text: "Continue the assigned work.".to_owned(),
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn a_bus_woken_member_of_an_abandoned_round_is_stopped_without_a_new_run() {
    let mut state = pair_with_round(false);
    for next in [TaskStatus::Running, TaskStatus::Waiting] {
        state.find_task_mut(&task(2)).unwrap().1.transition(next).unwrap();
    }
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    wake_on_bus(&owner, &daemon, 2).await;
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Queued);
    owner.start_queued().await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Stopped);
    assert_eq!(owner.parts.state.find_task(&task(2)).unwrap().member.runs().len(), 1);
    assert_eq!(told(&daemon).len(), 1);
}

// Rule: a member woken by a bus message while its item's round is open with the pull request in review runs for that
// round: the run starts, records the round, and no notice is made.
#[tokio::test]
async fn a_bus_woken_member_of_an_item_in_review_runs_for_its_round() {
    let mut state = pair_with_waiting_item(Waiting::InReview);
    for next in [TaskStatus::Running, TaskStatus::Waiting] {
        state.find_task_mut(&task(2)).unwrap().1.transition(next).unwrap();
    }
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    wake_on_bus(&owner, &daemon, 2).await;
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Queued);
    owner.start_queued().await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);
    let run = owner
        .parts
        .state
        .find_task(&task(2))
        .unwrap()
        .member
        .current_run()
        .expect("a run started");
    assert_eq!(run.rounds(), std::slice::from_ref(&round()));
    assert_eq!(told(&daemon), Vec::<String>::new());
    release(&daemon, 2);
}

// Rule: the same with the item approved.
#[tokio::test]
async fn a_bus_woken_member_of_an_approved_item_runs_for_its_round() {
    let mut state = pair_with_waiting_item(Waiting::Approved);
    for next in [TaskStatus::Running, TaskStatus::Waiting] {
        state.find_task_mut(&task(2)).unwrap().1.transition(next).unwrap();
    }
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    wake_on_bus(&owner, &daemon, 2).await;
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Queued);
    owner.start_queued().await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);
    let run = owner
        .parts
        .state
        .find_task(&task(2))
        .unwrap()
        .member
        .current_run()
        .expect("a run started");
    assert_eq!(run.rounds(), std::slice::from_ref(&round()));
    assert_eq!(told(&daemon), Vec::<String>::new());
    release(&daemon, 2);
}

// Rule: the same with the round abandoned: a round that is not open still stops the run.
#[tokio::test]
async fn a_bus_woken_member_of_an_abandoned_item_round_is_stopped() {
    let mut state = pair_with_waiting_item(Waiting::Abandoned);
    for next in [TaskStatus::Running, TaskStatus::Waiting] {
        state.find_task_mut(&task(2)).unwrap().1.transition(next).unwrap();
    }
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    wake_on_bus(&owner, &daemon, 2).await;
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Queued);
    owner.start_queued().await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Stopped);
    assert_eq!(owner.parts.state.find_task(&task(2)).unwrap().member.runs().len(), 1);
    assert_eq!(told(&daemon).len(), 1);
}

// Rule: a member stopped with no round of its own is told with the new notice, which has no `rounds ,`, and its log
// line says `rounds=none` rather than an empty value.
#[tokio::test]
async fn a_member_stopped_with_no_round_is_told_with_the_new_notice_and_logs_none() {
    let mut state = idle_admission_state(false, false);
    finished_idle_run(&mut state);
    let daemon = Daemon::new(&state, None);
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();

    assert_eq!(status(&owner, 2), TaskStatus::Stopped);
    let notices = told(&daemon);
    assert_eq!(notices.len(), 1, "{:?}", daemon.notifications());
    assert!(!notices[0].contains("rounds ,"), "{notices:?}");
    assert!(
        notices[0].contains("was to run with no round of its own"),
        "{notices:?}"
    );
    let records = events.named("run_outside_round");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["rounds"], "none");
}

#[tokio::test]
async fn a_bus_woken_given_share_holder_starts_and_stays_running() {
    let mut state = team_with_a_share(true);
    for next in [TaskStatus::Running, TaskStatus::Waiting] {
        state.find_task_mut(&task(3)).unwrap().1.transition(next).unwrap();
    }
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    daemon.scenario(3, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    wake_on_bus(&owner, &daemon, 3).await;
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 3), TaskStatus::Queued);
    owner.start_queued().await.unwrap();
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 3), TaskStatus::Running);
    assert_eq!(told(&daemon), Vec::<String>::new());
    release(&daemon, 3);
}

#[tokio::test]
async fn an_actual_in_round_run_rearms_the_notice_for_its_next_stop() {
    use agent_runtime::outside_round_notice::{self as notice, Record};
    let daemon = Daemon::new(&pair_with_round(true), None);
    daemon.scenario(2, "hold");
    notice::write(
        &daemon.home.task_dir(&task(2)),
        &Record {
            after: Some(run(2)),
            rearmed_by: None,
        },
    )
    .await
    .unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.start_queued().await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);
    owner
        .parts
        .state
        .close_round(&round(), at(10), RoundEnd::Abandoned)
        .unwrap();
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Stopped);
    assert_eq!(told(&daemon).len(), 1);
    assert_eq!(
        notice::read(&daemon.home.task_dir(&task(2)))
            .await
            .unwrap()
            .unwrap()
            .rearmed_by,
        None
    );
}

#[tokio::test]
async fn an_outsider_with_no_worktree_is_stopped_before_run_preparation() {
    let daemon = Daemon::new(&pair_with_round(false), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.start_queued().await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Stopped);
    assert_eq!(owner.parts.state.find_task(&task(2)).unwrap().member.runs().len(), 1);
    assert_eq!(told(&daemon).len(), 1);
}

/// An idle member or worker, without an assignment, in an itemless or item round.
fn idle_admission_state(worker: bool, itemless: bool) -> State {
    let participant = if worker {
        crate::fixtures::worker("worker-1")
    } else {
        normal("claude-1")
    };
    let idle = member(2, participant);
    let (members, workers) = if worker {
        (vec![member(3, normal("claude-2"))], vec![idle])
    } else {
        (vec![idle], vec![])
    };
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, investigator("inv-1")),
        members,
        workers,
    })
    .unwrap();
    let mut state = State::new();
    state
        .insert_team(Team::new(
            team_id(0),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new(if itemless { "Fix a typo.\n" } else { LIST }.to_owned()).unwrap(),
            crew,
        ))
        .unwrap();
    state
        .open_round(
            &team_id(0),
            round(),
            if itemless { None } else { Some("1.1".parse().unwrap()) },
            at(1),
        )
        .unwrap();
    if worker {
        state
            .find_task_mut(&task(3))
            .unwrap()
            .1
            .transition(TaskStatus::Stopped)
            .unwrap();
    }
    state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Stopped)
        .unwrap();
    state
}

/// Exercises admission and the subsequent owner checks for one approved exception.
async fn approved_idle_admission(itemless: bool) {
    for worker in [false, true] {
        let mut state = idle_admission_state(worker, itemless);
        // An itemless round covers later runs as well as a task's first run.
        if itemless {
            finished_idle_run(&mut state);
        }
        let daemon = Daemon::new(&state, None);
        if worker {
            let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
            std::fs::write(
                daemon.home.config_file(),
                config.replace(
                    "[tiers]",
                    "[agents.worker-1]\ncli = \"claude\"\n[tiers]\nworkers = [\"worker-1\"]",
                ),
            )
            .unwrap();
        }
        daemon.scenario(2, "hold");
        let (mut owner, _sinks) = daemon.bare_owner().await;
        let events = Events::default();
        let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

        owner.start_queued().await.unwrap();
        assert_eq!(
            status(&owner, 2),
            TaskStatus::Running,
            "worker={worker}, itemless={itemless}"
        );
        assert_eq!(
            owner
                .parts
                .state
                .find_task(&task(2))
                .unwrap()
                .member
                .current_run()
                .unwrap()
                .rounds(),
            &[]
        );
        owner.look_after(&team_id(0)).await.unwrap();
        assert_eq!(status(&owner, 2), TaskStatus::Running);
        assert_eq!(
            events.named("run_outside_round"),
            Vec::<BTreeMap<String, String>>::new()
        );

        owner
            .parts
            .state
            .close_round(&round(), at(10), RoundEnd::Abandoned)
            .unwrap();
        owner.look_after(&team_id(0)).await.unwrap();
        assert_eq!(status(&owner, 2), TaskStatus::Stopped);
        owner.look_after(&team_id(0)).await.unwrap();
        let records = events.named("run_outside_round");
        assert_eq!(records.len(), 1, "worker={worker}, itemless={itemless}: {records:?}");
        assert_eq!(records[0]["when"], "running");
        assert_eq!(told(&daemon).len(), 1);
    }
}

#[tokio::test]
async fn approved_itemless_admission_covers_later_runs_until_the_round_closes() {
    approved_idle_admission(true).await;
}

#[tokio::test]
async fn approved_first_run_admission_lasts_until_the_round_closes() {
    approved_idle_admission(false).await;
}

#[tokio::test]
async fn approved_first_run_admission_does_not_cover_later_idle_runs() {
    for worker in [false, true] {
        let mut state = idle_admission_state(worker, false);
        finished_idle_run(&mut state);
        let daemon = Daemon::new(&state, None);
        let (owner, _sinks) = daemon.bare_owner().await;
        assert_eq!(owner.run_permitted(&task(2), &[]).unwrap(), RunPermit::OutsideRound);
    }
}

/// Records an earlier idle run without assigning it to a round.
fn finished_idle_run(state: &mut State) {
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .begin_run(
            &task(2),
            NewRun {
                id: run(2),
                at: at(2),
                session: None,
                rounds: vec![],
            },
        )
        .unwrap();
    let (_, mut found) = state.find_task_mut(&task(2)).unwrap();
    found
        .end_run(
            at(3),
            RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .unwrap();
    found.transition(TaskStatus::Queued).unwrap();
}

/// Notice corruption must be reported only after the forbidden run has stopped.
#[tokio::test]
async fn a_running_outsider_is_stopped_even_with_a_broken_notice_record() {
    let daemon = Daemon::new(&pair_with_round(true), None);
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.start_queued().await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);
    std::fs::create_dir_all(daemon.home.task_dir(&task(2))).unwrap();
    std::fs::write(
        daemon.home.task_dir(&task(2)).join("outside-round-notice.json"),
        "not valid JSON",
    )
    .unwrap();
    owner
        .parts
        .state
        .close_round(&round(), at(10), RoundEnd::Abandoned)
        .unwrap();

    let error = owner
        .stop_runs_outside_rounds(&team_id(0))
        .await
        .expect_err("corrupt notice is reported");

    assert!(matches!(error, super::OwnerError::OutsideRoundNotice(_)));
    assert_eq!(status(&owner, 2), TaskStatus::Stopped);
    assert!(
        owner
            .parts
            .state
            .find_task(&task(2))
            .unwrap()
            .member
            .current_run()
            .is_none()
    );
    assert!(!owner.in_flight.contains(&task(2)));
}

/// One damaged notice must not prevent stopping or reporting another outsider.
#[tokio::test]
async fn a_broken_first_notice_does_not_leave_another_outsider_running() {
    for broken in [&[2][..], &[2, 3][..]] {
        let crew = Crew::team(TeamMembers {
            coordinator: member(1, investigator("inv-1")),
            members: vec![member(2, normal("claude-1")), member(3, normal("claude-2"))],
            workers: vec![],
        })
        .unwrap();
        let mut state = State::new();
        state
            .insert_team(Team::new(
                team_id(0),
                repo(),
                at(0),
                MergeMode::Autopilot,
                TaskListText::new("Fix a typo.\n".to_owned()).unwrap(),
                crew,
            ))
            .unwrap();
        state.open_round(&team_id(0), round(), None, at(1)).unwrap();
        state
            .find_task_mut(&task(1))
            .unwrap()
            .1
            .transition(TaskStatus::Stopped)
            .unwrap();
        let events = Events::default();
        let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));
        let daemon = Daemon::new(&state, None);
        daemon.scenario(2, "hold");
        daemon.scenario(3, "hold");
        let (mut owner, _sinks) = daemon.bare_owner().await;
        owner.start_queued().await.unwrap();
        for n in [2, 3] {
            assert_eq!(status(&owner, n), TaskStatus::Running);
        }
        for &n in broken {
            std::fs::create_dir_all(daemon.home.task_dir(&task(n))).unwrap();
            std::fs::write(
                daemon.home.task_dir(&task(n)).join("outside-round-notice.json"),
                "not valid JSON",
            )
            .unwrap();
        }
        owner
            .parts
            .state
            .close_round(&round(), at(10), RoundEnd::Abandoned)
            .unwrap();

        let error = owner
            .stop_runs_outside_rounds(&team_id(0))
            .await
            .expect_err("corrupt notice is reported");

        assert!(matches!(error, super::OwnerError::OutsideRoundNotice(_)));
        for n in [2, 3] {
            assert_eq!(status(&owner, n), TaskStatus::Stopped, "task {n}, broken {broken:?}");
            assert!(
                owner
                    .parts
                    .state
                    .find_task(&task(n))
                    .unwrap()
                    .member
                    .current_run()
                    .is_none()
            );
            assert!(!owner.in_flight.contains(&task(n)));
        }
        let records = events.named("run_outside_round");
        assert_eq!(records.len(), 2);
        for (record, n) in records.iter().zip([2, 3]) {
            assert_eq!(record["task"], task(n).to_string());
            assert_eq!(record["when"], "running");
        }
        assert_eq!(told(&daemon).len(), 2 - broken.len());
    }
}

#[tokio::test]
async fn a_bus_woken_member_inherits_a_review_round_before_its_latest_empty_run() {
    let mut state = pair_with_waiting_item(Waiting::InReview);
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .begin_run(
            &task(2),
            NewRun {
                id: run(20),
                at: at(40),
                session: None,
                rounds: vec![],
            },
        )
        .unwrap();
    {
        let (_, mut member) = state.find_task_mut(&task(2)).unwrap();
        member
            .end_run(
                at(41),
                RunEnd::Reported {
                    outcome: RunOutcome::Done,
                },
            )
            .unwrap();
        member.transition(TaskStatus::Waiting).unwrap();
    }
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    wake_on_bus(&owner, &daemon, 2).await;
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Queued);
    owner.start_queued().await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);
    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.current_run().unwrap().rounds(), std::slice::from_ref(&round()));
    assert_eq!(told(&daemon), Vec::<String>::new());
    release(&daemon, 2);
}

/// Records an earlier idle run, with no round, that ended with `end` (#557).
fn ended_idle_run(state: &mut State, n: u32, end: RunEnd) {
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Running)
        .unwrap();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .begin_run(
            &task(2),
            NewRun {
                id: run(n),
                at: at(n),
                session: None,
                rounds: vec![],
            },
        )
        .unwrap();
    let (_, mut found) = state.find_task_mut(&task(2)).unwrap();
    found.end_run(at(n + 1), end).unwrap();
    found.transition(TaskStatus::Queued).unwrap();
}

/// The end a restart of the daemon gives the run it kills: no `STATUS:` line and no exit code.
const fn killed_by_restart() -> RunEnd {
    RunEnd::NoStatus { exit_code: None }
}

#[tokio::test]
async fn a_first_idle_run_ended_by_a_restart_is_resumed_under_the_same_admission() {
    for worker in [false, true] {
        let mut state = idle_admission_state(worker, false);
        ended_idle_run(&mut state, 2, killed_by_restart());
        let daemon = Daemon::new(&state, None);
        let (owner, _sinks) = daemon.bare_owner().await;
        assert_eq!(
            owner.run_permitted(&task(2), &[]).unwrap(),
            RunPermit::Allowed,
            "worker={worker}"
        );
    }
}

#[tokio::test]
async fn a_first_idle_run_killed_by_two_restarts_is_still_resumed() {
    let mut state = idle_admission_state(false, false);
    ended_idle_run(&mut state, 2, killed_by_restart());
    ended_idle_run(&mut state, 4, killed_by_restart());
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    assert_eq!(owner.run_permitted(&task(2), &[]).unwrap(), RunPermit::Allowed);
}

#[tokio::test]
async fn a_resumed_first_idle_run_starts_and_is_not_stopped_while_the_round_is_open() {
    let mut state = idle_admission_state(false, false);
    ended_idle_run(&mut state, 2, killed_by_restart());
    let daemon = Daemon::new(&state, None);
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);
    assert_eq!(
        events.named("run_outside_round"),
        Vec::<BTreeMap<String, String>>::new()
    );
}

#[tokio::test]
async fn an_idle_run_after_a_reported_end_is_not_resumed_by_a_later_restart_kill() {
    let mut state = idle_admission_state(false, false);
    ended_idle_run(
        &mut state,
        2,
        RunEnd::Reported {
            outcome: RunOutcome::Done,
        },
    );
    ended_idle_run(&mut state, 4, killed_by_restart());
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    assert_eq!(owner.run_permitted(&task(2), &[]).unwrap(), RunPermit::OutsideRound);
}

#[tokio::test]
async fn an_idle_run_the_human_stopped_is_not_resumed_outside_a_round() {
    let mut state = idle_admission_state(false, false);
    ended_idle_run(&mut state, 2, RunEnd::Stopped);
    let daemon = Daemon::new(&state, None);
    let (owner, _sinks) = daemon.bare_owner().await;
    assert_eq!(owner.run_permitted(&task(2), &[]).unwrap(), RunPermit::OutsideRound);
}

pub(super) mod resume;

#[tokio::test]
async fn outside_round_records_its_stop_cause_in_run_ended() {
    let daemon = Daemon::new(&pair_with_round(true), None);
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let log = super::super::stop_log::StopLog::default();
    let _capture = log.subscribe();
    owner.start_queued().await.unwrap();
    owner
        .parts
        .state
        .close_round(&round(), at(10), RoundEnd::Abandoned)
        .unwrap();

    owner.look_after(&team_id(0)).await.unwrap();

    assert_eq!(log.causes(), vec!["outside_round"]);
}

#[tokio::test]
async fn outside_round_sets_member_idle_and_logs_cause_on_task_status_changed() {
    use agent_core::state::{IdleCause, StopCause};

    let daemon = Daemon::new(&pair_with_round(true), None);
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();
    owner
        .parts
        .state
        .close_round(&round(), at(10), RoundEnd::Abandoned)
        .unwrap();

    owner.look_after(&team_id(0)).await.unwrap();

    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Stopped);
    assert_eq!(member.idle(), Some(IdleCause::Stopped(StopCause::OutsideRound)));

    let stopped_row = events
        .named("task_status_changed")
        .into_iter()
        .find(|row| row.get("to").map(String::as_str) == Some("stopped"))
        .expect("task_status_changed row to stopped");
    assert_eq!(stopped_row.get("cause").map(String::as_str), Some("outside_round"));
}

#[tokio::test]
async fn queued_outside_round_sets_idle_outside_round_and_logs_cause() {
    use agent_core::state::{IdleCause, StopCause};

    let state = pair_with_round(false);
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();

    let member = owner.parts.state.find_task(&task(2)).unwrap().member;
    assert_eq!(member.status(), TaskStatus::Stopped);
    assert_eq!(member.idle(), Some(IdleCause::Stopped(StopCause::OutsideRound)));

    let stopped_row = events
        .named("task_status_changed")
        .into_iter()
        .find(|row| row.get("to").map(String::as_str) == Some("stopped"))
        .expect("task_status_changed row to stopped");
    assert_eq!(stopped_row.get("cause").map(String::as_str), Some("outside_round"));
}

#[tokio::test]
async fn a_first_idle_run_is_stopped_after_idle_run_minutes() {
    let state = idle_admission_state(false, false);
    let daemon = Daemon::new(&state, None);
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);

    daemon.clock.advance(time::Duration::minutes(6));
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Stopped);

    let records = events.named("run_outside_round");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["task"], task(2).to_string());
    assert_eq!(records[0]["when"], "running");
}

#[tokio::test]
async fn a_first_idle_run_younger_than_the_bound_keeps_running() {
    let state = idle_admission_state(false, false);
    let daemon = Daemon::new(&state, None);
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);

    daemon.clock.advance(time::Duration::minutes(4));
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);
    assert_eq!(
        events.named("run_outside_round"),
        Vec::<BTreeMap<String, String>>::new()
    );
}

#[tokio::test]
async fn idle_run_minutes_zero_keeps_the_old_exemption() {
    let state = idle_admission_state(false, false);
    let daemon = Daemon::new(&state, None);
    daemon.configure("[limits]\nidle_run_minutes = 0\n");
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);

    daemon.clock.advance(time::Duration::minutes(60));
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);
    assert_eq!(
        events.named("run_outside_round"),
        Vec::<BTreeMap<String, String>>::new()
    );
}

#[tokio::test]
async fn the_bound_does_not_touch_an_in_round_member() {
    let mut state = idle_admission_state(false, false);
    state
        .team_mut(&team_id(0))
        .unwrap()
        .advance_item(
            "1.1".parse().unwrap(),
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "agents/claude-1/work".parse().unwrap(),
            },
        )
        .unwrap();
    let daemon = Daemon::new(&state, None);
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);
    assert_eq!(
        owner
            .parts
            .state
            .find_task(&task(2))
            .unwrap()
            .member
            .current_run()
            .unwrap()
            .rounds(),
        &[round()]
    );

    daemon.clock.advance(time::Duration::minutes(60));
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);
    assert_eq!(
        events.named("run_outside_round"),
        Vec::<BTreeMap<String, String>>::new()
    );
}

#[tokio::test]
async fn the_bound_does_not_touch_an_itemless_round() {
    let state = idle_admission_state(false, true);
    let daemon = Daemon::new(&state, None);
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);

    daemon.clock.advance(time::Duration::minutes(60));
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);
    assert_eq!(
        events.named("run_outside_round"),
        Vec::<BTreeMap<String, String>>::new()
    );
}

#[tokio::test]
async fn a_worker_first_idle_run_is_bounded_too() {
    let state = idle_admission_state(true, false);
    let daemon = Daemon::new(&state, None);
    let config = std::fs::read_to_string(daemon.home.config_file()).unwrap();
    std::fs::write(
        daemon.home.config_file(),
        config.replace(
            "[tiers]",
            "[agents.worker-1]\ncli = \"claude\"\n[tiers]\nworkers = [\"worker-1\"]",
        ),
    )
    .unwrap();
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);

    daemon.clock.advance(time::Duration::minutes(6));
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Stopped);

    let records = events.named("run_outside_round");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["task"], task(2).to_string());
    assert_eq!(records[0]["when"], "running");
}

#[tokio::test]
async fn a_first_idle_run_is_stopped_at_the_exact_idle_run_minutes_cutoff() {
    let state = idle_admission_state(false, false);
    let daemon = Daemon::new(&state, None);
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);

    daemon.clock.advance(time::Duration::minutes(5));
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Stopped);

    let records = events.named("run_outside_round");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["task"], task(2).to_string());
    assert_eq!(records[0]["when"], "running");
}

#[tokio::test]
async fn a_first_idle_run_honours_a_non_default_idle_run_minutes_bound() {
    let state = idle_admission_state(false, false);
    let daemon = Daemon::new(&state, None);
    daemon.configure("[limits]\nidle_run_minutes = 10\n");
    daemon.scenario(2, "hold");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let events = Events::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.start_queued().await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);

    daemon.clock.advance(time::Duration::minutes(9));
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Running);
    assert_eq!(
        events.named("run_outside_round"),
        Vec::<BTreeMap<String, String>>::new()
    );

    daemon.clock.advance(time::Duration::minutes(1));
    owner.look_after(&team_id(0)).await.unwrap();
    assert_eq!(status(&owner, 2), TaskStatus::Stopped);

    let records = events.named("run_outside_round");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["task"], task(2).to_string());
    assert_eq!(records[0]["when"], "running");
}

/// Adds a notification command that appends the path of every notification it pushes to `pushed` in the home, and
/// returns that file.
fn pushing(daemon: &Daemon) -> std::path::PathBuf {
    let pushed = daemon.home.root().join("pushed");
    daemon.append_config(&format!(
        "[notifications]\ncommand = ['sh', '-c', 'echo \"$0\" >> \"{}\"']\n",
        pushed.display()
    ));
    pushed
}

// Rule: a member stopped with no round of its own — the normal wait for its item — is filed in the notifications but not
// pushed to the human (the human, 21.12.2026).
#[tokio::test]
async fn a_member_stopped_with_no_round_is_filed_but_not_pushed() {
    let mut state = idle_admission_state(false, false);
    finished_idle_run(&mut state);
    let daemon = Daemon::new(&state, None);
    daemon.scenario(2, "hold");
    let pushed = pushing(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.start_queued().await.unwrap();

    assert_eq!(status(&owner, 2), TaskStatus::Stopped);
    assert_eq!(told(&daemon).len(), 1, "{:?}", daemon.notifications());
    assert!(!pushed.exists(), "{:?}", std::fs::read_to_string(&pushed));
}

// Rule: a member stopped outside the rounds it was to work for is still pushed to the human: it may have work left.
#[tokio::test]
async fn a_member_stopped_outside_its_named_rounds_is_still_pushed() {
    let daemon = Daemon::new(&pair_with_abandoned_item_round(), None);
    daemon.scenario(2, "hold");
    let pushed = pushing(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner.start_queued().await.unwrap();

    assert_eq!(status(&owner, 2), TaskStatus::Stopped);
    assert_eq!(told(&daemon).len(), 1, "{:?}", daemon.notifications());
    let lines = std::fs::read_to_string(&pushed).unwrap();
    assert_eq!(lines.lines().count(), 1, "{lines}");
}
