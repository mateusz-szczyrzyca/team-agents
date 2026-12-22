//! `[repo.stages] before_task_starts` checks run before a team is created: a passing check starts the team on the base
//! tip, a failed or timed-out one refuses `agent run` and leaves nothing behind.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use agent_core::config::StageName;
use agent_core::protocol::Failure;
use agent_core::protocol::{Client, Command, FailureKind, Reply, RunRequest};
use agent_core::state::StageCheckResult;
use agent_core::state::{StageCheckOutcome, StageCheckRecord};
use tokio::sync::{mpsc, oneshot};

use super::*;
use crate::daemon::gate::QUEUE;
use crate::daemon::gate::{GateQueue, StageJob};
use crate::daemon::owner::Owner;
use crate::daemon::owner::fixture::pair_state;
use crate::daemon::owner::fixture::{Daemon, Sinks};
use crate::daemon::owner::rounds::{AutopilotNotice, NoticeTemplate};
use crate::daemon::owner::teams::{HeldCheck, hold_checks};
use crate::fixtures::{at, task, team_id};
use agent_core::state::{StartHold, StartHoldCheck};

/// Writes `rules/example.toml` of `f` and disables the verification sandbox, which has no `agent` wrapper in unit tests.
fn start_rules(f: &Fixture, rules: &str) {
    let config_path = f.home.config_file();
    let config = std::fs::read_to_string(&config_path).unwrap();
    std::fs::write(
        &config_path,
        format!("{config}\n[verify]\nsandbox = false\ngates_at_once = 2\n"),
    )
    .unwrap();
    std::fs::create_dir_all(f.home.rules_dir()).unwrap();
    std::fs::write(f.home.rules_dir().join("example.toml"), rules).unwrap();
}

/// A rules file with one `before_task_starts` check `name` that runs `script` for each `(name, script)`.
fn before_start_rules(checks: &[(&str, &str)]) -> String {
    let mut text = String::from("[repo.stages]\nbefore_task_starts = [\n");
    for (name, script) in checks {
        let run = serde_json::to_string(script).unwrap();
        writeln!(text, "    {{ name = {name:?}, run = [\"sh\", \"-c\", {run}] }},").unwrap();
    }
    text.push_str("]\n");
    text
}

/// The number of entries of `dir`, zero when it does not exist.
fn entries(dir: &Path) -> usize {
    match std::fs::read_dir(dir) {
        Ok(entries) => entries.count(),
        Err(_) => 0,
    }
}

/// The number of directories in `dir`, zero when it does not exist.
fn directories(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter(|entry| entry.as_ref().unwrap().file_type().unwrap().is_dir())
        .count()
}

/// The teams the bus state holds, zero when there is no bus state.
fn bus_teams(f: &Fixture) -> usize {
    let Ok(text) = std::fs::read_to_string(f.home.root().join("bus/state.json")) else {
        return 0;
    };
    let state: serde_json::Value = serde_json::from_str(&text).unwrap();
    state["teams"].as_object().map_or(0, serde_json::Map::len)
}

/// Waits until `ready` is true, for at most 30 seconds.
async fn eventually(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A bare owner in its own home, with the rules file `rules` for a scratch repository `example` at `repo`.
struct BareStart {
    /// The owner, not running its loop.
    owner: Owner,
    /// Keeps the notifications and events of the owner open.
    _sinks: Sinks,
    /// The home of the owner, kept alive while the owner is.
    _daemon: Daemon,
    /// The temporary directory that holds the scratch checkout.
    _repo_dir: tempfile::TempDir,
    /// The scratch checkout of `example`.
    repo: PathBuf,
}

/// Makes a bare owner with `rules` for `example` and a scratch checkout `repo` with one commit on `main`.
async fn bare_start(rules: &str) -> BareStart {
    let daemon = Daemon::new(&State::new(), None);
    let config = std::fs::read_to_string(daemon.config_file()).unwrap();
    std::fs::write(
        daemon.config_file(),
        format!(
            "{config}\n[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n[investigators.inv-2]\ncli = \"claude\"\n"
        ),
    )
    .unwrap();
    std::fs::create_dir_all(daemon.home.rules_dir()).unwrap();
    std::fs::write(daemon.home.rules_dir().join("example.toml"), rules).unwrap();
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = repo_dir.path().join("example");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "Hello\n").unwrap();
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-q", "-m", "First"]);
    let (owner, sinks) = daemon.bare_owner().await;
    BareStart {
        owner,
        _sinks: sinks,
        _daemon: daemon,
        _repo_dir: repo_dir,
        repo,
    }
}

