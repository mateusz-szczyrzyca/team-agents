//! `gate` through the owner: the job it puts on the queue, what it refuses, and, with a daemon and its fake CLI, a run
//! that waits on its gate (not cut by the watchdog) and a gate that is stopped with its task.

use std::path::Path;
use std::process::Command as Process;
use std::time::{Duration, Instant};

use agent_core::protocol::{Client, Command, FailureKind, GateRequest, Reply, Target};
use agent_core::state::{GateOutcome, GateTree, RunEnd, RunState};
use agent_core::status::TaskStatus;
use agent_runtime::run::WatchdogHold;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::super::fixture::{Daemon, PATIENCE, pair_state, reviewed_pair_state};
use super::super::{Message, Owner};
use crate::client::ClientError;
use crate::daemon::gate::{GateJob, GateQueue, QUEUE};
use crate::fixtures::{repo, solo_state, task, team_id};

type Answer = oneshot::Receiver<Result<Reply, agent_core::protocol::Failure>>;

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
    let (queue, waiting) = GateQueue::new();
    (owner.with_gate(queue), waiting)
}

fn refusal(answer: &mut Answer) -> (FailureKind, String) {
    match answer.try_recv().unwrap() {
        Err(failure) => (failure.kind, failure.message),
        Ok(reply) => panic!("a refusal was expected: {reply:?}"),
    }
}

