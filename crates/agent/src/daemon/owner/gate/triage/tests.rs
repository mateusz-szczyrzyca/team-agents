//! A failed gate that ends after its member's run is given to a worker to read when `[workers] gate_triage` is on: the
//! member waits for the bus, the bus takes the request or refuses it, and a refusal wakes the member with the usual text.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command as Process;
use std::str::FromStr;
use std::sync::Arc;

use agent_core::config::{AbsolutePath, RepoName, Secrets};
use agent_core::history::MaxTextBytes;
use agent_core::ids::AgentName;
use agent_core::log::{LogEvent, LogLevel};
use agent_core::protocol::{Client, Command, GateRequest, Reply};
use agent_core::state::{GateOutcome, GateTree, RunEnd};
use agent_core::status::TaskStatus;
use agent_runtime::agentbus::AgentBus;
use agent_runtime::clock::SharedClock;
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Problem, Reader, Reporter, Setup};
use tokio::sync::oneshot;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use super::super::super::fixture::{Daemon, LogEvents, agentbus_binary, fake_cli, pair_state};
use super::super::super::{Message, Owner};
use crate::daemon::gate::GateJob;
use crate::daemon::team::BusJob;
use crate::fixtures::{task, team_id};

use super::TriageRefusal;

/// The reply of a gate command, which the test answers by hand.
type Answer = oneshot::Receiver<Result<Reply, agent_core::protocol::Failure>>;

/// The repository of the test's team, as the configuration names it.
const REPO: &str = "team-agents";

/// The log of the failed gate, as the message names it.
const LOG: &str = "/tmp/task-2/gate-1.log";

/// Sends the request of the gate of task `n` to the owner and returns the client's end of the answer.
async fn ask(owner: &mut Owner, n: u32) -> Answer {
    let (reply, answer) = oneshot::channel();
    owner
        .handle(Message::Request {
            authority: agent_core::decide::control::Authority::Legacy,
            client: Client::Cli,
            command: Command::Gate(GateRequest { task: task(n) }),
            reply,
        })
        .await
        .unwrap();
    answer
}

/// An owner of the home of `daemon` with a queue nobody serves, and the queue's other end.
async fn queued_owner(daemon: &Daemon) -> (Owner, tokio::sync::mpsc::Receiver<GateJob>) {
    let (owner, _sinks) = daemon.bare_owner().await;
    let (queue, waiting) = crate::daemon::gate::GateQueue::new();
    (owner.with_gate(queue), waiting)
}

/// Writes a configuration with two members, a worker `glm-1` and `[workers] gate_triage` set to `triage`, over the one
/// the fixture wrote, before the owner reads it. `bus` is the program the bus runs.
fn write_config(daemon: &Daemon, triage: bool, bus: &str) {
    let config = format!(
        "[agents.claude-1]\ncli = \"claude\"\n[agents.claude-2]\ncli = \"claude\"\n[agents.glm-1]\ncli = \"claude\"\n\
         [investigators.inv-1]\ncli = \"claude\"\n[plan]\nbounces = 0\n[tiers]\nnormal = [\"claude-1\", \"claude-2\"]\n\
         workers = [\"glm-1\"]\n[binaries]\nclaude = \"{}\"\nagentbus = \"{bus}\"\n[workers]\ngate_triage = {triage}\n\
         [watchdog]\nhang_minutes = 1\nhang_strikes = 3\n[verify]\nsandbox = false\n\
         [repos.{REPO}]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
        fake_cli()
    );
    std::fs::write(daemon.home.config_file(), config).unwrap();
}