/// The run request of one solo `claude-1` task in the checkout `checkout` of `example`.
fn request_in(checkout: &Path) -> RunRequest {
    RunRequest {
        allow_unpushed_base: false,
        repo: "example".parse().unwrap(),
        checkout: abs(checkout),
        agents: AgentList::try_from(vec![agent("claude-1")]).unwrap(),
        task_list: TaskListText::new(PLAIN.to_owned()).unwrap(),
        coordinator: None,
        merge: MergeMode::Autopilot,
    }
}

/// A gate queue with a stage lane and its receiver; the receiver of the ordinary gate lane is dropped.
fn stage_queue() -> (GateQueue, mpsc::Receiver<StageJob>) {
    let (queue, _gates) = GateQueue::new();
    queue.with_stage_lane()
}

/// Receives the next stage job the owner queued, for at most five seconds.
async fn next_job(jobs: &mut mpsc::Receiver<StageJob>) -> StageJob {
    tokio::time::timeout(Duration::from_secs(5), jobs.recv())
        .await
        .expect("a stage job was queued")
        .expect("the stage lane is open")
}

#[tokio::test]
async fn a_passing_check_before_the_start_lets_the_team_start_on_the_base_tip() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    let base_tip = git(&f.repo, &["rev-parse", "HEAD"]);
    let evidence = f.home.root().join("start-head");
    let script = format!("git rev-parse HEAD > {evidence:?}");
    start_rules(&f, &before_start_rules(&[("base-tip", &script)]));
    f.start().await;

    let reply = f.run(&["claude-1"], PLAIN, None).await;

    let Reply::Started { tasks, .. } = reply.unwrap() else {
        panic!("a team was expected to start")
    };
    f.stop().await.unwrap();
    assert_eq!(std::fs::read_to_string(&evidence).unwrap().trim(), base_tip);
    let records: Vec<StageCheckRecord> =
        serde_json::from_str(&std::fs::read_to_string(f.home.stages_file(&tasks[0])).unwrap()).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].stage, StageName::BeforeTaskStarts);
    assert_eq!(records[0].check.as_str(), "base-tip");
    assert_eq!(records[0].commit.as_str(), base_tip);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
}

#[tokio::test]
async fn a_base_commit_while_the_start_is_checked_does_not_move_the_started_worktree() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    let checked = git(&f.repo, &["rev-parse", "HEAD"]);
    let started = f.home.root().join("check-started");
    let release = f.home.root().join("check-release");
    let script = format!("touch {started:?}; while [ ! -e {release:?} ]; do sleep 0.05; done");
    start_rules(&f, &before_start_rules(&[("waits", &script)]));
    f.start().await;

    let run = f.run_request(f.request(&["claude-1"], PLAIN, None));
    let drive = async {
        eventually("the start check to begin", || started.exists()).await;
        std::fs::write(f.repo.join("moved.txt"), "moved\n").unwrap();
        git(&f.repo, &["add", "moved.txt"]);
        git(&f.repo, &["commit", "-q", "-m", "Move the base during the check"]);
        std::fs::write(&release, "go").unwrap();
    };
    let (reply, ()) = tokio::join!(run, drive);
    let Reply::Started { tasks, .. } = reply.unwrap() else {
        panic!("the team must start after the check")
    };
    f.stop().await.unwrap();

    assert_eq!(git(&f.worktree(&tasks[0]), &["rev-parse", "HEAD"]), checked);
    assert_ne!(git(&f.repo, &["rev-parse", "main"]), checked);
}