#[tokio::test]
async fn a_gate_is_queued_with_the_gate_command_the_timeout_and_the_worktree_of_the_task_and_its_client_waits() {
    let daemon = Daemon::new(&pair_state(), None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;

    let mut answer = ask(&mut owner, 2).await;

    assert!(
        matches!(answer.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
        "the owner answered a gate that has not run"
    );
    let job = waiting.try_recv().unwrap();
    assert_eq!(job.task, task(2));
    assert_eq!(job.team, team_id(0));
    assert_eq!(job.worktree.as_path(), daemon.home.worktree_dir(&repo(), &task(2)));
    assert_eq!(job.command.program().as_path().to_str(), Some("true"));
    assert_eq!(job.timeout, Duration::from_mins(30), "the default of the repository");
    assert!(
        job.hold.is_none(),
        "a task with no run going has no watchdog to hold off"
    );
    assert!(job.answered_at.is_none());
    assert!(!job.cancel.is_cancelled());
    let told = Reply::Applied {
        tasks: vec![task(2)],
        entry: None,
    };
    job.reply.send(Ok(told.clone())).unwrap();
    assert_eq!(
        answer.await.unwrap().unwrap(),
        told,
        "the client gets what the service answers"
    );
}

#[tokio::test]
async fn the_checks_before_publishing_are_queued_with_the_gate_from_the_rules_file() {
    let daemon = Daemon::new(&solo_state(), None);
    daemon.rules(
        "[repo.stages]\nbefore_pr_published = [{ name = \"spell\", run = [\"sh\", \"tools/spell.sh\"], timeout_minutes = 5 }]\n",
    );
    let (mut owner, mut waiting) = queued_owner(&daemon).await;

    ask(&mut owner, 1).await;

    let job = waiting.try_recv().unwrap();
    assert_eq!(job.checks.len(), 1);
    let check = job.checks.first().expect("the check before publishing");
    assert_eq!(check.name().as_str(), "spell");
    assert_eq!(
        check.run().expect("a command check").program().as_path().to_str(),
        Some("sh")
    );
    assert_eq!(check.timeout().as_duration(), Duration::from_mins(5));
}

#[tokio::test]
async fn the_harness_own_gate_carries_the_checks_before_publishing_from_the_rules_file() {
    let mut state = pair_state();
    record_ended_run(
        &mut state,
        &task(2),
        agent_core::status::RunOutcome::Sleeping,
        TaskStatus::Waiting,
    );
    let daemon = Daemon::new(&state, None);
    daemon.rules(
        "[repo.stages]\nbefore_pr_published = [{ name = \"spell\", run = [\"sh\", \"tools/spell.sh\"], timeout_minutes = 5 }]\n",
    );
    let (mut owner, mut waiting, mut merge) = merge_queued_owner(&daemon).await;

    let _answer = owner.own_gate(&task(2)).unwrap();

    let job = merge.try_recv().unwrap();
    assert_eq!(job.checks.len(), 1);
    let check = job.checks.first().expect("the check before publishing");
    assert_eq!(check.name().as_str(), "spell");
    assert_eq!(
        check.run().expect("a command check").program().as_path().to_str(),
        Some("sh")
    );
    assert_eq!(check.timeout().as_duration(), Duration::from_mins(5));
    assert!(matches!(
        waiting.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn the_timeout_of_the_gate_is_the_one_the_repository_configures() {
    let daemon = Daemon::new(&solo_state(), None);
    let text = std::fs::read_to_string(daemon.home.config_file()).unwrap().replace(
        "gate = [\"true\"]",
        "gate = [\"make\", \"gate\"]\ngate_timeout_minutes = 7",
    );
    std::fs::write(daemon.home.config_file(), text).unwrap();
    let (mut owner, mut waiting) = queued_owner(&daemon).await;

    ask(&mut owner, 1).await;

    let job = waiting.try_recv().unwrap();
    assert_eq!(job.timeout, Duration::from_mins(7));
    assert_eq!(job.command.args().as_slice(), ["gate"]);
}

#[tokio::test]
async fn a_task_with_a_run_going_has_its_watchdog_held_and_its_gate_stopped_with_its_run() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;
    let hold = WatchdogHold::new();
    owner.holds.insert(task(1), hold.clone());
    owner.cancels.insert(task(1), CancellationToken::new());

    ask(&mut owner, 1).await;

    let job = waiting.try_recv().unwrap();
    assert!(
        job.hold.is_some(),
        "the gate holds the watchdog off the run that waits for it"
    );
    assert!(hold.last_held().is_some());
    assert!(!job.cancel.is_cancelled());
    control(
        &mut owner,
        Command::Stop(agent_core::protocol::ControlRequest {
            target: Target::Task(task(1)),
        }),
    )
    .await;
    assert!(job.cancel.is_cancelled(), "stopping the task stops its gate");
    drop(job);
    let released = hold.last_held();
    assert_eq!(hold.last_held(), released, "the hold ends with the job");
}

#[tokio::test]
async fn a_gate_of_a_task_with_no_run_ends_with_the_daemon() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;
    ask(&mut owner, 1).await;
    let job = waiting.try_recv().unwrap();

    owner.shutdown.cancel();

    assert!(job.cancel.is_cancelled());
}

#[tokio::test]
async fn a_gate_of_an_unknown_task_is_not_found_and_nothing_is_queued() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;

    let mut answer = ask(&mut owner, 9).await;

    let (kind, message) = refusal(&mut answer);
    assert_eq!(kind, FailureKind::NotFound);
    assert!(message.contains(&task(9).to_string()), "{message}");
    assert!(
        matches!(waiting.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)),
        "a job was queued"
    );
}

#[tokio::test]
async fn a_gate_of_a_repository_the_configuration_no_longer_has_is_refused() {
    let daemon = Daemon::new(&solo_state(), None);
    let text = std::fs::read_to_string(daemon.home.config_file())
        .unwrap()
        .replace("[repos.team-agents]", "[repos.elsewhere]");
    std::fs::write(daemon.home.config_file(), text).unwrap();
    let (mut owner, mut waiting) = queued_owner(&daemon).await;

    let mut answer = ask(&mut owner, 1).await;

    let (kind, message) = refusal(&mut answer);
    assert_eq!(kind, FailureKind::Refused);
    assert!(message.contains("gate") && message.contains("team-agents"), "{message}");
    assert!(
        matches!(waiting.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)),
        "a job was queued"
    );
}

#[tokio::test]
async fn a_gate_asked_while_the_queue_is_full_is_refused_and_the_ones_waiting_stay() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;
    let mut accepted = Vec::new();
    for _ in 0..QUEUE {
        accepted.push(ask(&mut owner, 1).await);
    }

    let mut one_too_many = ask(&mut owner, 1).await;

    let (kind, message) = refusal(&mut one_too_many);
    assert_eq!(kind, FailureKind::Refused);
    assert!(message.contains("queue is full"), "{message}");
    for answer in &mut accepted {
        assert!(matches!(answer.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
    }
    let mut jobs = 0;
    while waiting.try_recv().is_ok() {
        jobs += 1;
    }
    assert_eq!(jobs, QUEUE);
}

#[tokio::test]
async fn an_owner_without_a_gate_service_refuses_every_gate() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let mut answer = ask(&mut owner, 1).await;

    let (kind, message) = refusal(&mut answer);
    assert_eq!(kind, FailureKind::Internal);
    assert!(message.contains("gate"), "{message}");
}