/// Runs one git command in `dir` with a fixed identity, and fails the test when git does.
fn git(dir: &Path, args: &[&str]) {
    let output = Process::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Gives member task 2 a real worktree on its own branch, with the identity record the bus and the git boundary read.
fn member_worktree(daemon: &Daemon) {
    let repo_name = RepoName::from_str(REPO).unwrap();
    let source = daemon.home.root().join("source-repo");
    std::fs::create_dir_all(&source).unwrap();
    git(&source, &["init", "-q", "-b", "main"]);
    git(&source, &["commit", "-q", "--allow-empty", "-m", "Start"]);
    let worktree = daemon.home.worktree_dir(&repo_name, &task(2));
    std::fs::create_dir_all(worktree.parent().unwrap()).unwrap();
    let branch = format!("agents/claude-2/{}-1.1", task(2));
    git(
        &source,
        &["worktree", "add", "-q", "-b", &branch, worktree.to_str().unwrap()],
    );
    agent_runtime::git::identity::capture(&daemon.home, &worktree).unwrap();
}

/// Records one ended run of member task 2 that slept, and leaves it waiting.
fn record_sleeping_member(state: &mut agent_core::state::State) {
    let task_id = task(2);
    let mut team = state.team_mut(&team_id(0)).unwrap();
    team.begin_run(
        &task_id,
        agent_core::state::NewRun {
            id: crate::fixtures::run(1),
            at: crate::fixtures::at(10),
            session: None,
            rounds: Vec::new(),
        },
    )
    .unwrap();
    let (_, mut member) = team.find_mut(&task_id).unwrap();
    member.transition(TaskStatus::Running).unwrap();
    member
        .end_run(
            crate::fixtures::at(20),
            RunEnd::Reported {
                outcome: agent_core::status::RunOutcome::Sleeping,
            },
        )
        .unwrap();
    member.transition(TaskStatus::Waiting).unwrap();
}

/// A gate record with `outcome` at a fixed commit, with its log at [`LOG`].
fn gate_record(outcome: GateOutcome) -> agent_core::state::GateRecord {
    agent_core::state::GateRecord {
        tree: GateTree::Clean,
        result: agent_core::state::GateResult {
            head: "1111111111111111111111111111111111111111".parse().unwrap(),
            finished_at: crate::fixtures::at(30),
            outcome,
            log: AbsolutePath::from_str(LOG).unwrap(),
            check: None,
        },
    }
}

/// The outcome of a gate that failed.
fn failed() -> GateOutcome {
    GateOutcome::Failed {
        exit_code: std::num::NonZeroI32::new(1).unwrap(),
    }
}

/// Runs the gate of member task 2 to the end `outcome`, then handles the answer of its triage when there is one. Returns
/// the owner, whose outbox holds what the member is told.
async fn member_gate_to(daemon: &Daemon, outcome: GateOutcome) -> Owner {
    let (mut owner, mut waiting) = queued_owner(daemon).await;
    let _answer = ask(&mut owner, 2).await;
    let job = waiting.try_recv().unwrap();
    job.reply
        .send(Ok(Reply::GateRecorded {
            record: gate_record(outcome),
        }))
        .unwrap();
    let joined = owner.gate_answers.join_next_with_id().await.unwrap();
    owner.gate_answer_done(joined).unwrap();
    if let Some(triage) = owner.gate_triages.join_next_with_id().await {
        owner.gate_triage_done(triage).unwrap();
    }
    owner
}

/// The text of the one chat the owner queued for the member, which must be the only job.
fn only_chat(owner: &mut Owner) -> String {
    assert_eq!(owner.outbox.len(), 1, "{:?}", owner.outbox);
    match owner.outbox.pop_front().unwrap().job {
        BusJob::Chat { text, .. } => text,
        other => panic!("expected BusJob::Chat, got {other:?}"),
    }
}

/// Captures the log events of the test that holds the returned guard.
fn capture(events: &LogEvents) -> tracing::subscriber::DefaultGuard {
    tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()))
}

#[tokio::test]
async fn a_failed_gate_is_given_to_a_worker_and_the_member_waits_when_the_bus_takes_it() {
    let mut state = pair_state();
    record_sleeping_member(&mut state);
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    write_config(&daemon, true, agentbus_binary().to_str().unwrap());
    member_worktree(&daemon);
    let events = LogEvents::default();
    let _logged = capture(&events);

    let mut owner = member_gate_to(&daemon, failed()).await;

    let text = only_chat(&mut owner);
    assert!(text.contains("a worker reads its log"), "{text}");
    assert!(text.contains("as request H"), "{text}");
    assert!(text.contains(LOG), "{text}");
    assert_eq!(events.named("gate_triage_asked").len(), 1);
    let bus = AgentBus::new(
        agent_core::config::Program::from_str(agentbus_binary().to_str().unwrap()).unwrap(),
        AbsolutePath::from_str(daemon.home.root().to_str().unwrap()).unwrap(),
    );
    let listed = bus.helper_list(true).await.unwrap();
    assert_eq!(listed.len(), 1, "exactly one request, the triage, is queued");
    assert_eq!(listed[0].from, "claude-2".parse::<AgentName>().unwrap());
    assert_eq!(listed[0].from_task, task(2));
    assert_eq!(listed[0].step, None, "a triage is not a plan step");
    let given = bus.helper_next(&"glm-1".parse().unwrap()).await.unwrap().unwrap();
    assert!(given.request.starts_with("Gate triage of"), "{}", given.request);
    assert_eq!(given.from_task, task(2));
    assert!(text.contains(&format!("as request H{}", given.id.number())), "{text}");
    assert!(bus.helper_next(&"glm-1".parse().unwrap()).await.unwrap().is_none());
}