#[tokio::test]
async fn a_failed_check_before_the_start_refuses_the_run_and_leaves_nothing() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    let base_tip = git(&f.repo, &["rev-parse", "HEAD"]);
    let short = base_tip.get(..7).expect("a commit ID has seven ASCII characters");
    let script = "i=1; while [ $i -le 40 ]; do echo line-$i; i=$((i+1)); done; exit 3";
    start_rules(&f, &before_start_rules(&[("broken", script)]));
    f.start().await;

    let result = f.run(&["claude-1"], PLAIN, None).await;
    f.stop().await.unwrap();

    let Err(ClientError::Refused(failure)) = result else {
        panic!("a refusal was expected: {result:?}")
    };
    assert_eq!(failure.kind, FailureKind::Refused);
    let prefix = format!("check broken of before_task_starts failed on {short} (exit 3): ");
    assert!(failure.message.starts_with(&prefix), "{}", failure.message);
    assert!(failure.message.contains("line-40"), "{}", failure.message);
    assert!(!failure.message.contains("line-10"), "{}", failure.message);
    assert_nothing_started(&f);
    assert_eq!(entries(&f.home.tasks_dir()), 0);
    assert_eq!(directories(&f.home.root().join("records")), 0);
    assert_eq!(bus_teams(&f), 0);
}

#[tokio::test]
async fn a_check_past_its_timeout_refuses_the_run_as_timed_out() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    let base_tip = git(&f.repo, &["rev-parse", "HEAD"]);
    let short = base_tip.get(..7).expect("a commit ID has seven ASCII characters");
    let script = "echo before-timeout; sleep 120";
    let run = serde_json::to_string(script).unwrap();
    start_rules(
        &f,
        &format!(
            "[repo.stages]\nbefore_task_starts = [{{ name = \"slow\", run = [\"sh\", \"-c\", {run}], timeout_minutes = 1 }}]\n"
        ),
    );
    f.start().await;

    let reply = tokio::time::timeout(Duration::from_secs(90), async {
        let mut connection = f.connect().await;
        connection
            .request_until_answered(Client::Cli, Command::Run(f.request(&["claude-1"], PLAIN, None)))
            .await
    })
    .await
    .expect("the timed-out check must refuse the run");
    f.stop().await.unwrap();

    let Err(ClientError::Refused(failure)) = reply else {
        panic!("a refusal was expected: {reply:?}")
    };
    assert_eq!(failure.kind, FailureKind::Refused);
    let prefix = format!("check slow of before_task_starts timed_out on {short}: ");
    assert!(failure.message.starts_with(&prefix), "{}", failure.message);
    assert_nothing_started(&f);
    assert_eq!(entries(&f.home.tasks_dir()), 0);
    assert_eq!(directories(&f.home.root().join("records")), 0);
}

#[tokio::test]
async fn the_owner_answers_other_requests_while_a_start_is_checked() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    let started = f.home.root().join("check-started");
    let release = f.home.root().join("check-release");
    let script = format!("touch {started:?}; while [ ! -e {release:?} ]; do sleep 0.05; done");
    start_rules(&f, &before_start_rules(&[("waits", &script)]));
    f.start().await;

    let run = f.run_request(f.request(&["claude-1"], PLAIN, None));
    let drive = async {
        eventually("the start check to begin", || started.exists()).await;
        f.answered().await;
        std::fs::write(&release, "go").unwrap();
    };
    let (reply, ()) = tokio::join!(run, drive);
    let Reply::Started { .. } = reply.unwrap() else {
        panic!("the team must start after the check")
    };
    f.stop().await.unwrap();
}

#[tokio::test]
async fn two_runs_checked_at_once_get_different_ids() {
    let bare = bare_start(&before_start_rules(&[("gate", "true")])).await;
    let (queue, _jobs) = stage_queue();
    let mut owner = bare.owner.with_gate(queue);
    let request = request_in(&bare.repo);

    // Both runs draw from the same seed: without the pending IDs in `taken`, the second would draw the first's IDs.
    owner.parts.rng = StdRng::seed_from_u64(1);
    let (first_reply, _first_answer) = oneshot::channel();
    owner.run_request(request.clone(), first_reply).await.unwrap();
    owner.parts.rng = StdRng::seed_from_u64(1);
    let (second_reply, _second_answer) = oneshot::channel();
    owner.run_request(request, second_reply).await.unwrap();

    let pending = &owner.shift_tracking.start_checks.pending;
    assert_eq!(pending.len(), 2);
    let mut teams = BTreeSet::new();
    let mut tasks = BTreeSet::new();
    let mut rounds = BTreeSet::new();
    for run in pending.values() {
        assert!(teams.insert(run.formed.team.id().clone()));
        for (_, member) in run.formed.team.crew().roster() {
            assert!(tasks.insert(member.task().clone()));
        }
        for round in run.formed.team.rounds() {
            assert!(rounds.insert(round.id().clone()));
        }
    }
    assert_eq!((teams.len(), tasks.len(), rounds.len()), (2, 2, 2));
}