// ---- with a daemon, its gate service and its fake CLI ----------------------------------------------------------

/// Runs git in `dir` for the setup of a test, apart from the configuration of the machine.
fn git(dir: &Path, args: &[&str]) {
    let output = Process::new("git")
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fixture Author")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
        .env("GIT_COMMITTER_NAME", "Fixture Author")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A daemon whose task 1 runs the fake CLI `scenario` in a git worktree (the files of the fake CLI are ignored, so the
/// tree is clean) and whose repository's gate is `sh -c script`.
fn gated(scenario: &str, script: &str) -> Daemon {
    assert!(!script.contains('\''), "the script is a TOML literal string");
    let daemon = Daemon::new(&solo_state(), None);
    let tree = daemon.scenario(1, scenario);
    git(&tree, &["checkout", "-B", "main"]);
    let common = std::process::Command::new("git")
        .current_dir(&tree)
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .output()
        .unwrap();
    assert!(common.status.success(), "{}", String::from_utf8_lossy(&common.stderr));
    std::fs::write(
        std::path::PathBuf::from(String::from_utf8(common.stdout).unwrap().trim()).join("info/exclude"),
        ".fake-*\n",
    )
    .unwrap();
    std::fs::write(tree.join("README.md"), "Hello\n").unwrap();
    git(&tree, &["add", "README.md"]);
    git(&tree, &["commit", "-q", "-m", "First"]);
    daemon.attach_origin(&tree);
    let text = std::fs::read_to_string(daemon.home.config_file())
        .unwrap()
        .replace("gate = [\"true\"]", &format!("gate = [\"sh\", \"-c\", '{script}']"));
    std::fs::write(daemon.home.config_file(), text).unwrap();
    daemon
}

async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_gate_asked_through_the_socket_runs_in_the_worktree_and_answers_with_the_record() {
    let mut daemon = gated("done", "echo gate ran in $PWD");
    daemon.start().await;
    // The item of the solo task is still in flight, so the task waits when its run ends.
    daemon.status_is(1, TaskStatus::Waiting).await;
    let mut events = daemon.subscribe().await;

    let reply = daemon.ask(Command::Gate(GateRequest { task: task(1) })).await.unwrap();

    let Reply::GateRecorded { record } = reply else {
        panic!("{reply:?}");
    };
    assert_eq!(record.tree, GateTree::Clean);
    assert_eq!(record.result.outcome, GateOutcome::Passed);
    assert!(record.counts_as_pass());
    // The gate runs in its own checkout of the commit it judges, named after its task, never in the live worktree.
    let printed = std::fs::read_to_string(record.result.log.as_path()).unwrap();
    let checkout = printed
        .strip_prefix("gate ran in ")
        .and_then(|path| path.strip_suffix('\n'))
        .expect("the gate prints its working directory");
    assert_eq!(
        Path::new(checkout).file_name(),
        Some(std::ffi::OsStr::new(task(1).as_str()))
    );
    assert!(
        Path::new(checkout).starts_with(daemon.home.root().join("verify").join(task(1).as_str())),
        "{printed}"
    );
    assert_ne!(
        Path::new(checkout),
        daemon.home.worktree_dir(&repo(), &task(1)).as_path()
    );
    let finished = events
        .until("the gate's event", |event| match &event.event {
            agent_core::protocol::EventKind::GateFinished { task, outcome, .. } => Some((task.clone(), *outcome)),
            _ => None,
        })
        .await;
    assert_eq!(finished, (task(1), GateOutcome::Passed));
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn a_run_waiting_on_its_gate_is_not_cut_by_the_watchdog_and_is_when_the_gate_is_over() {
    // The watchdog of the daemon's tests cuts a silent run after one second; the gate takes three.
    let mut daemon = gated("hang", "sleep 3");
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Running).await;
    let worktree = daemon.home.worktree_dir(&repo(), &task(1));
    eventually("the silent run to start", || worktree.join(".fake-child").is_file()).await;
    let mut connection = daemon.connect().await;
    let waiting = tokio::spawn(async move {
        connection
            .request(Client::Cli, Command::Gate(GateRequest { task: task(1) }))
            .await
    });

    tokio::time::sleep(Duration::from_millis(2200)).await;
    let while_waiting = daemon.state();
    let reply = waiting.await.unwrap().unwrap();
    let released = Instant::now();

    let run = &while_waiting.find_task(&task(1)).unwrap().member.runs().to_vec();
    assert_eq!(run.len(), 1, "a second run means the first was cut: {run:?}");
    assert!(run[0].is_running(), "the run was cut while its gate waited: {run:?}");
    assert!(matches!(reply, Reply::GateRecorded { .. }), "{reply:?}");
    daemon
        .state_where("the run to be cut once the gate is over", |state| {
            state.find_task(&task(1)).is_some_and(|found| {
                found
                    .member
                    .runs()
                    .iter()
                    .any(|run| matches!(run.state(), RunState::Ended { end: RunEnd::Hung, .. }))
            })
        })
        .await;
    assert!(
        released.elapsed() >= Duration::from_millis(800),
        "the run was cut {:?} after its gate, before the silence of the limit",
        released.elapsed()
    );
    daemon.stop().await.unwrap();
}

#[tokio::test]
async fn stopping_a_task_stops_its_gate_which_answers_the_client_and_records_nothing() {
    // The gate's marker lives in a directory of the test, the gate's checkout being disposable.
    let scratch = tempfile::tempdir().unwrap();
    let marker = scratch.path().join("started");
    let mut daemon = gated("hang", &format!("echo $$ > {}; sleep 30", marker.display()));
    daemon.start().await;
    daemon.status_is(1, TaskStatus::Running).await;
    let mut connection = daemon.connect().await;
    let waiting = tokio::spawn(async move {
        connection
            .request(Client::Cli, Command::Gate(GateRequest { task: task(1) }))
            .await
    });
    eventually("the gate to start", || marker.is_file()).await;

    daemon
        .ask(Command::Stop(agent_core::protocol::ControlRequest {
            target: Target::Task(task(1)),
        }))
        .await
        .unwrap();
    let answer = waiting.await.unwrap();

    assert!(
        matches!(&answer, Err(ClientError::Refused(failure)) if failure.kind == FailureKind::Conflict),
        "{answer:?}"
    );
    assert!(!daemon.home.gate_record_file(&task(1)).exists());
    daemon.stop().await.unwrap();
}

/// The owner's answer to a control of the human for the task 1.
async fn control(owner: &mut Owner, command: Command) {
    let (reply, mut answer) = oneshot::channel();
    owner
        .handle(Message::Request {
            authority: agent_core::decide::control::Authority::Legacy,
            client: Client::Cli,
            command,
            reply,
        })
        .await
        .unwrap();
    assert!(matches!(answer.try_recv(), Ok(Ok(Reply::Applied { .. }))));
}

#[tokio::test]
async fn stopping_a_task_with_no_run_stops_its_gate() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;
    ask(&mut owner, 1).await;
    let job = waiting.try_recv().unwrap();
    assert!(!job.cancel.is_cancelled());

    control(
        &mut owner,
        Command::Stop(agent_core::protocol::ControlRequest {
            target: Target::Task(task(1)),
        }),
    )
    .await;

    assert!(job.cancel.is_cancelled(), "the gate of a stopped task runs on");
}

#[tokio::test]
async fn pausing_a_task_with_no_run_stops_its_gate() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;
    ask(&mut owner, 1).await;
    let job = waiting.try_recv().unwrap();

    control(
        &mut owner,
        Command::Pause(agent_core::protocol::ControlRequest {
            target: Target::Task(task(1)),
        }),
    )
    .await;

    assert!(job.cancel.is_cancelled(), "the gate of a paused task runs on");
}