#[tokio::test]
async fn a_failed_gate_wakes_the_member_as_before_when_triage_is_off() {
    let mut state = pair_state();
    record_sleeping_member(&mut state);
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    write_config(&daemon, false, agentbus_binary().to_str().unwrap());

    let mut owner = member_gate_to(&daemon, failed()).await;

    let text = only_chat(&mut owner);
    assert!(text.contains("ended after your run did"), "{text}");
    assert!(owner.gate_triages.is_empty());
}

#[tokio::test]
async fn a_refused_triage_wakes_the_member_with_the_usual_text_and_logs_it() {
    let mut state = pair_state();
    record_sleeping_member(&mut state);
    let daemon = Daemon::new(&state, Some(Path::new("false")));
    write_config(&daemon, true, "false");
    member_worktree(&daemon);
    let events = LogEvents::default();
    let _logged = capture(&events);

    let mut owner = member_gate_to(&daemon, failed()).await;

    let text = only_chat(&mut owner);
    assert!(text.contains("ended after your run did"), "{text}");
    assert_eq!(events.named("gate_triage_not_asked").len(), 1);
}

#[tokio::test]
async fn a_passed_gate_is_not_triaged_when_triage_is_on() {
    let mut state = pair_state();
    record_sleeping_member(&mut state);
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    write_config(&daemon, true, agentbus_binary().to_str().unwrap());

    let mut owner = member_gate_to(&daemon, GateOutcome::Passed).await;

    let text = only_chat(&mut owner);
    assert!(text.contains("ended after your run did"), "{text}");
    assert!(text.contains("passed"), "{text}");
    assert!(owner.gate_triages.is_empty());
}

/// A reporter that prints nothing: the history rows are what the test reads.
#[derive(Debug)]
struct SilentReporter;

impl Reporter for SilentReporter {
    fn report(&self, _problem: &Problem) {}
}

/// Runs the triage of a failed gate with `bus`, the member's worktree in place, and returns the history rows of the run.
async fn triage_history_rows(bus: &Path) -> Vec<agent_core::log::LogEntry> {
    let mut state = pair_state();
    record_sleeping_member(&mut state);
    let daemon = Daemon::new(&state, Some(bus));
    write_config(&daemon, true, bus.to_str().unwrap());
    member_worktree(&daemon);
    let path = daemon.home.history_file();
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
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
        let mut owner = member_gate_to(&daemon, failed()).await;
        let _text = only_chat(&mut owner);
    }
    .with_subscriber(dispatch)
    .await;
    started.writer.close().unwrap();
    Reader::open(&path).unwrap().daemon_logs().unwrap()
}

/// Provokes [`LogEvent::GateTriageAsked`] and [`LogEvent::GateTriageNotAsked`] through the owner, as the daemon does, and
/// records them in `observed` once the history holds each one at its level.
pub(in crate::daemon::owner) async fn record_gate_triage_events(observed: &mut BTreeSet<LogEvent>) {
    let asked = Box::pin(triage_history_rows(agentbus_binary())).await;
    let row = asked
        .iter()
        .find(|entry| entry.event() == LogEvent::GateTriageAsked)
        .expect("a triage the bus takes must be recorded as gate_triage_asked");
    assert_eq!(row.level(), LogLevel::Info);
    assert_eq!(row.task(), Some(&task(2)));
    observed.insert(LogEvent::GateTriageAsked);

    let refused = Box::pin(triage_history_rows(Path::new("false"))).await;
    let row = refused
        .iter()
        .find(|entry| entry.event() == LogEvent::GateTriageNotAsked)
        .expect("a refused triage must be recorded as gate_triage_not_asked");
    assert_eq!(row.level(), LogLevel::Warn);
    assert_eq!(row.task(), Some(&task(2)));
    observed.insert(LogEvent::GateTriageNotAsked);
}

/// Runs the gate of member task 2 to the failed `outcome`, lets `change` alter the owner while the bus is still
/// answering the triage request, then handles that answer. Returns the owner, whose outbox holds what the member is told.
async fn member_gate_changed_while_the_bus_answers(daemon: &Daemon, change: impl FnOnce(&mut Owner)) -> Owner {
    let (mut owner, mut waiting) = queued_owner(daemon).await;
    let _answer = ask(&mut owner, 2).await;
    let job = waiting.try_recv().unwrap();
    job.reply
        .send(Ok(Reply::GateRecorded {
            record: gate_record(failed()),
        }))
        .unwrap();
    let joined = owner.gate_answers.join_next_with_id().await.unwrap();
    owner.gate_answer_done(joined).unwrap();
    change(&mut owner);
    if let Some(triage) = owner.gate_triages.join_next_with_id().await {
        owner.gate_triage_done(triage).unwrap();
    }
    owner
}