#[tokio::test]
async fn a_full_stage_queue_refuses_the_run_and_leaves_nothing() {
    let bare = bare_start(&before_start_rules(&[("gate", "true")])).await;
    let (queue, _jobs) = stage_queue();
    let mut owner = bare.owner.with_gate(queue);
    let request = request_in(&bare.repo);
    for _ in 0..QUEUE {
        let (reply, _answer) = oneshot::channel();
        owner.run_request(request.clone(), reply).await.unwrap();
    }
    assert_eq!(owner.shift_tracking.start_checks.pending.len(), QUEUE);

    let (reply, answer) = oneshot::channel();
    owner.run_request(request, reply).await.unwrap();
    let failure = answer.await.unwrap().expect_err("a full stage queue refuses");
    assert_eq!(failure.kind, FailureKind::Refused);
    assert!(failure.message.contains("stage queue is full"), "{}", failure.message);
    assert_eq!(owner.shift_tracking.start_checks.pending.len(), QUEUE);
    assert_eq!(owner.parts.state.teams(), []);
    assert_eq!(git(&bare.repo, &["branch", "--list"]), "* main");
    assert_eq!(
        git(&bare.repo, &["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        1
    );
}

#[tokio::test]
async fn a_stopped_unavailable_or_absent_stage_service_refuses_the_run() {
    // Stopped: the stage lane has no receiver.
    let bare = bare_start(&before_start_rules(&[("gate", "true")])).await;
    let (queue, jobs) = stage_queue();
    drop(jobs);
    let mut owner = bare.owner.with_gate(queue);
    let (reply, answer) = oneshot::channel();
    owner.run_request(request_in(&bare.repo), reply).await.unwrap();
    let failure = answer.await.unwrap().expect_err("a stopped stage lane refuses");
    assert_eq!(failure.kind, FailureKind::Internal);
    assert_eq!(failure.message, "the daemon is shutting down");
    assert!(owner.shift_tracking.start_checks.pending.is_empty());

    // Unavailable: the queue has no stage lane.
    let bare = bare_start(&before_start_rules(&[("gate", "true")])).await;
    let (queue, _gates) = GateQueue::new();
    let mut owner = bare.owner.with_gate(queue);
    let (reply, answer) = oneshot::channel();
    owner.run_request(request_in(&bare.repo), reply).await.unwrap();
    let failure = answer.await.unwrap().expect_err("an unavailable stage lane refuses");
    assert_eq!(failure.kind, FailureKind::Internal);
    assert!(
        failure.message.contains("without a gate service"),
        "{}",
        failure.message
    );
    assert!(owner.shift_tracking.start_checks.pending.is_empty());

    // No gate service at all.
    let bare = bare_start(&before_start_rules(&[("gate", "true")])).await;
    let request = request_in(&bare.repo);
    let mut owner = bare.owner;
    let (reply, answer) = oneshot::channel();
    owner.run_request(request, reply).await.unwrap();
    let failure = answer
        .await
        .unwrap()
        .expect_err("a daemon without a gate service refuses");
    assert_eq!(failure.kind, FailureKind::Internal);
    assert!(
        failure.message.contains("without a gate service"),
        "{}",
        failure.message
    );
    assert!(owner.shift_tracking.start_checks.pending.is_empty());
}

#[tokio::test]
async fn a_stage_job_failure_refuses_the_run_and_removes_the_start_directories() {
    let bare = bare_start(&before_start_rules(&[("gate", "true")])).await;
    let (queue, mut jobs) = stage_queue();
    let mut owner = bare.owner.with_gate(queue);
    let (reply, answer) = oneshot::channel();
    owner.run_request(request_in(&bare.repo), reply).await.unwrap();
    let job = next_job(&mut jobs).await;
    let task = job.task.clone();
    let home = owner.parts.store.home().clone();
    let records = home.records_dir(&task);
    let tasks = home.task_dir(&task);
    std::fs::create_dir_all(&records).unwrap();
    std::fs::create_dir_all(&tasks).unwrap();

    let failure = Failure {
        kind: FailureKind::Internal,
        message: "the check service failed".to_owned(),
    };
    job.reply.send(Err(failure)).unwrap();
    let joined = owner
        .shift_tracking
        .start_checks
        .answers
        .join_next_with_id()
        .await
        .unwrap();
    owner.start_check_done(joined).await.unwrap();

    let failure = answer.await.unwrap().expect_err("the job failure refuses");
    assert_eq!(failure.kind, FailureKind::Internal);
    assert_eq!(failure.message, "the check service failed");
    assert!(owner.shift_tracking.start_checks.pending.is_empty());
    assert!(!records.exists());
    assert!(!tasks.exists());
    assert_eq!(owner.parts.state.teams(), []);
}

#[tokio::test]
async fn a_failed_team_start_after_the_checks_passed_removes_the_start_directories() {
    let bare = bare_start(&before_start_rules(&[("gate", "true")])).await;
    let (queue, mut jobs) = stage_queue();
    let mut owner = bare.owner.with_gate(queue);
    let (reply, answer) = oneshot::channel();
    owner.run_request(request_in(&bare.repo), reply).await.unwrap();
    let job = next_job(&mut jobs).await;
    let task = job.task.clone();
    let home = owner.parts.store.home().clone();
    let records = home.records_dir(&task);
    let tasks = home.task_dir(&task);
    let worktree = home.worktree_dir(&"example".parse().unwrap(), &task);
    std::fs::create_dir_all(&records).unwrap();
    std::fs::create_dir_all(&tasks).unwrap();
    // A file at the worktree path makes the worktree of the team fail after the checks passed.
    std::fs::create_dir_all(worktree.parent().expect("the worktree has a parent")).unwrap();
    std::fs::write(&worktree, "occupied").unwrap();

    let check = job.checks.first().expect("the job has a check");
    let record = StageCheckRecord::new(
        StageName::BeforeTaskStarts,
        check.name.clone(),
        job.commit.clone(),
        StageCheckResult::Passed,
        abs(&tasks.join("stage-1.log")),
        Timestamp::now(&owner.parts.clock).unwrap(),
    );
    job.reply.send(Ok(vec![record])).unwrap();
    let joined = owner
        .shift_tracking
        .start_checks
        .answers
        .join_next_with_id()
        .await
        .unwrap();
    owner.start_check_done(joined).await.unwrap();

    let failure = answer.await.unwrap().expect_err("the failed start refuses");
    assert_eq!(failure.kind, FailureKind::Internal);
    assert!(
        failure.message.contains("cannot make the worktree"),
        "{}",
        failure.message
    );
    assert!(owner.shift_tracking.start_checks.pending.is_empty());
    assert!(!records.exists());
    assert!(!tasks.exists());
    assert_eq!(owner.parts.state.teams(), []);
}

#[tokio::test]
async fn a_daemon_stopped_while_a_start_is_checked_loses_the_pending_run() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    let started = f.home.root().join("check-started");
    let release = f.home.root().join("check-release");
    let script = format!("touch {started:?}; while [ ! -e {release:?} ]; do sleep 0.05; done");
    start_rules(&f, &before_start_rules(&[("waits", &script)]));
    f.start().await;

    let mut connection = f.connect().await;
    let request = f.request(&["claude-1"], PLAIN, None);
    let run = async move {
        connection
            .request_until_answered(Client::Cli, Command::Run(request))
            .await
    };
    let drive = async {
        eventually("the start check to begin", || started.exists()).await;
        f.stop().await.unwrap();
    };
    let (result, ()) = tokio::join!(run, drive);
    assert!(matches!(result, Err(ClientError::Closed)), "{result:?}");
    assert_eq!(f.state().teams().len(), 0);
    assert_nothing_started(&f);
}

#[tokio::test]
async fn without_checks_before_the_start_the_run_is_as_before() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    f.start().await;

    let reply = f.run(&["claude-1"], PLAIN, None).await;
    let Reply::Started { tasks, .. } = reply.unwrap() else {
        panic!("a team was expected to start")
    };
    f.stop().await.unwrap();

    assert_eq!(f.state().teams().len(), 1);
    assert!(!f.home.stages_file(&tasks[0]).exists());
    assert!(!f.home.task_dir(&tasks[0]).join("stage-1.log").exists());
}