#[tokio::test]
async fn stopping_one_task_leaves_the_gate_of_another_task_with_no_run_going() {
    let daemon = Daemon::new(&pair_state(), None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;
    ask(&mut owner, 1).await;
    ask(&mut owner, 2).await;
    let first = waiting.try_recv().unwrap();
    let second = waiting.try_recv().unwrap();

    control(
        &mut owner,
        Command::Stop(agent_core::protocol::ControlRequest {
            target: Target::Task(task(2)),
        }),
    )
    .await;

    assert!(!first.cancel.is_cancelled());
    assert!(second.cancel.is_cancelled());
}

#[tokio::test]
async fn stopping_a_task_whose_run_ended_while_its_gate_waited_stops_the_gate() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;
    owner.holds.insert(task(1), WatchdogHold::new());
    owner.cancels.insert(task(1), CancellationToken::new());
    ask(&mut owner, 1).await;
    let job = waiting.try_recv().unwrap();

    // The end of a run drops what it had: the token that stopped it, and its hold.
    owner.cancels.remove(&task(1));
    owner.holds.remove(&task(1));
    control(
        &mut owner,
        Command::Stop(agent_core::protocol::ControlRequest {
            target: Target::Task(task(1)),
        }),
    )
    .await;

    assert!(job.cancel.is_cancelled(), "the gate outlived the run that asked for it");
}