/// Moves member task 2 of the owner's state through `path`, the changes a member makes while its gate is out. Each step
/// must be a legal transition of the status machine.
fn move_member(owner: &mut Owner, path: &[TaskStatus]) {
    let mut team = owner.parts.state.team_mut(&team_id(0)).unwrap();
    let (_, mut member) = team.find_mut(&task(2)).unwrap();
    for status in path {
        member.transition(*status).unwrap();
    }
}

#[tokio::test]
async fn a_triage_answer_with_no_waiting_member_is_logged_and_wakes_nobody() {
    let mut state = pair_state();
    record_sleeping_member(&mut state);
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    write_config(&daemon, true, agentbus_binary().to_str().unwrap());
    let (mut owner, _waiting) = queued_owner(&daemon).await;
    let events = LogEvents::default();
    let _logged = capture(&events);
    owner.gate_triages.spawn(async { Err(TriageRefusal::NoBranch) });
    let joined = owner.gate_triages.join_next_with_id().await.unwrap();

    owner.gate_triage_done(joined).unwrap();

    assert!(owner.outbox.is_empty(), "{:?}", owner.outbox);
    assert_eq!(events.named("gate_triage_not_asked").len(), 1);
}

#[tokio::test]
async fn a_member_that_started_a_run_while_the_bus_answers_is_not_woken_by_the_triage() {
    let mut state = pair_state();
    record_sleeping_member(&mut state);
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    write_config(&daemon, true, agentbus_binary().to_str().unwrap());
    member_worktree(&daemon);

    let owner = member_gate_changed_while_the_bus_answers(&daemon, |owner| {
        move_member(owner, &[TaskStatus::Queued, TaskStatus::Running]);
    })
    .await;

    assert!(owner.outbox.is_empty(), "{:?}", owner.outbox);
}

#[tokio::test]
async fn a_member_stopped_while_the_bus_answers_is_not_woken_by_the_triage() {
    let mut state = pair_state();
    record_sleeping_member(&mut state);
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    write_config(&daemon, true, agentbus_binary().to_str().unwrap());
    member_worktree(&daemon);

    let owner = member_gate_changed_while_the_bus_answers(&daemon, |owner| {
        move_member(owner, &[TaskStatus::Stopped]);
    })
    .await;

    assert!(owner.outbox.is_empty(), "{:?}", owner.outbox);
}

// Rule: `[workers] gate_triage = true` in the rules file of the gate's repository hands a failed gate to a worker,
// although the global configuration has the triage off.
#[tokio::test]
async fn the_gate_triage_of_the_rules_file_hands_a_failed_gate_to_a_worker() {
    let mut state = pair_state();
    record_sleeping_member(&mut state);
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    write_config(&daemon, false, agentbus_binary().to_str().unwrap());
    daemon.rules("[workers]\ngate_triage = true\n");
    member_worktree(&daemon);

    let mut owner = member_gate_to(&daemon, failed()).await;

    let text = only_chat(&mut owner);
    assert!(text.contains("a worker reads its log"), "{text}");
}

// Rule: `[workers] gate_triage = true` in the rules file of another repository does not hand the failed gate of
// `example` to a worker: it keeps the global triage off.
#[tokio::test]
async fn the_gate_triage_of_another_repositorys_rules_file_keeps_the_global_triage() {
    let mut state = pair_state();
    record_sleeping_member(&mut state);
    let daemon = Daemon::new(&state, Some(agentbus_binary()));
    write_config(&daemon, false, agentbus_binary().to_str().unwrap());
    daemon.append_config("\n[repos.other]\nbase_branch = \"main\"\ngate = [\"true\"]\n");
    std::fs::create_dir_all(daemon.home.rules_dir()).unwrap();
    std::fs::write(
        daemon.home.rules_dir().join("other.toml"),
        "[workers]\ngate_triage = true\n",
    )
    .unwrap();

    let mut owner = member_gate_to(&daemon, failed()).await;

    let text = only_chat(&mut owner);
    assert!(text.contains("ended after your run did"), "{text}");
    assert!(owner.gate_triages.is_empty());
}