/// A rules file with `retry_minutes = 1` and one `before_task_starts` check per `(name, script, wait)`.
fn waiting_rules(checks: &[(&str, &str, bool)]) -> String {
    let mut text = String::from("[repo.stages]\nretry_minutes = 1\nbefore_task_starts = [\n");
    for (name, script, wait) in checks {
        let run = serde_json::to_string(script).unwrap();
        writeln!(
            text,
            "    {{ name = {name:?}, run = [\"sh\", \"-c\", {run}], wait = {wait} }},"
        )
        .unwrap();
    }
    text.push_str("]\n");
    text
}

/// The `StartWaits` notifications written so far.
fn start_wait_notices(f: &Fixture) -> Vec<String> {
    f.notifications()
        .into_iter()
        .filter(|text| text.contains("waits for check"))
        .collect()
}

#[tokio::test]
async fn a_waiting_check_creates_the_team_and_holds_its_tasks() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    let base_tip = git(&f.repo, &["rev-parse", "HEAD"]);
    start_rules(&f, &waiting_rules(&[("waits", "echo failed; exit 1", true)]));
    f.start().await;

    let reply = f.run(&["claude-1"], PLAIN, None).await;
    let Reply::Started { team, tasks, .. } = reply.unwrap() else {
        panic!("a held team is started")
    };
    eventually("the start-wait notification", || !start_wait_notices(&f).is_empty()).await;
    for _ in 0..3 {
        f.answered().await;
    }
    let state = f.state();
    let hold = state
        .team(&team)
        .and_then(agent_core::state::Team::start_hold)
        .expect("the team is held");
    assert_eq!(hold.checks.len(), 1);
    assert_eq!(hold.checks[0].name.as_str(), "waits");
    assert_eq!(hold.checks[0].outcome, StageCheckOutcome::Failed);
    assert_eq!(hold.commit.as_str(), base_tip);
    assert!(hold.next_try > hold.since);
    for task in &tasks {
        assert_eq!(task_status(&state, task), TaskStatus::Queued);
    }
    assert_eq!(f.runs(&tasks[0]), 0, "a held task starts no run");
    let notices = start_wait_notices(&f);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("waits"), "{}", notices[0]);
    f.stop().await.unwrap();
}