#[tokio::test]
async fn pausing_a_task_whose_run_ended_while_its_gate_waited_stops_the_gate() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;
    owner.cancels.insert(task(1), CancellationToken::new());
    ask(&mut owner, 1).await;
    let job = waiting.try_recv().unwrap();

    owner.cancels.remove(&task(1));
    control(
        &mut owner,
        Command::Pause(agent_core::protocol::ControlRequest {
            target: Target::Task(task(1)),
        }),
    )
    .await;

    assert!(job.cancel.is_cancelled(), "the gate outlived the run that asked for it");
}

#[tokio::test]
async fn a_gate_job_carries_the_newest_answered_question_timestamp() {
    use agent_core::config::AbsolutePath;
    use std::str::FromStr;

    let mut state = solo_state();
    let answer_time = crate::fixtures::at(1234);
    let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
    let questions_file = AbsolutePath::from_str("/tmp/questions-1.md").unwrap();
    member
        .ask_question(agent_core::state::Question::new(
            std::num::NonZeroU32::new(1).unwrap(),
            questions_file,
            answer_time,
        ))
        .unwrap();
    member
        .answer_question(
            std::num::NonZeroU32::new(1).unwrap(),
            answer_time,
            agent_core::state::AnsweredVia::Command,
            None,
        )
        .unwrap();
    let daemon = Daemon::new(&state, None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;

    ask(&mut owner, 1).await;

    let job = waiting.try_recv().unwrap();
    assert_eq!(job.answered_at, Some(answer_time));
}

/// Records one ended run on `task_id` in `state` with `outcome` and leaves the task in `status`.
fn record_ended_run(
    state: &mut agent_core::state::State,
    task_id: &agent_core::ids::TaskId,
    outcome: agent_core::status::RunOutcome,
    status: TaskStatus,
) {
    let mut team = state.team_mut(&team_id(0)).unwrap();
    team.begin_run(
        task_id,
        agent_core::state::NewRun {
            id: crate::fixtures::run(1),
            at: crate::fixtures::at(10),
            session: None,
            rounds: Vec::new(),
        },
    )
    .unwrap();
    let (_, mut member) = team.find_mut(task_id).unwrap();
    member.transition(TaskStatus::Running).unwrap();
    member
        .end_run(crate::fixtures::at(20), RunEnd::Reported { outcome })
        .unwrap();
    member.transition(status).unwrap();
}

/// Builds a `GateRecord` with `outcome` and `log` at a fixed commit.
fn gate_record(outcome: GateOutcome, log: &str) -> agent_core::state::GateRecord {
    use std::str::FromStr;

    agent_core::state::GateRecord {
        tree: GateTree::Clean,
        result: agent_core::state::GateResult {
            head: "1111111111111111111111111111111111111111".parse().unwrap(),
            finished_at: crate::fixtures::at(30),
            outcome,
            log: agent_core::config::AbsolutePath::from_str(log).unwrap(),
            check: None,
        },
    }
}

#[tokio::test]
async fn a_failed_gate_that_ends_after_its_member_slept_wakes_the_member_with_the_result() {
    let mut state = pair_state();
    record_ended_run(
        &mut state,
        &task(2),
        agent_core::status::RunOutcome::Sleeping,
        TaskStatus::Waiting,
    );
    let daemon = Daemon::new(&state, None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;

    let _answer = ask(&mut owner, 2).await;
    let job = waiting.try_recv().unwrap();
    let log_path = "/tmp/task-2/gate-1.log";
    let record = gate_record(
        GateOutcome::Failed {
            exit_code: std::num::NonZeroI32::new(1).unwrap(),
        },
        log_path,
    );
    job.reply.send(Ok(Reply::GateRecorded { record })).unwrap();
    let joined = owner.gate_answers.join_next_with_id().await.unwrap();
    owner.gate_answer_done(joined).unwrap();

    assert_eq!(owner.outbox.len(), 1, "{:?}", owner.outbox);
    let outbound = owner.outbox.pop_front().unwrap();
    assert_eq!(outbound.team, team_id(0));
    match outbound.job {
        crate::daemon::team::BusJob::Chat { to, text } => {
            assert_eq!(to.as_str(), "claude-2");
            assert!(text.contains("ended after your run did"), "{text}");
            assert!(text.contains("failed"), "{text}");
            assert!(text.contains(log_path), "{text}");
        }
        other => panic!("expected BusJob::Chat, got {other:?}"),
    }
}

#[tokio::test]
async fn a_passed_gate_that_ends_after_its_member_slept_wakes_it_to_report_done() {
    let mut state = pair_state();
    record_ended_run(
        &mut state,
        &task(2),
        agent_core::status::RunOutcome::Sleeping,
        TaskStatus::Waiting,
    );
    let daemon = Daemon::new(&state, None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;

    let _answer = ask(&mut owner, 2).await;
    let job = waiting.try_recv().unwrap();
    let record = gate_record(GateOutcome::Passed, "/tmp/task-2/gate-1.log");
    job.reply.send(Ok(Reply::GateRecorded { record })).unwrap();
    let joined = owner.gate_answers.join_next_with_id().await.unwrap();
    owner.gate_answer_done(joined).unwrap();

    assert_eq!(owner.outbox.len(), 1, "{:?}", owner.outbox);
    let outbound = owner.outbox.pop_front().unwrap();
    assert_eq!(outbound.team, team_id(0));
    match outbound.job {
        crate::daemon::team::BusJob::Chat { to, text } => {
            assert_eq!(to.as_str(), "claude-2");
            assert!(text.contains("passed"), "{text}");
        }
        other => panic!("expected BusJob::Chat, got {other:?}"),
    }
}

#[tokio::test]
async fn a_passed_gate_of_a_member_whose_run_ended_done_wakes_nobody() {
    let mut state = pair_state();
    record_ended_run(
        &mut state,
        &task(2),
        agent_core::status::RunOutcome::Done,
        TaskStatus::Waiting,
    );
    let daemon = Daemon::new(&state, None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;

    let _answer = ask(&mut owner, 2).await;
    let job = waiting.try_recv().unwrap();
    let record = gate_record(GateOutcome::Passed, "/tmp/task-2/gate-1.log");
    job.reply.send(Ok(Reply::GateRecorded { record })).unwrap();
    let joined = owner.gate_answers.join_next_with_id().await.unwrap();
    owner.gate_answer_done(joined).unwrap();

    assert!(owner.outbox.is_empty(), "{:?}", owner.outbox);
}

#[tokio::test]
async fn a_gate_of_a_reviewer_wakes_nobody() {
    let mut state = super::super::fixture::reviewed_pair_state();
    record_ended_run(
        &mut state,
        &task(3),
        agent_core::status::RunOutcome::Sleeping,
        TaskStatus::Waiting,
    );
    let daemon = Daemon::new(&state, None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;

    let _answer = ask(&mut owner, 3).await;
    let job = waiting.try_recv().unwrap();
    let record = gate_record(
        GateOutcome::Failed {
            exit_code: std::num::NonZeroI32::new(1).unwrap(),
        },
        "/tmp/task-3/gate-1.log",
    );
    job.reply.send(Ok(Reply::GateRecorded { record })).unwrap();
    let joined = owner.gate_answers.join_next_with_id().await.unwrap();
    owner.gate_answer_done(joined).unwrap();

    assert!(owner.outbox.is_empty(), "{:?}", owner.outbox);
}

#[tokio::test]
async fn a_failed_gate_of_a_member_with_a_live_run_wakes_nobody() {
    let mut state = pair_state();
    record_ended_run(
        &mut state,
        &task(2),
        agent_core::status::RunOutcome::Sleeping,
        TaskStatus::Waiting,
    );
    let daemon = Daemon::new(&state, None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;
    owner.cancels.insert(task(2), CancellationToken::new());

    let _answer = ask(&mut owner, 2).await;
    let job = waiting.try_recv().unwrap();
    let record = gate_record(
        GateOutcome::Failed {
            exit_code: std::num::NonZeroI32::new(1).unwrap(),
        },
        "/tmp/task-2/gate-1.log",
    );
    job.reply.send(Ok(Reply::GateRecorded { record })).unwrap();
    let joined = owner.gate_answers.join_next_with_id().await.unwrap();
    owner.gate_answer_done(joined).unwrap();

    assert!(owner.outbox.is_empty(), "{:?}", owner.outbox);
}

#[tokio::test]
async fn a_failed_gate_of_a_member_with_an_open_question_wakes_nobody() {
    use std::str::FromStr as _;

    let mut state = pair_state();
    record_ended_run(
        &mut state,
        &task(2),
        agent_core::status::RunOutcome::Sleeping,
        TaskStatus::Waiting,
    );
    let (_, mut member) = state.find_task_mut(&task(2)).unwrap();
    member
        .ask_question(agent_core::state::Question::new(
            std::num::NonZeroU32::new(1).unwrap(),
            agent_core::config::AbsolutePath::from_str("/tmp/task-2/questions-1.md").unwrap(),
            crate::fixtures::at(100),
        ))
        .unwrap();
    let daemon = Daemon::new(&state, None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;

    let _answer = ask(&mut owner, 2).await;
    let job = waiting.try_recv().unwrap();
    let record = gate_record(
        GateOutcome::Failed {
            exit_code: std::num::NonZeroI32::new(1).unwrap(),
        },
        "/tmp/task-2/gate-1.log",
    );
    job.reply.send(Ok(Reply::GateRecorded { record })).unwrap();
    let joined = owner.gate_answers.join_next_with_id().await.unwrap();
    owner.gate_answer_done(joined).unwrap();

    assert!(owner.outbox.is_empty(), "{:?}", owner.outbox);
}

#[tokio::test]
async fn a_failed_gate_of_a_stopped_or_paused_member_wakes_nobody() {
    for status in [TaskStatus::Stopped, TaskStatus::Paused] {
        let mut state = pair_state();
        record_ended_run(&mut state, &task(2), agent_core::status::RunOutcome::Sleeping, status);
        let daemon = Daemon::new(&state, None);
        let (mut owner, mut waiting) = queued_owner(&daemon).await;

        let _answer = ask(&mut owner, 2).await;
        let job = waiting.try_recv().unwrap();
        let record = gate_record(
            GateOutcome::Failed {
                exit_code: std::num::NonZeroI32::new(1).unwrap(),
            },
            "/tmp/task-2/gate-1.log",
        );
        job.reply.send(Ok(Reply::GateRecorded { record })).unwrap();
        let joined = owner.gate_answers.join_next_with_id().await.unwrap();
        owner.gate_answer_done(joined).unwrap();

        assert!(owner.outbox.is_empty(), "status {status:?}: {:?}", owner.outbox);
    }
}

#[tokio::test]
async fn a_failed_gate_that_ends_after_its_coordinator_slept_wakes_the_coordinator() {
    let mut state = pair_state();
    record_ended_run(
        &mut state,
        &task(1),
        agent_core::status::RunOutcome::Sleeping,
        TaskStatus::Waiting,
    );
    let daemon = Daemon::new(&state, None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;

    let _answer = ask(&mut owner, 1).await;
    let job = waiting.try_recv().unwrap();
    let log_path = "/tmp/task-1/gate-1.log";
    let record = gate_record(
        GateOutcome::Failed {
            exit_code: std::num::NonZeroI32::new(1).unwrap(),
        },
        log_path,
    );
    job.reply.send(Ok(Reply::GateRecorded { record })).unwrap();
    let joined = owner.gate_answers.join_next_with_id().await.unwrap();
    owner.gate_answer_done(joined).unwrap();

    assert_eq!(owner.outbox.len(), 1, "{:?}", owner.outbox);
    let outbound = owner.outbox.pop_front().unwrap();
    assert_eq!(outbound.team, team_id(0));
    match outbound.job {
        crate::daemon::team::BusJob::Chat { to, text } => {
            assert_eq!(to.as_str(), "claude-1");
            assert!(text.contains("ended after your run did"), "{text}");
            assert!(text.contains("failed"), "{text}");
            assert!(text.contains(log_path), "{text}");
        }
        other => panic!("expected BusJob::Chat, got {other:?}"),
    }
}

#[tokio::test]
async fn a_failed_gate_of_an_investigator_wakes_nobody() {
    let mut state = pair_state();
    state
        .add_reviewer(
            &team_id(0),
            crate::fixtures::member(3, crate::fixtures::investigator("inv-1"))
                .with_role(agent_core::kinds::Role::Investigator),
        )
        .unwrap();
    record_ended_run(
        &mut state,
        &task(3),
        agent_core::status::RunOutcome::Sleeping,
        TaskStatus::Waiting,
    );
    let daemon = Daemon::new(&state, None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;

    let _answer = ask(&mut owner, 3).await;
    let job = waiting.try_recv().unwrap();
    let record = gate_record(
        GateOutcome::Failed {
            exit_code: std::num::NonZeroI32::new(1).unwrap(),
        },
        "/tmp/task-3/gate-1.log",
    );
    job.reply.send(Ok(Reply::GateRecorded { record })).unwrap();
    let joined = owner.gate_answers.join_next_with_id().await.unwrap();
    owner.gate_answer_done(joined).unwrap();

    assert!(owner.outbox.is_empty(), "{:?}", owner.outbox);
}

#[tokio::test]
async fn a_harness_own_gate_that_fails_wakes_nobody() {
    let mut state = pair_state();
    record_ended_run(
        &mut state,
        &task(2),
        agent_core::status::RunOutcome::Sleeping,
        TaskStatus::Waiting,
    );
    let daemon = Daemon::new(&state, None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;

    let _answer = owner.own_gate(&task(2)).unwrap();
    let job = waiting.try_recv().unwrap();
    let record = gate_record(
        GateOutcome::Failed {
            exit_code: std::num::NonZeroI32::new(1).unwrap(),
        },
        "/tmp/task-2/gate-1.log",
    );
    job.reply.send(Ok(Reply::GateRecorded { record })).unwrap();
    let joined = owner.gate_answers.join_next_with_id().await.unwrap();
    owner.gate_answer_done(joined).unwrap();

    assert!(owner.outbox.is_empty(), "{:?}", owner.outbox);
}

#[tokio::test]
async fn a_gate_job_carries_the_role_of_its_task_for_a_member_a_reviewer_and_an_investigator() {
    let mut state = reviewed_pair_state();
    state
        .add_reviewer(
            &team_id(0),
            crate::fixtures::member(4, crate::fixtures::investigator("inv-2"))
                .with_role(agent_core::kinds::Role::Investigator),
        )
        .unwrap();
    for n in [2, 3, 4] {
        record_ended_run(
            &mut state,
            &task(n),
            agent_core::status::RunOutcome::Sleeping,
            TaskStatus::Waiting,
        );
    }
    let daemon = Daemon::new(&state, None);
    let (mut owner, mut waiting) = queued_owner(&daemon).await;

    for (n, role) in [
        (2, agent_core::kinds::Role::Member),
        (3, agent_core::kinds::Role::Reviewer),
        (4, agent_core::kinds::Role::Investigator),
    ] {
        let _answer = ask(&mut owner, n).await;
        let job = waiting.try_recv().unwrap();
        assert_eq!(job.role, role, "the gate of task {n}");
    }
}

/// An owner of the home of `daemon` whose queue has a merge lane: the owner's, the queue's and the merge lane's ends.
async fn merge_queued_owner(
    daemon: &Daemon,
) -> (
    Owner,
    tokio::sync::mpsc::Receiver<GateJob>,
    tokio::sync::mpsc::Receiver<GateJob>,
) {
    let (owner, _sinks) = daemon.bare_owner().await;
    let (queue, waiting) = GateQueue::new();
    let (queue, merge) = queue.with_merge_lane();
    (owner.with_gate(queue), waiting, merge)
}

#[tokio::test]
async fn the_harness_own_gate_is_queued_on_the_merge_lane() {
    let mut state = pair_state();
    record_ended_run(
        &mut state,
        &task(2),
        agent_core::status::RunOutcome::Sleeping,
        TaskStatus::Waiting,
    );
    let daemon = Daemon::new(&state, None);
    let (mut owner, mut waiting, mut merge) = merge_queued_owner(&daemon).await;

    let _answer = owner.own_gate(&task(2)).unwrap();

    let job = merge.try_recv().unwrap();
    assert_eq!(job.task, task(2));
    assert!(matches!(
        waiting.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
}