#[tokio::test]
async fn a_held_team_starts_when_its_check_passes_at_the_next_try() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    base_origin(&f);
    let marker = f.home.root().join("check-passes");
    let script = format!("test -e {marker:?}");
    start_rules(&f, &waiting_rules(&[("waits", &script, true)]));
    f.start().await;

    let reply = f.run(&["claude-1"], PLAIN, None).await;
    let Reply::Started { team, tasks, .. } = reply.unwrap() else {
        panic!("a held team is started")
    };
    let state = f
        .state_where("the start hold", |state| {
            state.team(&team).is_some_and(|team| team.start_hold().is_some())
        })
        .await;
    assert_eq!(task_status(&state, &tasks[0]), TaskStatus::Queued);
    std::fs::write(&marker, "go").unwrap();
    f.clock.advance(time::Duration::minutes(1));

    let state = f
        .state_where("the hold to be gone", |state| {
            state.team(&team).is_some_and(|team| team.start_hold().is_none())
        })
        .await;
    assert!(state.team(&team).unwrap().start_hold().is_none());
    f.wait_for("the lead's run to start", || f.runs(&tasks[0]) >= 1).await;
    f.stop().await.unwrap();
}

#[tokio::test]
async fn a_held_team_tries_again_later_when_the_check_still_fails() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    base_origin(&f);
    start_rules(&f, &waiting_rules(&[("waits", "exit 1", true)]));
    f.start().await;

    let reply = f.run(&["claude-1"], PLAIN, None).await;
    let Reply::Started { team, tasks, .. } = reply.unwrap() else {
        panic!("a held team is started")
    };
    eventually("the start-wait notification", || !start_wait_notices(&f).is_empty()).await;
    let state = f
        .state_where("the start hold", |state| {
            state.team(&team).is_some_and(|team| team.start_hold().is_some())
        })
        .await;
    let first = state.team(&team).unwrap().start_hold().unwrap().next_try;
    f.clock.advance(time::Duration::minutes(1));

    let state = f
        .state_where("the next try to move", |state| {
            state
                .team(&team)
                .and_then(agent_core::state::Team::start_hold)
                .is_some_and(|hold| hold.next_try > first)
        })
        .await;
    let hold = state.team(&team).unwrap().start_hold().unwrap();
    assert_eq!(hold.next_try.as_utc() - first.as_utc(), time::Duration::minutes(1));
    assert_eq!(task_status(&state, &tasks[0]), TaskStatus::Queued);
    assert_eq!(f.runs(&tasks[0]), 0);
    assert_eq!(start_wait_notices(&f).len(), 1, "no second notice is sent");
    f.stop().await.unwrap();
}

#[tokio::test]
async fn a_hold_survives_a_restart_of_the_daemon() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    base_origin(&f);
    let marker = f.home.root().join("check-passes");
    let script = format!("test -e {marker:?}");
    start_rules(&f, &waiting_rules(&[("waits", &script, true)]));
    f.start().await;

    let reply = f.run(&["claude-1"], PLAIN, None).await;
    let Reply::Started { team, tasks, .. } = reply.unwrap() else {
        panic!("a held team is started")
    };
    let state = f
        .state_where("the start hold", |state| {
            state.team(&team).is_some_and(|team| team.start_hold().is_some())
        })
        .await;
    let hold = state.team(&team).unwrap().start_hold().unwrap().clone();
    f.stop().await.unwrap();
    assert_eq!(f.state().team(&team).unwrap().start_hold(), Some(&hold));

    f.start().await;
    f.answered().await;
    assert_eq!(f.state().team(&team).unwrap().start_hold(), Some(&hold));
    std::fs::write(&marker, "go").unwrap();
    f.clock.advance(time::Duration::minutes(1));
    f.state_where("the hold to be gone after the restart", |state| {
        state.team(&team).is_some_and(|team| team.start_hold().is_none())
    })
    .await;
    f.wait_for("the lead's run to start after the restart", || f.runs(&tasks[0]) >= 1)
        .await;
    f.stop().await.unwrap();
}

#[tokio::test]
async fn a_held_team_starts_when_its_waiting_check_is_removed_from_the_rules() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    base_origin(&f);
    start_rules(&f, &waiting_rules(&[("waits", "exit 1", true)]));
    f.start().await;

    let reply = f.run(&["claude-1"], PLAIN, None).await;
    let Reply::Started { team, tasks, .. } = reply.unwrap() else {
        panic!("a held team is started")
    };
    f.state_where("the start hold", |state| {
        state.team(&team).is_some_and(|team| team.start_hold().is_some())
    })
    .await;
    f.stop().await.unwrap();

    let rules_file = f.home.rules_dir().join("example.toml");
    std::fs::write(&rules_file, "[repo.stages]\nretry_minutes = 1\n").unwrap();
    f.start().await;
    f.clock.advance(time::Duration::minutes(1));

    f.state_where("the hold to be gone once no check is left", |state| {
        state.team(&team).is_some_and(|team| team.start_hold().is_none())
    })
    .await;
    f.wait_for("the lead's run to start", || f.runs(&tasks[0]) >= 1).await;
    f.stop().await.unwrap();
}

#[tokio::test]
async fn a_failed_check_without_wait_still_refuses_even_when_a_waiting_one_failed_too() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    start_rules(
        &f,
        &waiting_rules(&[("waiting", "exit 1", true), ("blocking", "exit 2", false)]),
    );
    f.start().await;

    let result = f.run(&["claude-1"], PLAIN, None).await;
    f.stop().await.unwrap();

    let Err(ClientError::Refused(failure)) = result else {
        panic!("a refusal was expected: {result:?}")
    };
    assert_eq!(failure.kind, FailureKind::Refused);
    assert!(
        failure.message.contains("check blocking of before_task_starts failed"),
        "{}",
        failure.message
    );
    assert_nothing_started(&f);
    assert_eq!(entries(&f.home.tasks_dir()), 0);
    assert_eq!(directories(&f.home.root().join("records")), 0);
}

#[tokio::test]
async fn a_held_team_checks_the_base_tip_that_moved_on_origin() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    base_origin(&f);
    let first = git(&f.repo, &["rev-parse", "HEAD"]);
    start_rules(&f, &waiting_rules(&[("waits", "exit 1", true)]));
    f.start().await;
    let reply = f.run(&["claude-1"], PLAIN, None).await;
    let Reply::Started { team, .. } = reply.unwrap() else {
        panic!("a held team is started")
    };
    f.state_where("the start hold", |state| {
        state.team(&team).is_some_and(|team| team.start_hold().is_some())
    })
    .await;
    std::fs::write(f.repo.join("moved.txt"), "moved\n").unwrap();
    git(&f.repo, &["add", "moved.txt"]);
    git(&f.repo, &["commit", "-q", "-m", "Move the base while the team waits"]);
    git(&f.repo, &["push", "-q", "origin", "main"]);
    let moved = git(&f.repo, &["rev-parse", "HEAD"]);
    assert_ne!(moved, first);
    f.clock.advance(time::Duration::minutes(1));

    f.state_where("the hold to judge the moved base", |state| {
        state
            .team(&team)
            .and_then(agent_core::state::Team::start_hold)
            .is_some_and(|hold| hold.commit.as_str() == moved)
    })
    .await;
    f.stop().await.unwrap();
}

#[tokio::test]
async fn a_held_retry_does_not_run_a_passed_check_again_on_the_same_commit() {
    let mut f = Fixture::new(&[
        normal("claude-1", "sleep"),
        investigator("inv-opus", "sleep"),
        investigator("inv-codex", "sleep"),
    ]);
    base_origin(&f);
    let runs = f.home.root().join("count-runs");
    let marker = f.home.root().join("gate-passes");
    let count = format!("echo run >> {runs:?}");
    let gate = format!("test -e {marker:?}");
    start_rules(&f, &waiting_rules(&[("count", &count, true), ("gate", &gate, true)]));
    f.start().await;
    let reply = f.run(&["claude-1"], PLAIN, None).await;
    let Reply::Started { team, .. } = reply.unwrap() else {
        panic!("a held team is started")
    };
    let state = f
        .state_where("the start hold", |state| {
            state.team(&team).is_some_and(|team| team.start_hold().is_some())
        })
        .await;
    let first = state.team(&team).unwrap().start_hold().unwrap().next_try;
    f.clock.advance(time::Duration::minutes(1));

    f.state_where("the next try to move", |state| {
        state
            .team(&team)
            .and_then(agent_core::state::Team::start_hold)
            .is_some_and(|hold| hold.next_try > first)
    })
    .await;
    assert_eq!(
        std::fs::read_to_string(&runs).unwrap().lines().count(),
        1,
        "the check that passed on this commit ran again"
    );
    f.stop().await.unwrap();
}

#[tokio::test]
async fn a_held_retry_that_failed_keeps_the_commit_its_checks_judged() {
    let judged = "26b65de7e4076596768ca96b48a7f94799c93874";
    let mut state = pair_state();
    state.team_mut(&team_id(0)).unwrap().record_start_hold(StartHold {
        checks: vec![StartHoldCheck {
            name: "board".parse().unwrap(),
            outcome: StageCheckOutcome::Failed,
        }],
        commit: judged.parse().unwrap(),
        since: at(0),
        next_try: at(600),
    });
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    owner
        .held_check_done(
            task(2),
            HeldCheck {
                team: team_id(0),
                commit: "1111111111111111111111111111111111111111".parse().unwrap(),
            },
            Err(Failure {
                kind: FailureKind::Internal,
                message: "the stage service ended without an answer".to_owned(),
            }),
        )
        .await
        .unwrap();

    let hold = owner.parts.state.team(&team_id(0)).unwrap().start_hold().unwrap();
    assert_eq!(
        hold.commit.as_str(),
        judged,
        "a retry that judged nothing kept the commit"
    );
}

#[test]
fn a_timed_out_check_is_held_as_timed_out() {
    let log = abs(Path::new("/var/log/check.log"));
    let record = StageCheckRecord::new(
        StageName::BeforeTaskStarts,
        "slow".parse().unwrap(),
        "26b65de7e4076596768ca96b48a7f94799c93874".parse().unwrap(),
        StageCheckResult::TimedOut,
        log,
        at(0),
    );

    let checks = hold_checks(&[record]);

    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].outcome, StageCheckOutcome::TimedOut);
}

#[test]
fn the_start_wait_notice_is_a_failed_notice_from_the_team_catalog() {
    assert_eq!(
        AutopilotNotice::StartWaits.template(),
        NoticeTemplate::Team(agent_core::prompt::TeamPrompt::NoticeStartWaits)
    );
    assert_eq!(
        AutopilotNotice::StartWaits.kind(),
        crate::daemon::notice::NoticeKind::Failed
    );
}
