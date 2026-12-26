//! The gate service against real `sh` gate commands and real git worktrees in a temporary home: the order of the
//! queue, the timeout, the records and what is told when a gate ends.

use crate::recorded_worktree;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::FromStr;
use std::time::{Duration, Instant};

use agent_core::protocol::EventKind;
use agent_core::state::{GateOutcome, GateRecord, GateTree, QuestionState};
use agent_runtime::run::WatchdogHold;
use agent_runtime::store::Home;
use tokio::task::JoinHandle;

use super::*;
use crate::fixtures::{repo, task, team_id};
use crate::testing::ManualClock;

/// The longest any wait of these tests lasts.
const PATIENCE: Duration = Duration::from_secs(30);

/// The gate's timeout when a test does not care: far longer than any gate of these tests.
const LONG: Duration = Duration::from_secs(60);

fn abs(path: &Path) -> AbsolutePath {
    AbsolutePath::from_str(path.to_str().unwrap()).unwrap()
}

/// Runs git for the setup of a test, apart from the configuration of the machine.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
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
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// A gate command that runs `script` with `sh`.
fn sh(script: &str) -> CommandLine {
    CommandLine::try_from(vec!["sh".to_owned(), "-c".to_owned(), script.to_owned()]).unwrap()
}

/// A `before_pr_published` check that runs `script` with `sh`.
fn stage_check(name: &str, script: &str) -> agent_core::config::StageCheck {
    serde_json::from_value(serde_json::json!({
        "name": name,
        "run": ["sh", "-c", script],
        "timeout_minutes": 1,
    }))
    .expect("a stage check")
}

/// Whether the process is gone: not in the process table, or a zombie that only waits to be reaped.
fn is_gone(pid: i32) -> bool {
    let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return true;
    };
    text.rsplit_once(") ")
        .and_then(|(_, rest)| rest.chars().next())
        .is_none_or(|state| matches!(state, 'Z' | 'X'))
}

async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The answer to a gate, as the client gets it.
type Answer = oneshot::Receiver<Result<Reply, Failure>>;

/// A home, a service that is started when [`Rig::start`] is called, and the worktrees of the tasks it is asked about.
struct Rig {
    _dir: tempfile::TempDir,
    home: Home,
    store: Arc<StateStore>,
    queue: GateQueue,
    waiting: Option<mpsc::Receiver<GateJob>>,
    events: broadcast::Receiver<Event>,
    sender: broadcast::Sender<Event>,
    shutdown: CancellationToken,
    service: Option<JoinHandle<()>>,
    /// The clock of the service: a test moves it.
    clock: ManualClock,
    /// The directory of the daemon executable.
    agent_binary_dir: AbsolutePath,
    /// The directories of the gate command's `PATH`.
    agent_path: Vec<AbsolutePath>,
    /// Per-case verification policy; confinement is enabled unless the fixture opts out.
    verify: Verify,
}

impl Rig {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(&abs(&dir.path().canonicalize().unwrap()));
        let store = Arc::new(StateStore::open(home.clone()).await.unwrap());
        let (queue, waiting) = GateQueue::new();
        let (sender, events) = broadcast::channel(16);
        Self {
            _dir: dir,
            home,
            store,
            queue,
            waiting: Some(waiting),
            events,
            sender,
            shutdown: CancellationToken::new(),
            service: None,
            clock: ManualClock::new(crate::fixtures::at(0)),
            agent_binary_dir: abs(std::env::current_exe()
                .expect("test executable")
                .parent()
                .expect("deps directory")
                .parent()
                .expect("binary directory")),
            agent_path: vec![abs(Path::new("/usr/bin")), abs(Path::new("/bin"))],
            verify: Verify::default(),
        }
    }

    /// Selects the explicit opt-out for infrastructure that writes outside its verification directory.
    fn without_sandbox(&mut self) {
        let config = agent_core::config::Config::from_toml_str(
            "[agents.codex]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex\"]\n[verify]\nsandbox = false\n",
        )
        .expect("infrastructure verification policy");
        self.verify = *config.verify();
    }

    /// What the service is made of.
    fn parts(&self) -> GateParts {
        GateParts {
            store: Arc::clone(&self.store),
            clock: SharedClock::new(self.clock.clone()),
            events: self.sender.clone(),
            agent_binary_dir: self.agent_binary_dir.clone(),
            agent_path: self.agent_path.clone(),
            stop_grace: Duration::from_secs(5),
            lock_wait_limit: LOCK_WAIT_LIMIT,
        }
    }

    /// Starts the service.
    fn start(&mut self) {
        let parts = self.parts();
        let waiting = self.waiting.take().unwrap();
        if self.verify == Verify::default() {
            self.service = Some(tokio::spawn(run(waiting, parts, self.shutdown.clone())));
            return;
        }
        let configuration = GateConfiguration {
            build: Build::default(),
            verify: self.verify,
        };
        self.service = Some(tokio::spawn(run_configured(
            waiting,
            parts,
            History::disabled(),
            configuration,
            self.shutdown.clone(),
        )));
    }

    /// The worktree of task `n`: a git repository on `main` with one commit.
    fn worktree(&self, n: u32) -> PathBuf {
        let dir = self.home.worktree_dir(&repo(), &task(n));
        recorded_worktree::create(&self.home, &dir, &format!("task {n}\n"));
        dir
    }

    /// A job of task `n` that runs `script`, and the client's end of its answer.
    fn job(&self, n: u32, script: &str, timeout: Duration) -> (GateJob, Answer) {
        let (reply, answer) = oneshot::channel();
        let state = std::fs::read_to_string(self.home.state_file())
            .ok()
            .and_then(|text| serde_json::from_str::<agent_core::state::State>(&text).ok());
        let answered_at = state.as_ref().and_then(|state| {
            state.find_task(&task(n)).and_then(|found| {
                found
                    .member
                    .questions()
                    .iter()
                    .filter_map(|q| match q.state() {
                        QuestionState::Answered { at, .. } => Some(*at),
                        QuestionState::Open => None,
                    })
                    .max()
            })
        });
        // A task the test did not save is not a reviewer or an investigator: its gate runs as it did before the drop.
        let role = state
            .as_ref()
            .and_then(|state| state.find_task(&task(n)).map(|found| found.role))
            .unwrap_or(Role::Solo);
        let job = GateJob {
            task: task(n),
            team: team_id(1),
            role,
            worktree: abs(&self.home.worktree_dir(&repo(), &task(n))),
            command: sh(script),
            checks: Vec::new(),
            timeout,
            answered_at,
            cancel: self.shutdown.child_token(),
            hold: None,
            reply,
        };
        (job, answer)
    }

    /// A job of task `n` that runs `script`, then `checks` in order.
    fn job_with_checks(
        &self,
        n: u32,
        script: &str,
        timeout: Duration,
        checks: Vec<agent_core::config::StageCheck>,
    ) -> (GateJob, Answer) {
        let (mut job, answer) = self.job(n, script, timeout);
        job.checks = checks;
        (job, answer)
    }

    /// Asks for a gate of task `n` that runs `script`.
    fn ask(&self, n: u32, script: &str, timeout: Duration) -> Answer {
        let (job, answer) = self.job(n, script, timeout);
        self.queue.enqueue(job).unwrap();
        answer
    }

    /// Asks for a gate of task `n` that runs `script`, then `checks` in order.
    fn ask_with_checks(
        &self,
        n: u32,
        script: &str,
        timeout: Duration,
        checks: Vec<agent_core::config::StageCheck>,
    ) -> Answer {
        let (job, answer) = self.job_with_checks(n, script, timeout, checks);
        self.queue.enqueue(job).unwrap();
        answer
    }

    fn record_file(&self, n: u32) -> PathBuf {
        self.home.gate_record_file(&task(n))
    }

    fn saved_record(&self, n: u32) -> GateRecord {
        serde_json::from_slice(&std::fs::read(self.record_file(n)).unwrap()).unwrap()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

/// Waits for the answer and returns the record it carries.
async fn recorded(answer: Answer) -> GateRecord {
    match tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap() {
        Ok(Reply::GateRecorded { record }) => record,
        other => panic!("a record was expected: {other:?}"),
    }
}

/// Waits for the answer and returns the failure it is.
async fn refused(answer: Answer) -> Failure {
    match tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap() {
        Err(failure) => failure,
        other => panic!("a failure was expected: {other:?}"),
    }
}

#[tokio::test]
async fn two_gates_waiting_run_one_after_the_other_in_the_order_they_were_asked() {
    let mut rig = Rig::new().await;
    // This fixture writes its queue order outside the verification checkout.
    rig.without_sandbox();
    let (first_tree, second_tree) = (rig.worktree(1), rig.worktree(2));
    let order = rig.home.root().join("order");
    let script = format!(
        "task=$(basename \"$(dirname \"$(dirname \"$PWD\")\")\"); echo \"start $task\" >> {order:?}; sleep 0.2; echo \"end $task\" >> {order:?}"
    );
    // Both are waiting before the service takes the first.
    let first = rig.ask(1, &script, LONG);
    let second = rig.ask(2, &script, LONG);
    rig.start();

    let (first, second) = (recorded(first).await, recorded(second).await);

    assert_eq!(
        std::fs::read_to_string(&order).unwrap(),
        format!(
            "start {t1}\nend {t1}\nstart {t2}\nend {t2}\n",
            t1 = task(1),
            t2 = task(2)
        )
    );
    assert_eq!(first.result.head.as_str(), git(&first_tree, &["rev-parse", "HEAD"]));
    assert_eq!(second.result.head.as_str(), git(&second_tree, &["rev-parse", "HEAD"]));
    assert_ne!(first.result.head, second.result.head);
}

#[tokio::test]
async fn a_gate_that_passes_on_a_clean_tree_is_recorded_with_its_commit_and_its_output() {
    let mut rig = Rig::new().await;
    let tree = rig.worktree(1);
    rig.start();

    let record = recorded(rig.ask(1, "echo all tests passed", LONG)).await;

    assert_eq!(record.tree, GateTree::Clean);
    assert_eq!(record.result.outcome, GateOutcome::Passed);
    assert_eq!(record.result.head.as_str(), git(&tree, &["rev-parse", "HEAD"]));
    assert!(record.counts_as_pass());
    let log = record.result.log.as_path();
    assert_eq!(
        log,
        rig.home.gate_log(&task(1), std::num::NonZeroU32::MIN),
        "the first gate of the task is the first log"
    );
    assert_eq!(std::fs::read_to_string(log).unwrap(), "all tests passed\n");
    assert_eq!(
        rig.saved_record(1),
        record,
        "the record is kept in the task's directory"
    );
}

#[tokio::test]
async fn a_gate_that_fails_is_recorded_with_its_exit_code_and_does_not_count_as_a_pass() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    rig.start();

    let record = recorded(rig.ask(1, "echo broken >&2; exit 3", LONG)).await;

    assert_eq!(
        record.result.outcome,
        GateOutcome::Failed {
            exit_code: std::num::NonZeroI32::new(3).unwrap()
        }
    );
    assert_eq!(record.tree, GateTree::Clean);
    assert!(!record.counts_as_pass());
    assert_eq!(
        std::fs::read_to_string(record.result.log.as_path()).unwrap(),
        "broken\n",
        "the standard error is in the log too"
    );
}

#[tokio::test]
async fn the_checks_before_publishing_run_after_a_passing_gate_command_in_its_checkout() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    rig.start();
    let checks = vec![
        stage_check("first", "cat gate-marker; echo first-output"),
        stage_check("second", "cat gate-marker; echo second-output"),
    ];

    let record =
        recorded(rig.ask_with_checks(1, "echo gate-output; echo gate-marker > gate-marker", LONG, checks)).await;

    assert_eq!(record.result.outcome, GateOutcome::Passed);
    assert_eq!(record.result.check, None);
    assert_eq!(
        std::fs::read_to_string(record.result.log.as_path()).unwrap(),
        "gate-output\n\
         == before_pr_published check first ==\n\
         gate-marker\n\
         first-output\n\
         == before_pr_published check second ==\n\
         gate-marker\n\
         second-output\n"
    );
}

#[tokio::test]
async fn a_failed_check_before_publishing_fails_the_gate_and_is_named() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    rig.worktree(1);
    rig.start();
    let third_ran = rig.home.root().join("third-ran");
    let checks = vec![
        stage_check("first", "echo first-output"),
        stage_check("spell", "echo spell-output; exit 3"),
        stage_check("third", &format!("touch {third_ran:?}")),
    ];

    let record = recorded(rig.ask_with_checks(1, "echo gate-output", LONG, checks)).await;

    assert_eq!(
        record.result.outcome,
        GateOutcome::Failed {
            exit_code: std::num::NonZeroI32::new(3).unwrap()
        }
    );
    assert_eq!(
        record.result.check.as_ref().map(agent_core::config::CheckName::as_str),
        Some("spell")
    );
    let head: String = record.result.head.as_str().chars().take(7).collect();
    assert_eq!(
        record.summary(),
        format!("failed in before_pr_published check spell (exit 3) at {head}")
    );
    assert_eq!(
        std::fs::read_to_string(record.result.log.as_path()).unwrap(),
        "gate-output\n\
         == before_pr_published check first ==\n\
         first-output\n\
         == before_pr_published check spell ==\n\
         spell-output\n"
    );
    assert!(!third_ran.exists(), "the check after the failed one must not run");
}

#[tokio::test]
async fn a_failing_gate_command_runs_no_check_before_publishing() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    rig.worktree(1);
    rig.start();
    let check_ran = rig.home.root().join("check-ran");
    let checks = vec![stage_check("spell", &format!("touch {check_ran:?}"))];

    let record = recorded(rig.ask_with_checks(1, "echo gate-output; exit 2", LONG, checks)).await;

    assert_eq!(
        record.result.outcome,
        GateOutcome::Failed {
            exit_code: std::num::NonZeroI32::new(2).unwrap()
        }
    );
    assert_eq!(record.result.check, None);
    assert!(!check_ran.exists(), "a failed gate command runs no check");
    assert_eq!(
        std::fs::read_to_string(record.result.log.as_path()).unwrap(),
        "gate-output\n"
    );
}

#[tokio::test]
async fn a_timed_out_check_before_publishing_is_recorded_and_stops_later_checks() {
    let rig = Rig::new().await;
    rig.worktree(1);
    let checks = vec![
        stage_check("slow", "sleep 90"),
        stage_check("second", "echo second-output"),
    ];
    let (job, answer) = rig.job_with_checks(1, "echo gate-output", LONG, checks);
    let mut service = Service::new(rig.parts());

    service.serve(job).await;
    let record = match tokio::time::timeout(Duration::from_secs(120), answer)
        .await
        .unwrap()
        .unwrap()
    {
        Ok(Reply::GateRecorded { record }) => record,
        other => panic!("a record was expected: {other:?}"),
    };

    assert_eq!(record.result.outcome, GateOutcome::TimedOut);
    assert_eq!(
        record.result.check.as_ref().map(agent_core::config::CheckName::as_str),
        Some("slow")
    );
    let head: String = record.result.head.as_str().chars().take(7).collect();
    assert_eq!(
        record.summary(),
        format!("timed out in before_pr_published check slow at {head}")
    );
    assert_eq!(
        std::fs::read_to_string(record.result.log.as_path()).unwrap(),
        "gate-output\n\
         == before_pr_published check slow ==\n"
    );
}

#[tokio::test]
async fn a_gate_with_other_checks_is_not_reused() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    rig.worktree(1);
    rig.start();
    let count = rig.home.root().join("count");
    let script = counted(&count, "echo all passed");

    let first = recorded(rig.ask_with_checks(1, &script, LONG, vec![stage_check("first", "true")])).await;
    let second = recorded(rig.ask_with_checks(1, &script, LONG, vec![stage_check("second", "true")])).await;

    assert_eq!(first.result.outcome, GateOutcome::Passed);
    assert_eq!(
        runs(&count),
        2,
        "a gate whose job has other checks than the last gate is not reused"
    );
    assert!(!told(&second).contains("not run again"), "{}", told(&second));

    let again = recorded(rig.ask_with_checks(1, &script, LONG, vec![stage_check("second", "true")])).await;

    assert_eq!(runs(&count), 2, "a gate with the same checks is reused");
    assert!(told(&again).contains("not run again"), "{}", told(&again));
}

#[tokio::test]
async fn a_check_named_list_runs_with_the_nextest_census_and_the_sandbox() {
    if !sandbox_runs_here() {
        return;
    }
    let mut rig = Rig::new().await;
    let config = agent_core::config::Config::from_toml_str(
        "[agents.codex]\ncli='codex'\n[tiers]\nnormal=['codex']\n[verify]\ncensus='nextest'\n",
    )
    .unwrap();
    rig.verify = *config.verify();
    census_cargo(&mut rig);
    let worktree = rig.worktree(1);
    std::fs::write(
        worktree.join("census.json"),
        r#"{"rust-suites":{"fixture":{"testcases":{"a":{"ignored":false}}}}}"#,
    )
    .unwrap();
    git(&worktree, &["add", "census.json"]);
    git(&worktree, &["commit", "-qm", "Add census fixture"]);
    rig.start();
    let checks = vec![stage_check("list", "echo list-output")];

    let record = recorded(rig.ask_with_checks(
        1,
        "printf 'Summary [0.1s] 1 tests run: 1 passed, 0 skipped\\n'",
        LONG,
        checks,
    ))
    .await;

    assert_eq!(record.result.outcome, GateOutcome::Passed);
    assert_eq!(record.result.check, None);
    assert_eq!(
        std::fs::read_to_string(record.result.log.as_path()).unwrap(),
        "Summary [0.1s] 1 tests run: 1 passed, 0 skipped\n\
         == before_pr_published check list ==\n\
         list-output\n"
    );
}

#[tokio::test]
async fn a_gate_on_a_merge_in_progress_is_run_and_recorded_as_not_clean() {
    let mut rig = Rig::new().await;
    let tree = rig.worktree(1);
    git(&tree, &["switch", "-q", "-c", "side"]);
    std::fs::write(tree.join("side.txt"), "side\n").unwrap();
    git(&tree, &["add", "side.txt"]);
    git(&tree, &["commit", "-q", "-m", "Side"]);
    git(&tree, &["switch", "-q", "main"]);
    git(&tree, &["merge", "-q", "--no-commit", "--no-ff", "side"]);
    rig.start();

    let record = recorded(rig.ask(1, "test ! -f side.txt && test -f README.md", LONG)).await;

    assert_eq!(record.tree, GateTree::NotClean);
    assert_eq!(
        record.result.outcome,
        GateOutcome::Passed,
        "the gate ran on the pinned commit's tree, without the file of the merge in progress"
    );
    assert_eq!(record.result.head.as_str(), git(&tree, &["rev-parse", "HEAD"]));
    assert!(
        !record.counts_as_pass(),
        "a pass on a merge that is not committed is not a pass of HEAD"
    );
}

#[tokio::test]
async fn a_gate_on_a_tree_with_an_untracked_or_a_changed_file_is_recorded_as_not_clean() {
    let mut rig = Rig::new().await;
    let untracked = rig.worktree(1);
    std::fs::write(untracked.join("new.txt"), "new\n").unwrap();
    let changed = rig.worktree(2);
    std::fs::write(changed.join("README.md"), "changed\n").unwrap();
    rig.start();

    let first = recorded(rig.ask(1, "true", LONG)).await;
    let second = recorded(rig.ask(2, "true", LONG)).await;

    assert_eq!(first.tree, GateTree::NotClean);
    assert_eq!(second.tree, GateTree::NotClean);
}

#[tokio::test]
async fn a_gate_over_its_timeout_is_stopped_with_what_it_started_and_recorded_as_timed_out() {
    let mut rig = Rig::new().await;
    // This fixture writes its PID outside the verification checkout.
    rig.without_sandbox();
    rig.worktree(1);
    let pid_file = rig.home.root().join("pid");
    rig.start();
    let started = Instant::now();

    let record = recorded(rig.ask(
        1,
        &format!("echo $$ > {pid_file:?}; sleep 30"),
        Duration::from_millis(300),
    ))
    .await;

    assert_eq!(record.result.outcome, GateOutcome::TimedOut);
    assert!(!record.counts_as_pass());
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "the gate was not stopped at its timeout"
    );
    let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    eventually("the gate to be gone", || is_gone(pid)).await;
    assert_eq!(rig.saved_record(1), record);
}

#[tokio::test]
async fn a_timed_out_gate_records_a_scoped_gate_timed_out_warning() {
    use agent_core::config::Secrets;
    use agent_core::history::MaxTextBytes;
    use agent_core::log::{LogEvent, LogLevel};
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup, TracingReporter};
    use tracing_subscriber::layer::SubscriberExt;

    let rig = Rig::new().await;
    rig.worktree(1);
    let (job, answer) = rig.job(1, "sleep 30", Duration::from_millis(100));
    let db = HistoryDb::open(&rig.home.history_file(), MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(rig.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
    let mut service = Service::new(rig.parts()).with_history(started.history.clone());

    tracing::instrument::WithSubscriber::with_subscriber(service.serve(job), dispatch).await;
    let record = recorded(answer).await;
    started.writer.close().unwrap();

    assert_eq!(record.result.outcome, GateOutcome::TimedOut);
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let rows: Vec<_> = logs
        .iter()
        .filter(|row| row.event() == LogEvent::GateTimedOut)
        .collect();
    assert_eq!(rows.len(), 1, "the real timeout must produce one warning: {logs:?}");
    let row = rows[0];
    assert_eq!(row.level(), LogLevel::Warn);
    assert_eq!(row.team(), Some(&team_id(1)));
    assert_eq!(row.task(), Some(&task(1)));
    assert!(row.run().is_none() && row.rounds().is_empty(), "{row:?}");
    assert_eq!(
        row.fields().get("timeout_ms").and_then(serde_json::Value::as_u64),
        Some(100)
    );
}

#[tokio::test]
async fn the_next_gate_runs_after_one_that_timed_out() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    rig.worktree(2);
    rig.start();
    let slow = rig.ask(1, "sleep 30", Duration::from_millis(200));
    let after = rig.ask(2, "true", LONG);

    let (slow, after) = (recorded(slow).await, recorded(after).await);

    assert_eq!(slow.result.outcome, GateOutcome::TimedOut);
    assert_eq!(after.result.outcome, GateOutcome::Passed);
}

#[tokio::test]
async fn the_gates_of_a_task_have_a_log_each_and_the_record_is_the_last() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    rig.start();

    let first = recorded(rig.ask(1, "echo one", LONG)).await;
    let second = recorded(rig.ask(1, "echo two", LONG)).await;

    assert_ne!(first.result.log, second.result.log);
    assert_eq!(std::fs::read_to_string(first.result.log.as_path()).unwrap(), "one\n");
    assert_eq!(std::fs::read_to_string(second.result.log.as_path()).unwrap(), "two\n");
    assert_eq!(rig.saved_record(1), second);
}

#[tokio::test]
async fn a_gate_that_ends_is_told_to_the_subscribers_and_logged_in_the_activity_of_the_task() {
    use agent_core::history::{HistoryEvent, Record, TeamStart};
    use agent_runtime::history::{History, HistoryDb, Reader, Setup, Store, TracingReporter};
    let mut rig = Rig::new().await;
    rig.worktree(1);
    let mut db = HistoryDb::open(&rig.home.history_file(), agent_core::history::MaxTextBytes::default()).unwrap();
    db.write(&[Record::Team(Box::new(TeamStart {
        team: team_id(1),
        at: crate::fixtures::at(0),
        repo: "example".to_owned(),
        base_branch: "main".parse().unwrap(),
        merge: agent_core::state::MergeMode::NoMerge,
        task_list: "Run the gate.".to_owned(),
        plan: Vec::new(),
    }))])
    .unwrap();
    let recorded_history = History::start(
        db,
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: 100.try_into().unwrap(),
        },
    )
    .unwrap();
    rig.service = Some(tokio::spawn(run_recorded(
        rig.waiting.take().unwrap(),
        rig.parts(),
        recorded_history.history,
        rig.shutdown.clone(),
    )));

    let record = recorded(rig.ask(1, "exit 2", LONG)).await;

    let event = tokio::time::timeout(PATIENCE, rig.events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        event.event,
        EventKind::GateFinished {
            team: team_id(1),
            task: task(1),
            outcome: record.result.outcome,
        }
    );
    rig.shutdown.cancel();
    rig.service.take().unwrap().await.unwrap();
    recorded_history.writer.close().unwrap();
    let records = Reader::open(&rig.home.history_file())
        .unwrap()
        .team_records(&team_id(1))
        .unwrap();
    let Record::Event(event) = &records.last().unwrap().record else {
        panic!("expected gate event")
    };
    assert!(
        matches!(&event.event, HistoryEvent::Gate { task: recorded_task, record: kept, .. } if *recorded_task == task(1) && *kept == record)
    );
}

#[tokio::test]
async fn a_gate_of_a_task_that_was_stopped_while_it_waited_is_not_run() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    let marker = rig.home.root().join("ran");
    let (job, answer) = rig.job(1, &format!("touch {marker:?}"), LONG);
    job.cancel.cancel();
    rig.queue.enqueue(job).unwrap();
    rig.start();

    let failure = refused(answer).await;

    assert_eq!(failure.kind, FailureKind::Conflict);
    assert!(!marker.exists(), "a cancelled gate was run");
    assert!(!rig.record_file(1).exists());
}

#[tokio::test]
async fn a_gate_that_is_stopped_while_it_runs_ends_with_what_it_started_and_records_nothing() {
    let mut rig = Rig::new().await;
    // This fixture writes its PID outside the verification checkout.
    rig.without_sandbox();
    rig.worktree(1);
    let pid_file = rig.home.root().join("pid");
    let (job, answer) = rig.job(1, &format!("echo $$ > {pid_file:?}; sleep 30"), LONG);
    let cancel = job.cancel.clone();
    rig.queue.enqueue(job).unwrap();
    rig.start();
    eventually("the gate to start", || pid_file.is_file()).await;

    cancel.cancel();
    let failure = refused(answer).await;

    assert_eq!(failure.kind, FailureKind::Conflict);
    let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    eventually("the gate to be gone", || is_gone(pid)).await;
    assert!(!rig.record_file(1).exists());
}

#[tokio::test]
async fn a_worktree_git_cannot_read_refuses_the_gate_and_runs_nothing() {
    let mut rig = Rig::new().await;
    let tree = rig.home.worktree_dir(&repo(), &task(1));
    std::fs::create_dir_all(&tree).unwrap();
    let marker = rig.home.root().join("ran");
    rig.start();

    let failure = refused(rig.ask(1, &format!("touch {marker:?}"), LONG)).await;

    assert_eq!(failure.kind, FailureKind::Refused);
    assert!(failure.message.contains("gate"), "{}", failure.message);
    assert!(!marker.exists());
}

#[tokio::test]
async fn a_gate_command_that_cannot_be_started_refuses_the_gate() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    let (reply, answer) = oneshot::channel();
    rig.queue
        .enqueue(GateJob {
            task: task(1),
            team: team_id(1),
            role: Role::Solo,
            worktree: abs(&rig.home.worktree_dir(&repo(), &task(1))),
            command: CommandLine::try_from(vec!["/nonexistent/gate".to_owned()]).unwrap(),
            checks: Vec::new(),
            timeout: LONG,
            answered_at: None,
            cancel: rig.shutdown.child_token(),
            hold: None,
            reply,
        })
        .unwrap();
    rig.start();

    let failure = refused(answer).await;

    assert_eq!(failure.kind, FailureKind::Refused);
    assert!(failure.message.contains("gate"), "{}", failure.message);
}

#[tokio::test]
async fn a_sandboxed_gate_whose_wrapper_is_missing_is_refused_at_once_and_names_the_wrapper() {
    let mut rig = Rig::new().await;
    // A directory of the daemon's binary that has no `agent` beside it: the sandboxed gate has no wrapper to run.
    let binary_dir = tempfile::tempdir().unwrap();
    rig.agent_binary_dir = abs(binary_dir.path());
    rig.worktree(1);
    let (reply, answer) = oneshot::channel();
    rig.queue
        .enqueue(GateJob {
            task: task(1),
            team: team_id(1),
            role: Role::Solo,
            worktree: abs(&rig.home.worktree_dir(&repo(), &task(1))),
            command: CommandLine::try_from(vec!["/bin/true".to_owned()]).unwrap(),
            checks: Vec::new(),
            timeout: LONG,
            answered_at: None,
            cancel: rig.shutdown.child_token(),
            hold: None,
            reply,
        })
        .unwrap();
    rig.start();

    // The kernel is probed by the gate itself: with write access under Landlock the wrapper is what is missing;
    // without it (no Landlock, or an ABI without filesystem write rules) the refusal comes first, for the kernel,
    // and the wrapper is never looked at.
    let landlock = matches!(
        probe_kernel(),
        agent_runtime::sandbox::KernelSupport::Landlock(capabilities) if capabilities.fs_write
    );
    let failure = refused(answer).await;

    assert_eq!(failure.kind, FailureKind::Refused);
    if landlock {
        let wrapper = binary_dir.path().join("agent");
        assert!(failure.message.contains("sandbox wrapper"), "{}", failure.message);
        assert!(
            failure.message.contains(&wrapper.display().to_string()),
            "{}",
            failure.message
        );
    } else {
        // Without write access the kernel's refusal comes first: the wrapper is never named.
        assert!(failure.message.contains("sandbox"), "{}", failure.message);
        assert!(!failure.message.contains("sandbox wrapper"), "{}", failure.message);
    }
}

#[tokio::test]
async fn a_waiting_gate_holds_the_watchdog_off_its_run_until_it_is_answered() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    let hold = WatchdogHold::new();
    let (mut job, answer) = rig.job(1, "true", LONG);
    job.hold = Some(hold.hold());
    rig.queue.enqueue(job).unwrap();
    let before = hold.last_held();
    assert!(before.is_some(), "a queued gate holds the watchdog");

    rig.start();
    recorded(answer).await;

    let released = hold.last_held();
    assert_eq!(
        hold.last_held(),
        released,
        "the hold is released once the gate is answered"
    );
}

#[tokio::test]
async fn a_gate_asked_beyond_the_queue_is_given_back_full_and_after_the_service_ended_stopped() {
    let rig = Rig::new().await;
    for _ in 0..QUEUE {
        let (job, _answer) = rig.job(1, "true", LONG);
        rig.queue.enqueue(job).unwrap();
    }
    let (job, _answer) = rig.job(1, "true", LONG);

    let full = rig.queue.enqueue(job).unwrap_err();

    assert!(matches!(full, NotQueued::Full(_)), "{full:?}");

    let (queue, waiting) = GateQueue::new();
    drop(waiting);
    let (job, _answer) = rig.job(1, "true", LONG);

    let stopped = queue.enqueue(job).unwrap_err();

    assert!(matches!(stopped, NotQueued::Stopped(_)), "{stopped:?}");
}

#[test]
fn a_signal_is_an_exit_code_above_128_and_a_zero_exit_is_a_pass() {
    use agent_runtime::process::ExitReport;

    assert_eq!(outcome_of(ExitReport::Exited { code: 0 }), GateOutcome::Passed);
    assert_eq!(
        outcome_of(ExitReport::Exited { code: 101 }),
        GateOutcome::Failed {
            exit_code: std::num::NonZeroI32::new(101).unwrap()
        }
    );
    assert_eq!(
        outcome_of(ExitReport::Signaled { signal: 9 }),
        GateOutcome::Failed {
            exit_code: std::num::NonZeroI32::new(137).unwrap()
        }
    );
    // A sum of zero cannot come from a real signal; it is still a failure, never a pass.
    assert_eq!(
        outcome_of(ExitReport::Signaled { signal: -128 }),
        GateOutcome::Failed {
            exit_code: std::num::NonZeroI32::MIN
        }
    );
}

// ---- the failures that are not the gate's own ------------------------------------------------------------------------

#[tokio::test]
async fn a_record_that_cannot_be_saved_fails_the_gate_with_an_internal_failure() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    // A directory where the record goes: the rename over it is refused.
    std::fs::create_dir_all(rig.record_file(1)).unwrap();
    rig.start();

    let failure = refused(rig.ask(1, "true", LONG)).await;

    assert_eq!(failure.kind, FailureKind::Internal);
    assert!(failure.message.contains("record"), "{}", failure.message);
}

#[tokio::test]
async fn a_task_directory_that_cannot_be_made_fails_the_gate_before_it_runs() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    std::fs::write(
        rig.home.task_dir(&task(1)),
        "a file where the directory of the task goes",
    )
    .unwrap();
    let marker = rig.home.root().join("ran");
    rig.start();

    let failure = refused(rig.ask(1, &format!("touch {marker:?}"), LONG)).await;

    assert_eq!(failure.kind, FailureKind::Internal);
    assert!(!marker.exists());
}

#[tokio::test]
async fn directories_that_cannot_make_a_path_fail_the_gate_before_it_runs() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    // A `:` separates the directories of a `PATH`: a directory with one in its name cannot be one of them.
    rig.agent_path = vec![abs(Path::new("/usr/bin:/bin"))];
    let marker = rig.home.root().join("ran");
    rig.start();

    let failure = refused(rig.ask(1, &format!("touch {marker:?}"), LONG)).await;

    assert_eq!(failure.kind, FailureKind::Internal);
    assert!(failure.message.contains("agent_path"), "{}", failure.message);
    assert!(!marker.exists());
}

#[tokio::test]
async fn a_clock_with_no_recordable_time_fails_the_gate_after_it_ran() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    rig.clock.advance(time::Duration::days(-365 * 3000));
    rig.start();

    let failure = refused(rig.ask(1, "true", LONG)).await;

    assert_eq!(failure.kind, FailureKind::Internal);
    assert!(!rig.record_file(1).exists());
}

#[tokio::test]
async fn a_task_whose_last_log_number_is_taken_has_no_log_number_left() {
    let rig = Rig::new().await;
    std::fs::create_dir_all(rig.home.task_dir(&task(1))).unwrap();
    std::fs::write(rig.home.gate_log(&task(1), std::num::NonZeroU32::MAX), "taken").unwrap();
    let mut service = Service::new(rig.parts());
    service.next_log.insert(task(1), std::num::NonZeroU32::MAX);

    let error = service.open_log(&task(1)).await.unwrap_err();

    assert!(
        matches!(error, GateError::LogNumbers { task: ref named } if *named == task(1)),
        "{error:?}"
    );
    assert_eq!(error.failure().kind, FailureKind::Internal);
}

#[tokio::test]
async fn a_log_number_that_an_earlier_daemon_used_is_skipped() {
    let rig = Rig::new().await;
    std::fs::create_dir_all(rig.home.task_dir(&task(1))).unwrap();
    for number in 1..=2 {
        std::fs::write(
            rig.home.gate_log(&task(1), std::num::NonZeroU32::new(number).unwrap()),
            "old",
        )
        .unwrap();
    }
    let mut service = Service::new(rig.parts());

    let (path, _) = service.open_log(&task(1)).await.unwrap();

    assert_eq!(path, rig.home.gate_log(&task(1), std::num::NonZeroU32::new(3).unwrap()));
}

#[tokio::test]
async fn a_gate_that_changes_a_tracked_file_is_recorded_as_not_clean() {
    let mut rig = Rig::new().await;
    let tree = rig.worktree(1);
    rig.start();

    let record = recorded(rig.ask(1, "echo more >> README.md", LONG)).await;

    assert_eq!(record.result.outcome, GateOutcome::Passed);
    assert_eq!(record.tree, GateTree::NotClean);
    assert!(
        !record.counts_as_pass(),
        "the commit does not hold what the gate passed"
    );
    assert_eq!(record.result.head.as_str(), git(&tree, &["rev-parse", "HEAD"]));
}

#[tokio::test]
async fn a_gate_that_leaves_an_untracked_file_is_recorded_as_not_clean() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    rig.start();

    let record = recorded(rig.ask(1, "echo made > made.txt", LONG)).await;

    assert_eq!(record.tree, GateTree::NotClean);
    assert!(!record.counts_as_pass());
}

#[tokio::test]
async fn a_gate_that_commits_is_recorded_as_not_clean_at_the_commit_it_started_from() {
    let mut rig = Rig::new().await;
    // Committing needs writes to git administrative files outside the verification checkout.
    rig.without_sandbox();
    let tree = rig.worktree(1);
    let before = git(&tree, &["rev-parse", "HEAD"]);
    rig.start();

    let script = "echo more >> README.md; git add README.md; \
                  git -c user.name=Gate -c user.email=gate@example.com -c commit.gpgsign=false commit -q -m Gate";
    let record = recorded(rig.ask(1, script, LONG)).await;

    assert_eq!(record.result.outcome, GateOutcome::Passed);
    assert_eq!(record.result.head.as_str(), before);
    assert_eq!(record.tree, GateTree::NotClean);
    assert_eq!(
        git(&tree, &["rev-parse", "HEAD"]),
        before,
        "the gate must not move the live branch"
    );
}

#[tokio::test]
async fn a_gate_that_puts_the_tree_back_as_it_found_it_is_recorded_as_clean() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    rig.start();

    let record = recorded(rig.ask(1, "echo scratch > scratch.txt; rm scratch.txt", LONG)).await;

    assert_eq!(record.tree, GateTree::Clean);
    assert!(record.counts_as_pass());
}

#[tokio::test]
async fn a_gate_that_fails_after_changing_a_file_is_recorded_as_not_clean() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    rig.start();

    let record = recorded(rig.ask(1, "echo more >> README.md; exit 2", LONG)).await;

    assert_eq!(record.tree, GateTree::NotClean);
}

#[tokio::test]
async fn a_worktree_git_cannot_read_after_the_gate_ran_is_not_a_refusal_and_names_the_log() {
    let rig = Rig::new().await;
    rig.worktree(1);
    let (job, _answer) = rig.job(1, "rm -rf .git", LONG);
    let mut service = Service::new(rig.parts());

    let error = service.execute(&job).await.unwrap_err();

    let expected = rig.home.gate_log(&task(1), std::num::NonZeroU32::MIN);
    assert!(
        matches!(&error, GateError::GitAfter { log, .. } if *log == expected),
        "{error:?}"
    );
    assert_eq!(error.failure().kind, FailureKind::Internal);
}

#[derive(Debug, Default)]
struct SeenProblems(std::sync::Mutex<Vec<agent_runtime::history::Problem>>);

impl agent_runtime::history::Reporter for SeenProblems {
    fn report(&self, problem: &agent_runtime::history::Problem) {
        self.0.lock().unwrap().push(problem.clone());
    }
}

#[tokio::test]
async fn a_gate_whose_worktree_git_cannot_read_after_it_ran_counts_a_capture_loss_and_notes_it_in_its_round() {
    use agent_core::history::{
        AgentIdentity, HistoryEvent, ItemText, MaxTextBytes, Record, RoundOpening, RoundSubject, RunStart, RunWhy,
        TeamStart,
    };
    use agent_core::ids::{BranchName, ItemId, RoundId, RunId};
    use agent_core::kinds::{CliKind, Role, Tier};
    use agent_core::state::MergeMode;
    use agent_runtime::history::{CaptureKind, Cause, DEFAULT_QUEUE, History, HistoryDb, Noting, Reader, Setup};

    let rig = Rig::new().await;
    let tree = rig.worktree(1);
    let db_path = rig.home.history_file();
    let db = HistoryDb::open(&db_path, MaxTextBytes::default()).unwrap();
    let seen = Arc::new(SeenProblems::default());
    let started = History::start(
        Noting::new(db),
        Setup {
            reporter: Arc::clone(&seen) as Arc<dyn agent_runtime::history::Reporter>,
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let round: RoundId = "round-20261118-110640-gate".parse().unwrap();
    let run_id: RunId = "run-20261118-110640-gate".parse().unwrap();
    started.history.record(Record::Team(Box::new(TeamStart {
        team: team_id(1),
        at: crate::fixtures::at(0),
        repo: repo().as_str().to_owned(),
        base_branch: "main".parse::<BranchName>().unwrap(),
        merge: MergeMode::Autopilot,
        task_list: "# 1 — Feature\n## 1.1 — Item\nWork.\n".to_owned(),
        plan: Vec::new(),
    })));
    started.history.record(Record::Round(Box::new(RoundOpening {
        round: round.clone(),
        team: team_id(1),
        at: crate::fixtures::at(0),
        subject: RoundSubject::Item(ItemText {
            item: "1.1".parse::<ItemId>().unwrap(),
            title: "Item".to_owned(),
            description: "Work.".to_owned(),
            expected_result: None,
            checks: None,
        }),
    })));
    started.history.record(Record::Run(Box::new(RunStart {
        run: run_id,
        team: team_id(1),
        task: task(1),
        at: crate::fixtures::at(0),
        agent: AgentIdentity {
            name: "claude-1".to_owned(),
            tier: Tier::Normal,
            cli: CliKind::Claude,
            model: None,
        },
        role: Role::Solo,
        rounds: vec![round.clone()],
        why: RunWhy::FirstRun,
        prompt: "Work.".to_owned(),
        worktree: abs(&tree),
        branch: "main".parse::<BranchName>().unwrap(),
        session: None,
    })));
    let (job, _answer) = rig.job(1, "rm -rf .git", LONG);
    let mut service = Service::new(rig.parts()).with_history(started.history.clone());

    let error = service.execute(&job).await.unwrap_err();
    started.writer.close().unwrap();

    assert!(matches!(error, GateError::GitAfter { .. }), "{error:?}");
    assert_eq!(started.history.health().lost, 1);
    let problems = seen.0.lock().unwrap().clone();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].cause, Cause::Capture(CaptureKind::Gate));
    let read = Reader::open(&db_path).unwrap().round_records(&round).unwrap();
    let notes: Vec<_> = read
        .iter()
        .filter_map(|stored| match &stored.record {
            Record::Event(event) => match &event.event {
                HistoryEvent::Lost {
                    what, cause, detail, ..
                } => Some((what.as_str(), cause.as_str(), detail.as_str(), &stored.rounds)),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(notes.len(), 1, "{read:?}");
    assert_eq!((notes[0].0, notes[0].1), ("gate", "capture_gate"));
    assert_ne!(notes[0].2, "");
    assert_eq!(notes[0].3, &[round]);
}

#[tokio::test]
async fn a_gate_whose_state_record_cannot_be_saved_is_still_recorded_in_the_history() {
    use agent_core::history::{HistoryEvent, MaxTextBytes, Record};
    use agent_core::ids::Clock;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Noting, Reader, Setup, TracingReporter};
    use std::sync::atomic::{AtomicI64, Ordering};
    use time::UtcDateTime;

    /// Advances by 7 seconds on each reading so `Service::execute` records a 7-second gate duration.
    struct SevenSecondClock(AtomicI64);
    impl Clock for SevenSecondClock {
        fn now(&self) -> UtcDateTime {
            let secs = self.0.fetch_add(7, Ordering::SeqCst);
            UtcDateTime::from_unix_timestamp(1_762_992_000 + secs).unwrap()
        }
    }

    let rig = Rig::new().await;
    rig.worktree(1);
    std::fs::create_dir_all(rig.record_file(1)).unwrap();
    let db_path = rig.home.history_file();
    let db = HistoryDb::open(&db_path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        Noting::new(db),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let (job, _answer) = rig.job(1, "true", LONG);
    let mut parts = rig.parts();
    parts.clock = SharedClock::new(SevenSecondClock(AtomicI64::new(0)));
    let mut service = Service::new(parts).with_history(started.history.clone());

    let error = service.execute(&job).await.unwrap_err();
    started.writer.close().unwrap();

    assert!(matches!(error, GateError::Record { .. }), "{error:?}");
    assert_eq!(started.history.health().lost, 0);
    let read = Reader::open(&db_path).unwrap().team_records(&team_id(1)).unwrap();
    assert!(
        read.iter().any(|stored| matches!(
            &stored.record,
            Record::Event(event)
                if matches!(
                    &event.event,
                    HistoryEvent::Gate { task: recorded_task, started_at, record }
                        if *recorded_task == task(1)
                            && record.result.outcome == GateOutcome::Passed
                            && event.at.as_utc() - started_at.as_utc() == time::Duration::seconds(7)
                )
        )),
        "{read:?}"
    );
}

#[tokio::test]
async fn a_gate_capture_loss_in_a_two_task_team_is_linked_to_its_own_tasks_round_not_another_tasks_newer_round() {
    use agent_core::history::{
        AgentIdentity, HistoryEvent, MaxTextBytes, Record, RoundOpening, RoundSubject, RunStart, RunWhy, TeamStart,
    };
    use agent_core::ids::{BranchName, RoundId, RunId};
    use agent_core::kinds::{CliKind, Role, Tier};
    use agent_core::state::MergeMode;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Noting, Reader, Setup, TracingReporter};

    let rig = Rig::new().await;
    let tree = rig.worktree(1);
    let db_path = rig.home.history_file();
    let db = HistoryDb::open(&db_path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        Noting::new(db),
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let round_1: RoundId = "round-20261111-193001-q1w2".parse().unwrap();
    let round_2: RoundId = "round-20261111-193002-q1w2".parse().unwrap();
    started.history.record(Record::Team(Box::new(TeamStart {
        team: team_id(1),
        at: crate::fixtures::at(0),
        repo: repo().to_string(),
        base_branch: "main".parse::<BranchName>().unwrap(),
        merge: MergeMode::Autopilot,
        task_list: "Work.".to_owned(),
        plan: Vec::new(),
    })));
    for round in [&round_1, &round_2] {
        started.history.record(Record::Round(Box::new(RoundOpening {
            round: round.clone(),
            team: team_id(1),
            at: crate::fixtures::at(0),
            subject: RoundSubject::Brief("Work.".to_owned()),
        })));
    }
    let make_run = |id: &str, task_num: u32, round: &RoundId, when: u32| {
        Record::Run(Box::new(RunStart {
            run: id.parse::<RunId>().unwrap(),
            team: team_id(1),
            task: task(task_num),
            at: crate::fixtures::at(when),
            agent: AgentIdentity {
                name: "claude-1".to_owned(),
                tier: Tier::Normal,
                cli: CliKind::Claude,
                model: None,
            },
            role: Role::Solo,
            rounds: vec![round.clone()],
            why: RunWhy::FirstRun,
            prompt: "Work.".to_owned(),
            worktree: abs(&tree),
            branch: "main".parse::<BranchName>().unwrap(),
            session: None,
        }))
    };
    started
        .history
        .record(make_run("run-20261111-193001-r7q2", 1, &round_1, 10));
    started
        .history
        .record(make_run("run-20261111-193002-r7q2", 2, &round_2, 20));

    let (job, _answer) = rig.job(1, "rm -rf .git", LONG);
    let mut service = Service::new(rig.parts()).with_history(started.history.clone());
    let error = service.execute(&job).await.unwrap_err();
    assert!(matches!(error, GateError::GitAfter { .. }), "{error:?}");
    started.writer.close().unwrap();

    let reader = Reader::open(&db_path).unwrap();
    let in_first = reader.round_records(&round_1).unwrap();
    assert!(
        in_first
            .iter()
            .any(|s| matches!(&s.record, Record::Event(e) if matches!(e.event, HistoryEvent::Lost { .. }))),
        "{in_first:?}"
    );
    let in_second = reader.round_records(&round_2).unwrap();
    assert!(
        !in_second
            .iter()
            .any(|s| matches!(&s.record, Record::Event(e) if matches!(e.event, HistoryEvent::Lost { .. }))),
        "{in_second:?}"
    );
}

#[tokio::test]
async fn a_gate_whose_log_path_contains_a_configured_secret_is_omitted_from_the_database_and_wal() {
    use agent_core::config::Secrets;
    use agent_core::history::MaxTextBytes;
    use agent_runtime::history::{Cause, DEFAULT_QUEUE, History, HistoryDb, Noting, Problem, Reporter, Setup};
    use std::sync::Mutex;

    #[derive(Debug, Default)]
    struct Seen(Mutex<Vec<Problem>>);
    impl Reporter for Seen {
        fn report(&self, problem: &Problem) {
            self.0.lock().unwrap().push(problem.clone());
        }
    }

    let rig = Rig::new().await;
    rig.worktree(1);
    let marker = rig.home.root().file_name().unwrap().to_str().unwrap().to_owned();
    let secrets = Secrets::parse(&format!("github_token = {marker:?}\n"), 0o600).unwrap();
    let db_path = rig.home.history_file();
    let db = HistoryDb::open(&db_path, MaxTextBytes::default()).unwrap();
    let seen = Arc::new(Seen::default());
    let started = History::start_with_secrets(
        Noting::with_secrets(db, secrets.clone()),
        Setup {
            reporter: Arc::clone(&seen) as Arc<dyn Reporter>,
            capacity: DEFAULT_QUEUE,
        },
        secrets,
    )
    .unwrap();
    let (job, _answer) = rig.job(1, "true", LONG);
    let mut service = Service::new(rig.parts()).with_history(started.history.clone());

    let record = service.execute(&job).await.unwrap();
    started.writer.close().unwrap();

    assert_eq!(record.result.outcome, GateOutcome::Passed);
    assert_eq!(started.history.health().lost, 1);
    let problems = seen.0.lock().unwrap().clone();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].cause, Cause::SecretIdentity);
    let db_bytes = std::fs::read(&db_path).unwrap();
    assert!(
        !db_bytes.windows(marker.len()).any(|w| w == marker.as_bytes()),
        "secret marker leaked into history.db"
    );
    let wal_path = db_path.with_extension("db-wal");
    if let Ok(wal_bytes) = std::fs::read(&wal_path) {
        assert!(
            !wal_bytes.windows(marker.len()).any(|w| w == marker.as_bytes()),
            "secret marker leaked into history.db-wal"
        );
    }
}

#[tokio::test]
async fn a_gate_whose_worktree_git_cannot_read_before_it_ran_counts_a_capture_loss_and_notes_it_in_its_round() {
    use agent_core::history::{
        AgentIdentity, HistoryEvent, ItemText, MaxTextBytes, Record, RoundOpening, RoundSubject, RunStart, RunWhy,
        TeamStart,
    };
    use agent_core::ids::{BranchName, ItemId, RoundId, RunId};
    use agent_core::kinds::{CliKind, Role, Tier};
    use agent_core::state::MergeMode;
    use agent_runtime::history::{CaptureKind, Cause, DEFAULT_QUEUE, History, HistoryDb, Noting, Reader, Setup};

    let rig = Rig::new().await;
    let tree = rig.worktree(1);
    let db_path = rig.home.history_file();
    let db = HistoryDb::open(&db_path, MaxTextBytes::default()).unwrap();
    let seen = Arc::new(SeenProblems::default());
    let started = History::start(
        Noting::new(db),
        Setup {
            reporter: Arc::clone(&seen) as Arc<dyn agent_runtime::history::Reporter>,
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let round: RoundId = "round-20261118-110640-pre1".parse().unwrap();
    let run_id: RunId = "run-20261118-110640-pre1".parse().unwrap();
    started.history.record(Record::Team(Box::new(TeamStart {
        team: team_id(1),
        at: crate::fixtures::at(0),
        repo: repo().as_str().to_owned(),
        base_branch: "main".parse::<BranchName>().unwrap(),
        merge: MergeMode::Autopilot,
        task_list: "# 1 — Feature\n## 1.1 — Item\nWork.\n".to_owned(),
        plan: Vec::new(),
    })));
    started.history.record(Record::Round(Box::new(RoundOpening {
        round: round.clone(),
        team: team_id(1),
        at: crate::fixtures::at(0),
        subject: RoundSubject::Item(ItemText {
            item: "1.1".parse::<ItemId>().unwrap(),
            title: "Item".to_owned(),
            description: "Work.".to_owned(),
            expected_result: None,
            checks: None,
        }),
    })));
    started.history.record(Record::Run(Box::new(RunStart {
        run: run_id,
        team: team_id(1),
        task: task(1),
        at: crate::fixtures::at(0),
        agent: AgentIdentity {
            name: "claude-1".to_owned(),
            tier: Tier::Normal,
            cli: CliKind::Claude,
            model: None,
        },
        role: Role::Solo,
        rounds: vec![round.clone()],
        why: RunWhy::FirstRun,
        prompt: "Work.".to_owned(),
        worktree: abs(&tree),
        branch: "main".parse::<BranchName>().unwrap(),
        session: None,
    })));
    std::fs::remove_file(tree.join(".git")).unwrap();
    let (job, _answer) = rig.job(1, "true", LONG);
    let mut service = Service::new(rig.parts()).with_history(started.history.clone());

    let error = service.execute(&job).await.unwrap_err();
    started.writer.close().unwrap();

    assert!(matches!(error, GateError::Git { .. }), "{error:?}");
    assert_eq!(started.history.health().lost, 1);
    let problems = seen.0.lock().unwrap().clone();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].cause, Cause::Capture(CaptureKind::Gate));
    let read = Reader::open(&db_path).unwrap().round_records(&round).unwrap();
    let notes: Vec<_> = read
        .iter()
        .filter_map(|stored| match &stored.record {
            Record::Event(event) => match &event.event {
                HistoryEvent::Lost {
                    what, cause, detail, ..
                } => Some((what.as_str(), cause.as_str(), detail.as_str(), &stored.rounds)),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(notes.len(), 1, "{read:?}");
    assert_eq!((notes[0].0, notes[0].1), ("gate", "capture_gate"));
    assert_ne!(notes[0].2, "");
    assert_eq!(notes[0].3, &[round]);
}

#[tokio::test]
async fn the_path_of_a_gate_starts_with_the_agent_binary_directory() {
    let mut rig = Rig::new().await;
    // This fixture writes its PATH marker outside the verification checkout.
    rig.without_sandbox();
    rig.agent_binary_dir = abs(Path::new("/injected/gate/bin"));
    rig.agent_path = vec![abs(Path::new("/usr/bin")), abs(Path::new("/bin"))];
    let marker = rig.worktree(1).join("path.txt");
    rig.start();

    recorded(rig.ask(1, &format!("sh -c 'echo \"$PATH\" > {marker:?}'"), LONG)).await;

    let path = std::fs::read_to_string(marker).unwrap();
    assert_eq!(path.trim(), "/injected/gate/bin:/usr/bin:/bin");
}

#[tokio::test]
async fn an_agent_path_naming_the_agent_binary_directory_has_it_once_in_the_gate() {
    let mut rig = Rig::new().await;
    // This fixture writes its PATH marker outside the verification checkout.
    rig.without_sandbox();
    let bin_dir = abs(Path::new("/injected/gate/bin"));
    rig.agent_binary_dir = bin_dir.clone();
    rig.agent_path = vec![abs(Path::new("/opt/bin")), bin_dir, abs(Path::new("/usr/bin"))];
    let marker = rig.worktree(1).join("path.txt");
    rig.start();

    recorded(rig.ask(1, &format!("sh -c 'echo \"$PATH\" > {marker:?}'"), LONG)).await;

    let path = std::fs::read_to_string(marker).unwrap();
    assert_eq!(path.trim(), "/injected/gate/bin:/opt/bin:/usr/bin");
}

// ---- a gate asked again for a commit it already ran on -------------------------------------------------------------

/// A gate script that adds a line to `count` (outside the worktree, which it leaves clean) and then runs `then`.
fn counted(count: &Path, then: &str) -> String {
    format!("echo run >> {count:?}; {then}")
}

/// How many times the gates of [`counted`] ran.
fn runs(count: &Path) -> usize {
    std::fs::read_to_string(count).map_or(0, |text| text.lines().count())
}

/// The output the client of `record` is shown: the log of its answer.
fn told(record: &GateRecord) -> String {
    std::fs::read_to_string(record.result.log.as_path()).unwrap()
}

#[tokio::test]
async fn a_gate_asked_again_on_a_clean_commit_it_passed_on_is_answered_with_that_pass_without_running() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    rig.worktree(1);
    rig.start();
    let count = rig.home.root().join("count");
    let script = counted(&count, "echo all passed");

    let first = recorded(rig.ask(1, &script, LONG)).await;
    let again = recorded(rig.ask(1, &script, LONG)).await;

    assert_eq!(runs(&count), 1, "the second gate must not run");
    assert_eq!(again.result.outcome, GateOutcome::Passed);
    assert_eq!(again.tree, GateTree::Clean);
    assert_eq!(again.result.head, first.result.head);
    assert_eq!(
        again.result.finished_at, first.result.finished_at,
        "the pass told is the one that ran"
    );
    assert_ne!(again.result.log, first.result.log, "the answer has a log of its own");
    let told = told(&again);
    assert!(
        told.starts_with("all passed\n"),
        "the output of the gate that ran comes first: {told}"
    );
    assert!(told.lines().last().unwrap().contains("not run again"), "{told}");
    assert_eq!(rig.saved_record(1), again);
}

#[tokio::test]
async fn a_gate_that_failed_once_on_a_commit_runs_once_more() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    rig.worktree(1);
    rig.start();
    let count = rig.home.root().join("count");
    // Fails on its first run, passes on its second: a flaky test.
    let script = counted(&count, &format!("test \"$(grep -c run {count:?})\" -ge 2"));

    let first = recorded(rig.ask(1, &script, LONG)).await;
    let second = recorded(rig.ask(1, &script, LONG)).await;

    assert!(matches!(first.result.outcome, GateOutcome::Failed { .. }), "{first:?}");
    assert_eq!(second.result.outcome, GateOutcome::Passed);
    assert_eq!(runs(&count), 2);
    assert!(!told(&second).contains("not run again"), "{}", told(&second));
}

#[tokio::test]
async fn a_gate_that_failed_twice_on_a_commit_is_not_run_a_third_time_and_says_what_to_do() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    rig.worktree(1);
    rig.start();
    let count = rig.home.root().join("count");
    let script = counted(&count, "echo tests failed; exit 3");

    recorded(rig.ask(1, &script, LONG)).await;
    let second = recorded(rig.ask(1, &script, LONG)).await;
    let third = recorded(rig.ask(1, &script, LONG)).await;

    assert_eq!(runs(&count), 2, "the third gate must not run");
    assert_eq!(
        third.result.outcome,
        GateOutcome::Failed {
            exit_code: NonZeroI32::new(3).unwrap()
        }
    );
    assert_eq!(third.result.head, second.result.head);
    assert_eq!(
        third.result.finished_at, second.result.finished_at,
        "the failure told is the last that ran"
    );
    assert_ne!(third.result.log, second.result.log);
    let told = told(&third);
    assert!(told.starts_with("tests failed\n"), "{told}");
    let note = told.lines().last().unwrap();
    assert!(
        note.contains("not run again") && note.contains("questions file"),
        "{told}"
    );
    assert_eq!(rig.saved_record(1), third);
}

#[tokio::test]
async fn a_check_that_exits_with_the_busy_lock_code_is_reused_as_a_failure() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    rig.worktree(1);
    rig.start();
    let count = rig.home.root().join("count");
    let script = counted(&count, "echo gate-output");
    let checks = vec![stage_check("lock-busy", "exit 75")];

    let first = recorded(rig.ask_with_checks(1, &script, LONG, checks.clone())).await;
    let second = recorded(rig.ask_with_checks(1, &script, LONG, checks.clone())).await;
    let third = recorded(rig.ask_with_checks(1, &script, LONG, checks)).await;

    let busy = GateOutcome::Failed {
        exit_code: NonZeroI32::new(LOCK_BUSY_EXIT).unwrap(),
    };
    assert_eq!(first.result.outcome, busy);
    assert_eq!(
        first.result.check.as_ref().map(agent_core::config::CheckName::as_str),
        Some("lock-busy")
    );
    assert_eq!(
        runs(&count),
        2,
        "two failures settle the commit and the third gate is reused"
    );
    assert_eq!(second.result.outcome, busy);
    assert_eq!(third.result.outcome, busy);
    assert_eq!(third.result.check, second.result.check);
    assert_eq!(third.result.finished_at, second.result.finished_at);
    assert!(told(&third).contains("not run again"), "{}", told(&third));
}

#[tokio::test]
async fn a_new_commit_runs_the_gate_again_after_two_failures() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    let dir = rig.worktree(1);
    rig.start();
    let count = rig.home.root().join("count");
    let script = counted(&count, "exit 3");
    let first = recorded(rig.ask(1, &script, LONG)).await;
    recorded(rig.ask(1, &script, LONG)).await;
    std::fs::write(dir.join("README.md"), "changed\n").unwrap();
    git(&dir, &["commit", "-q", "-am", "Second"]);

    let after = recorded(rig.ask(1, &script, LONG)).await;

    assert_eq!(runs(&count), 3);
    assert_ne!(after.result.head, first.result.head);
    assert!(!told(&after).contains("not run again"), "{}", told(&after));
}

#[tokio::test]
async fn a_gate_on_a_tree_changed_since_a_pass_runs_again() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    let dir = rig.worktree(1);
    rig.start();
    let count = rig.home.root().join("count");
    let script = counted(&count, "true");
    recorded(rig.ask(1, &script, LONG)).await;
    std::fs::write(dir.join("new.txt"), "new\n").unwrap();

    let after = recorded(rig.ask(1, &script, LONG)).await;

    assert_eq!(runs(&count), 2);
    assert_eq!(after.tree, GateTree::NotClean);
}

#[tokio::test]
async fn a_changed_gate_command_runs_again_after_a_pass() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    rig.worktree(1);
    rig.start();
    let count = rig.home.root().join("count");
    recorded(rig.ask(1, &counted(&count, "true"), LONG)).await;

    recorded(rig.ask(1, &counted(&count, "echo other"), LONG)).await;

    assert_eq!(runs(&count), 2);
}

/// Serves `scripts` one after the other on task 1 with a service that logs into a history, and returns the daemon log
/// rows of the gates it answered without running and the HEAD of the worktree.
async fn reuse_log_rows(scripts: &[&str]) -> (Vec<agent_core::log::LogEntry>, String) {
    use agent_core::config::Secrets;
    use agent_core::history::MaxTextBytes;
    use agent_core::log::{LogEvent, LogLevel};
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup, TracingReporter};
    use tracing_subscriber::layer::SubscriberExt;

    let rig = Rig::new().await;
    let dir = rig.worktree(1);
    let db = HistoryDb::open(&rig.home.history_file(), MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(rig.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
    let mut service = Service::new(rig.parts()).with_history(started.history.clone());
    for script in scripts {
        let (job, answer) = rig.job(1, script, LONG);
        tracing::instrument::WithSubscriber::with_subscriber(service.serve(job), dispatch.clone()).await;
        recorded(answer).await;
    }
    started.writer.close().unwrap();
    let rows = Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|row| {
            row.event() == LogEvent::ChecksDecided
                && row.fields().get("outcome").and_then(serde_json::Value::as_str) == Some("gate_reused")
        })
        .collect();
    (rows, git(&dir, &["rev-parse", "HEAD"]))
}

/// The text field `name` of `row`.
fn text_field<'a>(row: &'a agent_core::log::LogEntry, name: &str) -> Option<&'a str> {
    row.fields().get(name).and_then(serde_json::Value::as_str)
}

#[tokio::test]
async fn a_gate_answered_with_its_pass_without_running_is_logged_with_the_commit() {
    use agent_core::log::LogLevel;

    let (rows, head) = reuse_log_rows(&["echo ok", "echo ok"]).await;

    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row.level(), LogLevel::Info);
    assert_eq!(row.team(), Some(&team_id(1)));
    assert_eq!(row.task(), Some(&task(1)));
    assert_eq!(text_field(row, "head"), Some(head.as_str()), "{row:?}");
    assert_eq!(text_field(row, "gate"), Some("passed"), "{row:?}");
    assert_eq!(
        row.fields().get("failures").and_then(serde_json::Value::as_u64),
        Some(0)
    );
}

#[tokio::test]
async fn a_gate_answered_with_its_second_failure_without_running_is_logged_with_the_failures() {
    let (rows, head) = reuse_log_rows(&["exit 3", "exit 3", "exit 3"]).await;

    assert_eq!(
        rows.len(),
        1,
        "only the third gate is answered without running: {rows:?}"
    );
    let row = &rows[0];
    assert_eq!(text_field(row, "head"), Some(head.as_str()), "{row:?}");
    assert_eq!(text_field(row, "gate"), Some("failed"), "{row:?}");
    assert_eq!(
        row.fields().get("failures").and_then(serde_json::Value::as_u64),
        Some(2)
    );
}

// ---- a gate refused by the busy test lock -------------------------------------------------------------------------

/// A gate script that counts its runs in `count` and exits with the code of its turn: `codes[n - 1]` on its n-th run,
/// and 0 after the last of them.
fn exiting_in_turn(count: &Path, codes: &[i32]) -> String {
    let arms = codes
        .iter()
        .enumerate()
        .map(|(index, code)| format!("{}) exit {code};;", index + 1))
        .collect::<Vec<_>>()
        .join(" ");
    counted(
        count,
        &format!("n=$(grep -c run {count:?}); case \"$n\" in {arms} *) exit 0;; esac"),
    )
}

#[tokio::test]
async fn gates_refused_by_the_busy_lock_twice_do_not_stop_the_third_from_running_and_passing() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    rig.worktree(1);
    rig.start();
    let count = rig.home.root().join("count");
    let script = exiting_in_turn(&count, &[75, 75]);

    let first = recorded(rig.ask(1, &script, LONG)).await;
    recorded(rig.ask(1, &script, LONG)).await;
    let third = recorded(rig.ask(1, &script, LONG)).await;

    assert!(matches!(first.result.outcome, GateOutcome::Failed { .. }), "{first:?}");
    assert_eq!(runs(&count), 3, "every gate must run");
    assert_eq!(third.result.outcome, GateOutcome::Passed);
    assert_eq!(rig.saved_record(1), third);
}

#[tokio::test]
async fn gates_refused_by_the_busy_lock_three_times_on_a_commit_all_run() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    rig.worktree(1);
    rig.start();
    let count = rig.home.root().join("count");
    let script = exiting_in_turn(&count, &[75, 75, 75]);

    let mut answers = Vec::new();
    for _ in 0..3 {
        answers.push(recorded(rig.ask(1, &script, LONG)).await);
    }

    assert_eq!(runs(&count), 3, "no gate may be answered without running");
    for answer in &answers {
        assert_eq!(
            answer.result.outcome,
            GateOutcome::Failed {
                exit_code: NonZeroI32::new(75).unwrap()
            }
        );
        assert!(!told(answer).contains("not run again"), "{}", told(answer));
    }
    assert_eq!(rig.saved_record(1), answers[2]);
}

#[tokio::test]
async fn a_refusal_by_the_busy_lock_between_two_failures_does_not_reset_or_add_to_their_count() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    rig.worktree(1);
    rig.start();
    let count = rig.home.root().join("count");
    let script = exiting_in_turn(&count, &[1, 75, 1]);

    recorded(rig.ask(1, &script, LONG)).await;
    recorded(rig.ask(1, &script, LONG)).await;
    let third = recorded(rig.ask(1, &script, LONG)).await;
    let fourth = recorded(rig.ask(1, &script, LONG)).await;

    assert_eq!(runs(&count), 3, "the fourth gate must not run");
    assert_eq!(
        third.result.outcome,
        GateOutcome::Failed {
            exit_code: NonZeroI32::new(1).unwrap()
        }
    );
    assert!(!told(&third).contains("not run again"), "{}", told(&third));
    let note = told(&fourth);
    assert!(
        note.lines().last().unwrap().contains("failed 2 times in a row"),
        "the third gate was the second failure: {note}"
    );
    assert_eq!(fourth.result.finished_at, third.result.finished_at);
}

/// Waits, polling, until `path` exists.
async fn exists_eventually(path: &Path) {
    let deadline = Instant::now() + PATIENCE;
    while !path.exists() {
        assert!(Instant::now() < deadline, "timed out waiting for {}", path.display());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_gate_command_is_told_to_wait_in_line_for_the_machine_test_lock() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    rig.start();

    let record = recorded(rig.ask(1, "test \"${TEST_LOCK_WAIT-unset}\" = 1", LONG)).await;

    assert_eq!(record.result.outcome, GateOutcome::Passed, "{}", told(&record));
}

#[tokio::test]
async fn a_gate_that_finds_the_machine_test_lock_held_waits_for_it_and_runs_instead_of_being_refused() {
    let mut rig = Rig::new().await;
    // This fixture writes its test lock outside the verification checkout.
    rig.without_sandbox();
    rig.worktree(1);
    rig.start();
    let lock = rig.home.root().join("test.lck");
    let held = rig.home.root().join("held");
    let mut holder = Command::new("flock")
        .arg(&lock)
        .args(["sh", "-c", &format!("touch {held:?}; sleep 2")])
        .spawn()
        .unwrap();
    exists_eventually(&held).await;
    let test_lock = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/test-lock.sh");
    let ran = rig.home.root().join("ran");
    // The lock of the machine is replaced by the test's own file; a test run inside the gate's own lock is undone.
    let script =
        format!("env -u TEST_LOCK_HELD -u GATE_WAIT TEST_LOCK_FILE={lock:?} {test_lock:?} label touch {ran:?}");

    let record = recorded(rig.ask(1, &script, LONG)).await;
    holder.wait().unwrap();

    assert_eq!(record.result.outcome, GateOutcome::Passed, "{}", told(&record));
    assert!(ran.exists(), "the gate's command must run once the lock is free");
}

#[tokio::test]
async fn a_process_the_test_run_of_a_gate_leaves_behind_in_a_group_of_its_own_does_not_keep_the_machine_test_lock() {
    let mut rig = Rig::new().await;
    // This fixture writes its test lock and PID outside the verification checkout.
    rig.without_sandbox();
    rig.worktree(1);
    rig.start();
    let lock = rig.home.root().join("test.lck");
    let pid_file = rig.home.root().join("left.pid");
    let test_lock = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/test-lock.sh");
    // What a test that dies before its cleanup leaves: a process in a session and group of its own, still running.
    let left = format!("setsid sh -c 'echo $$ > {pid_file:?}; exec sleep 30' < /dev/null > /dev/null 2>&1 &");
    let script =
        format!("env -u TEST_LOCK_HELD -u GATE_WAIT TEST_LOCK_FILE={lock:?} {test_lock:?} label sh -c {left:?}");

    let record = recorded(rig.ask(1, &script, LONG)).await;
    exists_eventually(&pid_file).await;
    let free = Command::new("flock")
        .args(["-n"])
        .arg(&lock)
        .arg("true")
        .status()
        .unwrap();
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    Command::new("kill").arg(pid.trim()).status().unwrap();

    assert_eq!(record.result.outcome, GateOutcome::Passed, "{}", told(&record));
    assert!(free.success(), "the lock must be free once the gate is over");
}

// ---- a gate that waits in line for the machine test lock -----------------------------------------------------------

/// A gate script that marks its wait for the machine test lock in `$TEST_LOCK_MARK` (when the daemon gave one), sleeps
/// `wait` seconds, marks the lock held and then runs `then`.
fn waits_then(wait: u64, then: &str) -> String {
    format!(
        "if [ -n \"${{TEST_LOCK_MARK-}}\" ]; then printf 'waiting %s\\n' \"$(date +%s)\" > \"$TEST_LOCK_MARK\"; fi; sleep {wait}; if [ -n \"${{TEST_LOCK_MARK-}}\" ]; then printf 'held %s\\n' \"$(date +%s)\" > \"$TEST_LOCK_MARK\"; fi; {then}"
    )
}

#[tokio::test]
async fn a_gate_that_waits_in_line_for_the_machine_test_lock_is_not_stopped_by_its_own_timeout() {
    let rig = Rig::new().await;
    rig.worktree(1);
    let mut service = private_lock_service(&rig);
    // The gate waits three seconds for the lock — longer than its timeout — and then passes.
    let script = waits_then(3, "exit 0");
    let (job, answer) = rig.job(1, &script, Duration::from_secs(1));

    service.serve(job).await;
    let record = recorded(answer).await;

    assert_eq!(record.result.outcome, GateOutcome::Passed, "{}", told(&record));
}

#[tokio::test]
async fn a_gate_that_holds_the_machine_test_lock_is_stopped_at_its_timeout() {
    let mut rig = Rig::new().await;
    // This fixture writes its held mark outside the verification checkout.
    rig.without_sandbox();
    rig.worktree(1);
    rig.start();
    let held = rig.home.root().join("held");
    // The gate waits past its timeout for the lock, then holds it and keeps working: only the wait is not counted.
    let script = format!("{}; cp \"$TEST_LOCK_MARK\" {held:?}; sleep 30", waits_then(3, "true"));

    let record = recorded(rig.ask(1, &script, Duration::from_secs(1))).await;

    assert_eq!(record.result.outcome, GateOutcome::TimedOut);
    assert!(
        held.exists(),
        "the gate was stopped during its wait, before it held the lock"
    );
}

#[tokio::test]
async fn a_gate_that_waits_for_the_machine_test_lock_too_long_is_stopped_as_a_busy_lock() {
    use agent_core::config::Secrets;
    use agent_core::history::MaxTextBytes;
    use agent_core::log::{LogEvent, LogLevel};
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup, TracingReporter};
    use tracing_subscriber::layer::SubscriberExt;

    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    rig.worktree(1);
    let db = HistoryDb::open(&rig.home.history_file(), MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(rig.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
    let mut parts = rig.parts();
    parts.lock_wait_limit = Duration::from_secs(1);
    let mut service = Service::new(parts)
        .with_history(started.history.clone())
        .with_verification(rig.verify, probe_kernel());
    let count = rig.home.root().join("count");
    // Waits past the wait limit on its first run and passes on its second: the wait is not the commit's failure.
    let script = counted(
        &count,
        &format!(
            "if [ \"$(grep -c run {count:?})\" -le 1 ]; then printf 'waiting %s\\n' \"$(date +%s)\" > \"$TEST_LOCK_MARK\"; sleep 10; fi; exit 0"
        ),
    );

    let (first_job, first_answer) = rig.job(1, &script, LONG);
    tracing::instrument::WithSubscriber::with_subscriber(service.serve(first_job), dispatch).await;
    let first = recorded(first_answer).await;
    let (second_job, second_answer) = rig.job(1, &script, LONG);
    service.serve(second_job).await;
    let second = recorded(second_answer).await;
    started.writer.close().unwrap();

    assert_eq!(
        first.result.outcome,
        GateOutcome::Failed {
            exit_code: NonZeroI32::new(LOCK_BUSY_EXIT).unwrap()
        },
        "{}",
        told(&first)
    );
    assert_eq!(runs(&count), 2, "the gate must run again after a wait that ended it");
    assert_eq!(second.result.outcome, GateOutcome::Passed, "{}", told(&second));
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let rows: Vec<_> = logs
        .iter()
        .filter(|row| row.event() == LogEvent::GateLockWaitExpired)
        .collect();
    assert_eq!(rows.len(), 1, "{logs:?}");
    let row = rows[0];
    assert_eq!(row.level(), LogLevel::Warn);
    assert_eq!(row.team(), Some(&team_id(1)));
    assert_eq!(row.task(), Some(&task(1)));
    assert!(
        row.fields()
            .get("waited_ms")
            .and_then(serde_json::Value::as_u64)
            .is_some_and(|ms| ms >= 1000),
        "{row:?}"
    );
}

#[tokio::test]
async fn a_gate_that_writes_no_wait_mark_is_stopped_at_its_timeout() {
    let rig = Rig::new().await;
    rig.worktree(1);
    let mut service = private_lock_service(&rig);
    let started = Instant::now();
    let (job, answer) = rig.job(1, "sleep 30", Duration::from_millis(300));

    service.serve(job).await;
    let record = recorded(answer).await;

    assert_eq!(record.result.outcome, GateOutcome::TimedOut);
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "the gate was not stopped at its timeout"
    );
}

/// Builds a sandboxed [`Service`] bound to a private lock file inside `rig`'s temporary home.
fn private_lock_service(rig: &Rig) -> Service {
    let mut service = Service::new(rig.parts()).with_verification(rig.verify, probe_kernel());
    service.test_lock = rig.home.root().join("test.lck");
    service
}

#[tokio::test]
async fn a_gate_that_waits_five_seconds_then_works_one_second_passes_under_a_two_second_timeout() {
    let rig = Rig::new().await;
    rig.worktree(1);
    let mut service = private_lock_service(&rig);
    let script = waits_then(5, "sleep 1; exit 0");
    let (job, answer) = rig.job(1, &script, Duration::from_secs(2));

    service.serve(job).await;
    let record = recorded(answer).await;

    assert_eq!(record.result.outcome, GateOutcome::Passed, "{}", told(&record));
}

#[tokio::test]
async fn a_gate_with_an_oversized_wait_mark_is_not_paused_and_times_out() {
    let rig = Rig::new().await;
    rig.worktree(1);
    let mut service = private_lock_service(&rig);
    // An untrusted gate writing a large marker starting with `waiting ` must not pause the timeout or grow daemon memory.
    let script = "printf 'waiting 1\\n' > \"$TEST_LOCK_MARK\"; dd if=/dev/zero bs=1024 count=128 2>/dev/null | tr '\\0' 'x' >> \"$TEST_LOCK_MARK\"; sleep 3; exit 0";
    let (job, answer) = rig.job(1, script, Duration::from_secs(1));

    service.serve(job).await;
    let record = recorded(answer).await;

    assert_eq!(record.result.outcome, GateOutcome::TimedOut, "{}", told(&record));
}

#[tokio::test]
async fn a_gate_with_two_short_waits_separated_by_held_passes_above_the_single_stretch_limit() {
    let rig = Rig::new().await;
    rig.worktree(1);
    let mut parts = rig.parts();
    parts.lock_wait_limit = Duration::from_secs(3);
    let mut service = Service::new(parts).with_verification(rig.verify, probe_kernel());
    service.test_lock = rig.home.root().join("test.lck");
    // Two 2.5 s waits separated by 2.5 s of `held`: combined wait (5 s) exceeds the 3 s single-stretch limit.
    let script = "printf 'waiting %s\\n' \"$(date +%s)\" > \"$TEST_LOCK_MARK\"; sleep 2.5; printf 'held %s\\n' \"$(date +%s)\" > \"$TEST_LOCK_MARK\"; sleep 2.5; printf 'waiting %s\\n' \"$(date +%s)\" > \"$TEST_LOCK_MARK\"; sleep 2.5; printf 'held %s\\n' \"$(date +%s)\" > \"$TEST_LOCK_MARK\"; exit 0";
    let (job, answer) = rig.job(1, script, Duration::from_secs(15));

    service.serve(job).await;
    let record = recorded(answer).await;

    assert_eq!(record.result.outcome, GateOutcome::Passed, "{}", told(&record));
}

#[test]
fn timeout_tracker_credits_actual_elapsed_tick_and_transition_interval() {
    let started = Instant::now();
    let wall_start = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mut tracker = TimeoutTracker::new(started, Duration::from_secs(2), Duration::from_secs(60));

    // A delayed 5 s tick while continuously waiting must credit all 5 s to paused and not time out.
    assert_eq!(
        tracker.advance(
            started + Duration::from_secs(5),
            wall_start + Duration::from_secs(5),
            WaitMark::Waiting
        ),
        None
    );

    // Transition to `held` 1 s before the next 2 s tick: 1 s of the tick was waiting, leaving 1 s active (< 2 s).
    let held_at = wall_start + Duration::from_secs(6);
    assert_eq!(
        tracker.advance(
            started + Duration::from_secs(7),
            wall_start + Duration::from_secs(7),
            WaitMark::Held {
                changed_at: Some(held_at),
            },
        ),
        None
    );

    // One more second of active work reaches the 2 s timeout.
    assert_eq!(
        tracker.advance(
            started + Duration::from_secs(8),
            wall_start + Duration::from_secs(8),
            WaitMark::Held {
                changed_at: Some(held_at),
            },
        ),
        Some(Expired::Timeout)
    );
}

#[test]
fn a_failure_is_not_reused_after_an_answer() {
    let failed = GateOutcome::Failed {
        exit_code: std::num::NonZeroI32::new(1).expect("1 is not zero"),
    };
    let finished = crate::fixtures::at(100);
    let rows = [
        ("no answer: a failure is reused", failed, None, true),
        (
            "an answer before the failure: reused",
            failed,
            Some(crate::fixtures::at(50)),
            true,
        ),
        (
            "an answer at the moment the gate ended: run again",
            failed,
            Some(finished),
            false,
        ),
        (
            "an answer after the failure: run again",
            failed,
            Some(crate::fixtures::at(150)),
            false,
        ),
        (
            "a pass with an answer after it: reused",
            GateOutcome::Passed,
            Some(crate::fixtures::at(150)),
            true,
        ),
    ];
    for (what, outcome, answered_at, expected) in rows {
        assert_eq!(answer_allows_reuse(outcome, answered_at, finished), expected, "{what}");
    }
}

#[tokio::test]
async fn a_failure_after_an_answer_counts_from_one_again() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    rig.worktree(1);
    rig.start();
    let count = rig.home.root().join("count");
    let script = counted(&count, "echo tests failed; exit 3");

    // Two failures in a row: the commit has reached the reuse threshold.
    rig.clock.advance(time::Duration::seconds(1));
    recorded(rig.ask(1, &script, LONG)).await;
    rig.clock.advance(time::Duration::seconds(1));
    let second = recorded(rig.ask(1, &script, LONG)).await;
    assert_eq!(runs(&count), 2);
    assert_eq!(
        second.result.outcome,
        GateOutcome::Failed {
            exit_code: NonZeroI32::new(3).unwrap(),
        }
    );

    // The human answers a question of task 1.
    rig.clock.advance(time::Duration::seconds(1));
    let answer_time = Timestamp::now(&rig.clock).unwrap();
    let mut state = crate::fixtures::solo_state();
    let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
    let questions_file = abs(&rig.home.tasks_dir().join(task(1).as_str()).join("questions-1.md"));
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
    rig.store.save(&state).await.unwrap();

    // The first gate after the answer runs because of the answer, and resets the failure streak to 1.
    rig.clock.advance(time::Duration::seconds(1));
    recorded(rig.ask(1, &script, LONG)).await;
    assert_eq!(runs(&count), 3, "the gate after an answer must run again");

    // The second gate after the answer also runs because failures counted from 1 again.
    rig.clock.advance(time::Duration::seconds(1));
    let fourth = recorded(rig.ask(1, &script, LONG)).await;
    assert_eq!(
        runs(&count),
        4,
        "the second failure after the answer must run because failure streak started at 1"
    );

    // The third gate after the answer is reused because it failed twice in a row after the answer.
    rig.clock.advance(time::Duration::seconds(1));
    let fifth = recorded(rig.ask(1, &script, LONG)).await;
    assert_eq!(runs(&count), 4, "the fifth gate must not run");
    assert_eq!(fifth.result.finished_at, fourth.result.finished_at);
    let told = told(&fifth);
    let note = told.lines().last().unwrap();
    assert!(note.ends_with("once the human answers, the next gate runs."), "{told}");
}

#[tokio::test]
async fn an_unreadable_plan_refuses_the_gate_without_running_recording_or_forgetting_the_last_gate() {
    let rig = Rig::new().await;
    let tree = rig.worktree(1);
    // Plans are working notes, outside the commit whose gate may be reused.
    std::fs::write(
        PathBuf::from(git(&tree, &["rev-parse", "--path-format=absolute", "--git-common-dir"])).join("info/exclude"),
        ".agent/\n",
    )
    .unwrap();
    let mut service = Service::new(rig.parts());
    let (passed_job, _answer) = rig.job(1, "true", LONG);
    let passed = service.execute(&passed_job).await.unwrap();
    let saved = std::fs::read(rig.record_file(1)).unwrap();
    let last = service.last.get(&task(1)).unwrap();
    let last_before = (
        last.head.clone(),
        last.command.clone(),
        last.record.clone(),
        last.failures,
    );
    let next_log = service.next_log.clone();
    std::fs::create_dir(tree.join(".agent")).unwrap();
    std::fs::write(
        tree.join(".agent/plan.md"),
        "1. Work\n[>] 1.1 Fix\n    Files: /abs/path\n",
    )
    .unwrap();
    // The identical job must be refused even before a passed gate could be reused.
    let error = service
        .execute(&passed_job)
        .await
        .expect_err("an invalid plan must refuse reuse");
    let GateError::PlanUnreadable { error: ref parser } = error else {
        panic!("expected a plan refusal: {error:?}");
    };
    assert!(matches!(parser, agent_core::plan::PlanError::BadFile { line, .. } if line.get() == 3));
    assert_eq!(
        error.failure().message,
        format!(
            "the gate is refused: .agent/plan.md does not read — {parser}. Fix the plan so it parses, then run agent gate again."
        )
    );
    assert_eq!(service.next_log, next_log);
    assert_eq!(std::fs::read(rig.record_file(1)).unwrap(), saved);
    let last = service.last.get(&task(1)).unwrap();
    assert_eq!(
        (
            last.head.clone(),
            last.command.clone(),
            last.record.clone(),
            last.failures
        ),
        last_before
    );
    assert_eq!(passed, rig.saved_record(1));

    let marker = rig.home.root().join("ran");
    let (job, _answer) = rig.job(1, &format!("touch {marker:?}"), LONG);
    std::fs::remove_file(rig.record_file(1)).unwrap();
    let error = service
        .execute(&job)
        .await
        .expect_err("an invalid plan must refuse a new command");
    assert!(matches!(error, GateError::PlanUnreadable { .. }));
    assert_eq!(error.failure().kind, FailureKind::Refused);
    assert!(error.to_string().contains("line 3"), "{error}");
    assert!(!marker.exists());
    assert!(!rig.record_file(1).exists());
    assert_eq!(service.next_log, next_log);
}

#[tokio::test]
async fn removing_or_repairing_an_unreadable_plan_allows_the_gate_to_run_and_be_recorded() {
    for replacement in [None, Some("1. Work\n[x] 1.1 Fix\n    Files: README.md\n")] {
        let mut rig = Rig::new().await;
        // The execution marker must survive outside the removed verification checkout.
        rig.without_sandbox();
        let tree = rig.worktree(1);
        std::fs::write(
            PathBuf::from(git(&tree, &["rev-parse", "--path-format=absolute", "--git-common-dir"]))
                .join("info/exclude"),
            ".agent/\n",
        )
        .unwrap();
        std::fs::create_dir(tree.join(".agent")).unwrap();
        let plan = tree.join(".agent/plan.md");
        std::fs::write(&plan, "1. Work\n[>] 1.1 Fix\n    Files: /abs/path\n").unwrap();
        let marker = rig.home.root().join("ran");
        let mut service = Service::new(rig.parts()).with_verification(rig.verify, probe_kernel());
        let (job, _answer) = rig.job(1, &format!("touch {marker:?}"), LONG);
        let error = service
            .execute(&job)
            .await
            .expect_err("the broken plan refuses the first gate");
        assert!(matches!(error, GateError::PlanUnreadable { .. }));
        match replacement {
            None => std::fs::remove_file(&plan).unwrap(),
            Some(text) => std::fs::write(&plan, text).unwrap(),
        }
        let record = service.execute(&job).await.unwrap();
        assert!(marker.exists());
        assert_eq!(record.result.outcome, GateOutcome::Passed);
        assert_eq!(record.tree, GateTree::Clean);
        assert_eq!(rig.saved_record(1), record);
    }
}

#[tokio::test]
async fn an_unreadable_plan_file_warns_but_the_gate_still_runs_and_is_recorded() {
    use agent_core::config::Secrets;
    use agent_core::history::MaxTextBytes;
    use agent_core::log::LogLevel;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup, TracingReporter};
    use tracing_subscriber::layer::SubscriberExt;

    let mut rig = Rig::new().await;
    // The execution marker must survive outside the removed verification checkout.
    rig.without_sandbox();
    let tree = rig.worktree(1);
    std::fs::write(
        PathBuf::from(git(&tree, &["rev-parse", "--path-format=absolute", "--git-common-dir"])).join("info/exclude"),
        ".agent/\n",
    )
    .unwrap();
    // A directory at the plan's path makes reading fail independently of permissions.
    std::fs::create_dir_all(tree.join(".agent/plan.md")).unwrap();
    let marker = rig.home.root().join("ran");
    let (job, answer) = rig.job(1, &format!("touch {marker:?}"), LONG);
    let db = HistoryDb::open(&rig.home.history_file(), MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(rig.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
    let mut service = Service::new(rig.parts())
        .with_verification(rig.verify, probe_kernel())
        .with_history(started.history.clone());

    tracing::instrument::WithSubscriber::with_subscriber(service.serve(job), dispatch).await;
    let record = recorded(answer).await;
    started.writer.close().unwrap();

    assert!(marker.exists());
    assert_eq!(record.result.outcome, GateOutcome::Passed);
    assert_eq!(rig.saved_record(1), record);
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let warnings: Vec<_> = logs.iter().filter(|row| row.level() == LogLevel::Warn).collect();
    assert_eq!(warnings.len(), 1, "{logs:?}");
    assert_eq!(warnings[0].task(), Some(&task(1)));
    assert!(
        warnings[0]
            .fields()
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap()
            .contains("plan.md")
    );
}

#[tokio::test]
async fn verification_gate_ignores_live_artifacts_confines_writes_and_removes_its_checkout() {
    let mut rig = Rig::new().await;
    let live = rig.worktree(1);
    std::fs::write(live.join(".gitignore"), "target/\n").expect("ignore build artifacts");
    git(&live, &["add", ".gitignore"]);
    git(&live, &["commit", "-qm", "Ignore build artifacts"]);
    let judged = git(&live, &["rev-parse", "HEAD"]);
    std::fs::create_dir(live.join("target")).expect("live target");
    std::fs::write(live.join("target/poison"), "not committed").expect("ignored poison");
    let executable = std::env::current_exe().expect("test executable");
    rig.agent_binary_dir = abs(executable.parent().expect("deps").parent().expect("binary directory"));
    let task_escape = rig.home.task_dir(&task(1)).join("escape");
    let home_escape = rig.home.root().join("escape");
    let script = format!(
        "test ! -e target/poison || exit 37; \
         if printf bad > {task_escape:?}; then exit 38; fi; \
         if printf bad > {home_escape:?}; then exit 39; fi; \
         printf 'checkout=%s\\n' \"$PWD\"; cat README.md"
    );
    let (job, _answer) = rig.job(1, &script, LONG);
    let mut service = Service::new(rig.parts());
    let worktrees_before = git(&live, &["worktree", "list", "--porcelain"])
        .matches("worktree ")
        .count();
    let result = service.execute(&job).await;
    let supported = match agent_runtime::sandbox::probe_kernel() {
        agent_runtime::sandbox::KernelSupport::UnsupportedOs | agent_runtime::sandbox::KernelSupport::NoLandlock => {
            false
        }
        agent_runtime::sandbox::KernelSupport::Landlock(capabilities) => capabilities.fs_write,
    };
    if !supported {
        assert_eq!(
            result.expect_err("mandatory sandbox refusal").failure().kind,
            FailureKind::Refused
        );
        assert!(!rig.record_file(1).exists());
        return;
    }
    let record = result.expect("isolated verification");
    assert_eq!(record.result.outcome, GateOutcome::Passed);
    assert_eq!(record.result.head.as_str(), judged);
    assert_eq!(record.tree, GateTree::Clean);
    assert_eq!(rig.saved_record(1), record);
    let root = rig.home.root().join("verify").join(task(1).as_str());
    let log = std::fs::read_to_string(record.result.log.as_path()).expect("daemon-captured output");
    let checkout = log
        .lines()
        .find_map(|line| line.strip_prefix("checkout="))
        .expect("checkout location");
    assert!(Path::new(checkout).starts_with(&root));
    assert!(!Path::new(checkout).exists());
    assert!(!task_escape.exists());
    assert!(!home_escape.exists());
    assert_eq!(
        std::fs::read_to_string(live.join("target/poison")).expect("live artifact"),
        "not committed"
    );
    assert_eq!(
        git(&live, &["worktree", "list", "--porcelain"])
            .matches("worktree ")
            .count(),
        worktrees_before
    );
}

#[tokio::test]
async fn verification_gate_refuses_a_kernel_without_landlock_before_starting_the_command() {
    let rig = Rig::new().await;
    rig.worktree(1);
    let marker = rig.home.root().join("must-not-start");
    let (job, _answer) = rig.job(1, &format!("printf ran > {marker:?}"), LONG);
    let mut service = Service::new(rig.parts())
        .with_verification(Verify::default(), agent_runtime::sandbox::KernelSupport::NoLandlock);
    let result = service.execute(&job).await;
    let error = result.expect_err("sandbox unavailable");
    assert!(matches!(
        error,
        GateError::Verification {
            source: agent_runtime::verification::VerificationError::SandboxUnavailable { .. }
        }
    ));
    assert_eq!(error.failure().kind, FailureKind::Refused);
    assert!(!marker.exists());
    assert!(!rig.record_file(1).exists());
}

#[tokio::test]
async fn a_gate_refused_for_a_kernel_without_landlock_logs_sandbox_unavailable_with_its_task() {
    use agent_core::config::Secrets;
    use agent_core::history::MaxTextBytes;
    use agent_core::log::LogLevel;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup, TracingReporter};
    use tracing_subscriber::layer::SubscriberExt;

    let rig = Rig::new().await;
    rig.worktree(1);
    let (job, _answer) = rig.job(1, "true", LONG);
    let db = HistoryDb::open(&rig.home.history_file(), MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(rig.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
    let mut service = Service::new(rig.parts())
        .with_verification(Verify::default(), agent_runtime::sandbox::KernelSupport::NoLandlock)
        .with_history(started.history.clone());

    tracing::instrument::WithSubscriber::with_subscriber(service.serve(job), dispatch).await;
    started.writer.close().unwrap();

    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let refusals: Vec<_> = logs
        .iter()
        .filter(|row| row.event() == LogEvent::SandboxUnavailable)
        .collect();
    assert_eq!(refusals.len(), 1, "one sandbox_unavailable event per refused gate");
    let row = refusals[0];
    assert_eq!(row.level(), LogLevel::Error);
    assert_eq!(row.task(), Some(&task(1)));
    assert_eq!(
        row.fields().get("cause").and_then(serde_json::Value::as_str),
        Some("sandbox_unavailable")
    );
}

#[tokio::test]
async fn verification_gate_human_opt_out_still_uses_a_detached_checkout_on_an_unsupported_kernel() {
    let rig = Rig::new().await;
    let live = rig.worktree(1);
    let config = agent_core::config::Config::from_toml_str(
        "[agents.codex]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex\"]\n[verify]\nsandbox = false\n",
    )
    .expect("human opt-out");
    let script = format!("test \"$PWD\" != {live:?}; git symbolic-ref -q HEAD && exit 41; exit 0");
    let (job, _answer) = rig.job(1, &script, LONG);
    let mut service = Service::new(rig.parts())
        .with_verification(*config.verify(), agent_runtime::sandbox::KernelSupport::NoLandlock);
    let record = service.execute(&job).await.expect("explicit opt-out");
    assert_eq!(record.result.outcome, GateOutcome::Passed);
    assert_eq!(record.tree, GateTree::Clean);
    assert_eq!(record.result.head.as_str(), git(&live, &["rev-parse", "HEAD"]));
}

#[tokio::test]
async fn verification_gate_keeps_command_output_and_exit_one_without_wrapper_diagnostics() {
    let rig = Rig::new().await;
    rig.worktree(1);
    let (job, _answer) = rig.job(
        1,
        "test -z \"${AGENT_VERIFY_DIAGNOSTICS+x}\" || exit 42; printf 'sandbox: command output\\n'; exit 1",
        LONG,
    );
    let mut service = Service::new(rig.parts());
    let result = service.execute(&job).await;
    if !matches!(probe_kernel(), KernelSupport::Landlock(capabilities) if capabilities.fs_write) {
        assert!(matches!(
            result,
            Err(GateError::Verification {
                source: VerificationError::SandboxUnavailable { .. }
            })
        ));
        return;
    }
    let record = result.expect("sandboxed command");
    assert_eq!(
        record.result.outcome,
        GateOutcome::Failed {
            exit_code: NonZeroI32::new(1).unwrap()
        }
    );
    assert_eq!(
        std::fs::read_to_string(record.result.log.as_path()).unwrap(),
        "sandbox: command output\n"
    );
}

#[tokio::test]
async fn a_reused_gate_whose_earlier_verification_metadata_is_unreadable_fails_as_internal() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let (job, _answer) = rig.job(1, "true", LONG);
    let mut service = Service::new(rig.parts()).with_verification(rig.verify, probe_kernel());
    let first = service.execute(&job).await.expect("first gate");
    let companion = first.result.log.as_path().with_extension("verification.json");
    std::fs::remove_file(&companion).unwrap();
    // A directory where the companion file is expected: reading it fails for the daemon's own record.
    std::fs::create_dir(&companion).unwrap();
    let error = service.execute(&job).await.expect_err("the metadata cannot be read");
    assert!(matches!(&error, GateError::ReadMetadata { path, .. } if *path == companion));
    assert_eq!(error.failure().kind, FailureKind::Internal);
}

#[tokio::test]
async fn verification_gate_companion_binds_the_original_mode_and_commit_even_when_reused() {
    for sandbox in [true, false] {
        let mut rig = Rig::new().await;
        if !sandbox {
            rig.without_sandbox();
        }
        let live = rig.worktree(1);
        let (job, _answer) = rig.job(1, "true", LONG);
        let mut service = Service::new(rig.parts()).with_verification(rig.verify, probe_kernel());
        let result = service.execute(&job).await;
        if sandbox && !matches!(probe_kernel(), KernelSupport::Landlock(capabilities) if capabilities.fs_write) {
            assert!(matches!(
                result,
                Err(GateError::Verification {
                    source: VerificationError::SandboxUnavailable { .. }
                })
            ));
            continue;
        }
        let first = result.expect("verification record");
        let companion = first.result.log.as_path().with_extension("verification.json");
        assert!(companion.is_file(), "verification metadata must be persisted");
        let expected = serde_json::json!({
            "head": git(&live, &["rev-parse", "HEAD"]),
            "sandbox": if sandbox { "writes" } else { "off" }
        });
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&std::fs::read(&companion).unwrap()).unwrap(),
            expected
        );
        rig.without_sandbox();
        service.verify = rig.verify;
        let reused = service.execute(&job).await.expect("reused gate");
        let companion = reused.result.log.as_path().with_extension("verification.json");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&std::fs::read(&companion).unwrap()).unwrap(),
            expected
        );
    }
}

#[tokio::test]
async fn verification_gate_keeps_its_sources_and_record_when_the_live_worktree_changes_mid_gate() {
    for commit_change in [false, true] {
        let mut rig = Rig::new().await;
        let live = rig.worktree(1);
        let judged = git(&live, &["rev-parse", "HEAD"]);
        rig.start();
        let answer = rig.ask(
            1,
            "mkfifo release; printf 'ready=%s\\n' \"$PWD\"; read release < release; rm release; test \"$(cat README.md)\" = 'task 1'",
            LONG,
        );
        let log = rig.home.gate_log(&task(1), std::num::NonZeroU32::new(1).unwrap());
        if !matches!(probe_kernel(), KernelSupport::Landlock(capabilities) if capabilities.fs_write) {
            assert_eq!(answer.await.unwrap().unwrap_err().kind, FailureKind::Refused);
            rig.shutdown.cancel();
            rig.service.take().unwrap().await.unwrap();
            continue;
        }
        eventually("gate readiness in captured output", || {
            match std::fs::read_to_string(&log) {
                Ok(text) => text.starts_with("ready="),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) => panic!("cannot read gate readiness: {error}"),
            }
        })
        .await;
        let output = std::fs::read_to_string(&log).unwrap();
        let checkout = Path::new(output.trim().strip_prefix("ready=").unwrap());
        std::fs::write(live.join("README.md"), "changed during verification\n").unwrap();
        if commit_change {
            git(&live, &["add", "README.md"]);
            git(&live, &["commit", "-qm", "Live change during gate"]);
        }
        std::fs::write(checkout.join("release"), "continue\n").unwrap();
        let record = recorded(answer).await;
        rig.shutdown.cancel();
        rig.service.take().unwrap().await.unwrap();
        assert_eq!(record.result.outcome, GateOutcome::Passed);
        assert_eq!(record.result.head.as_str(), judged);
        assert_eq!(rig.saved_record(1), record);
        assert_eq!(
            std::fs::read_to_string(live.join("README.md")).unwrap(),
            "changed during verification\n"
        );
        assert_eq!(git(&live, &["rev-parse", "HEAD"]) == judged, !commit_change);
        assert!(!checkout.exists());
    }
}

#[tokio::test]
async fn verification_gate_excludes_files_present_only_in_an_uncommitted_merge() {
    let rig = Rig::new().await;
    let live = rig.worktree(1);
    let judged = git(&live, &["rev-parse", "HEAD"]);
    git(&live, &["switch", "-q", "-c", "side"]);
    std::fs::write(live.join("merge-only"), "uncommitted merge\n").unwrap();
    git(&live, &["add", "merge-only"]);
    git(&live, &["commit", "-qm", "Side"]);
    git(&live, &["switch", "-q", "main"]);
    git(&live, &["merge", "-q", "--no-commit", "--no-ff", "side"]);
    let merge_before = git(&live, &["rev-parse", "MERGE_HEAD"]);
    let (job, _answer) = rig.job(1, "test ! -e merge-only", LONG);
    let mut service = Service::new(rig.parts());
    let result = service.execute(&job).await;
    if !matches!(probe_kernel(), KernelSupport::Landlock(capabilities) if capabilities.fs_write) {
        assert!(matches!(
            result,
            Err(GateError::Verification {
                source: VerificationError::SandboxUnavailable { .. }
            })
        ));
        return;
    }
    let record = result.unwrap();
    assert_eq!(record.result.outcome, GateOutcome::Passed);
    assert_eq!(record.result.head.as_str(), judged);
    assert_eq!(record.tree, GateTree::NotClean);
    assert!(!record.counts_as_pass());
    assert_eq!(git(&live, &["rev-parse", "MERGE_HEAD"]), merge_before);
    assert_eq!(
        std::fs::read_to_string(live.join("merge-only")).unwrap(),
        "uncommitted merge\n"
    );
}

#[tokio::test]
async fn verification_gate_records_its_mode_in_the_companion_and_daemon_history_without_polluting_output() {
    use agent_core::config::Secrets;
    use agent_core::history::MaxTextBytes;
    use agent_core::log::LogLevel;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup, TracingReporter};
    use tracing_subscriber::layer::SubscriberExt;

    let rig = Rig::new().await;
    rig.worktree(1);
    let (job, _answer) = rig.job(1, "printf gate-output", LONG);
    let db = HistoryDb::open(&rig.home.history_file(), MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(rig.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
    let mut service = Service::new(rig.parts()).with_history(started.history.clone());
    let result = tracing::instrument::WithSubscriber::with_subscriber(service.execute(&job), dispatch).await;
    started.writer.close().unwrap();
    if !matches!(probe_kernel(), KernelSupport::Landlock(capabilities) if capabilities.fs_write) {
        assert!(matches!(
            result,
            Err(GateError::Verification {
                source: VerificationError::SandboxUnavailable { .. }
            })
        ));
        return;
    }
    let record = result.unwrap();
    assert_eq!(record.result.outcome, GateOutcome::Passed);
    assert_eq!(
        std::fs::read_to_string(record.result.log.as_path()).unwrap(),
        "gate-output"
    );
    let metadata: serde_json::Value = serde_json::from_slice(
        &std::fs::read(record.result.log.as_path().with_extension("verification.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        metadata,
        serde_json::json!({"head": record.result.head.as_str(), "sandbox": "writes"})
    );
    let rows = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let applied: Vec<_> = rows
        .iter()
        .filter(|row| row.event() == LogEvent::SandboxApplied)
        .collect();
    assert_eq!(applied.len(), 1, "{rows:?}");
    assert_eq!(applied[0].task(), Some(&task(1)));
    assert_eq!(applied[0].fields().get("mode"), Some(&serde_json::json!("writes")));
    assert_eq!(
        applied[0].fields().get("head"),
        Some(&serde_json::json!(record.result.head.as_str()))
    );
}

/// A tiny nextest listing executable; no fixture builds this workspace.
fn census_cargo(rig: &mut Rig) {
    use std::os::unix::fs::PermissionsExt;
    let bin = rig.home.root().join("census-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let cargo = bin.join("cargo");
    std::fs::write(
        &cargo,
        r#"#!/bin/sh
set -eu
[ "$*" = 'nextest list --workspace --all-features --locked --ignore-default-filter --message-format json' ]
cat census.json
"#,
    )
    .unwrap();
    std::fs::set_permissions(cargo, std::fs::Permissions::from_mode(0o700)).unwrap();
    rig.agent_path.insert(0, abs(&bin));
}

#[tokio::test]
async fn census_checks_captured_gate_counts_and_off_preserves_existing_behavior() {
    for (mode, script, expected) in [
        (
            "nextest",
            "printf 'Summary [0.1s] 1 tests run: 1 passed, 1 skipped\n'",
            serde_json::json!({"kind":"test_census_mismatch","listed":2,"ran":1,"skipped":1}),
        ),
        (
            "nextest",
            "printf 'Summary [0.1s] 2 tests run: 2 passed, 1 skipped\n'",
            serde_json::json!({"kind":"passed"}),
        ),
        (
            "nextest",
            "true",
            serde_json::json!({"kind":"test_census_mismatch","listed":2,"ran":null,"skipped":null}),
        ),
        (
            "nextest",
            "printf 'Summary [0.1s] 2 tests run: 2 passed, 1 skipped\nSummary [0.1s] 2 tests run: 2 passed, 1 skipped\n'",
            serde_json::json!({"kind":"test_census_mismatch","listed":2,"ran":null,"skipped":null}),
        ),
        (
            "off",
            "printf 'Summary [0.1s] 1 tests run: 1 passed, 1 skipped\n'",
            serde_json::json!({"kind":"passed"}),
        ),
    ] {
        let mut rig = Rig::new().await;
        let config = agent_core::config::Config::from_toml_str(&format!(
            "[agents.codex]\ncli='codex'\n[tiers]\nnormal=['codex']\n[verify]\nsandbox=false\ncensus='{mode}'\n"
        ))
        .unwrap();
        rig.verify = *config.verify();
        census_cargo(&mut rig);
        let worktree = rig.worktree(1);
        std::fs::write(worktree.join("census.json"), r#"{"rust-suites":{"fixture":{"testcases":{"a":{"ignored":false},"b":{"ignored":false},"ignored":{"ignored":true}}}}}"#).unwrap();
        git(&worktree, &["add", "census.json"]);
        git(&worktree, &["commit", "-qm", "Add census fixture"]);
        rig.start();
        let record = recorded(rig.ask(1, script, LONG)).await;
        assert_eq!(
            serde_json::to_value(record.result.outcome).unwrap(),
            expected,
            "mode {mode}, script {script}"
        );
    }
}

#[tokio::test]
async fn census_listing_failure_preserves_a_failed_gate_and_refuses_a_passing_gate() {
    for exit in [7, 0] {
        let mut rig = Rig::new().await;
        let config = agent_core::config::Config::from_toml_str(
            "[agents.codex]\ncli='codex'\n[tiers]\nnormal=['codex']\n[verify]\nsandbox=false\ncensus='nextest'\n",
        )
        .unwrap();
        rig.verify = *config.verify();
        census_cargo(&mut rig);
        rig.worktree(1);
        let mut service = Service::new(rig.parts()).with_verification(rig.verify, probe_kernel());
        // A listing after the gate would succeed; the pristine checkout has no census.json.
        let script = format!(
            r#"printf '%s' '{{"rust-suites":{{}}}}' > census.json
printf 'gate command ran\n'
exit {exit}"#
        );
        let (job, _answer) = rig.job(1, &script, LONG);
        let result = service.execute(&job).await;
        let log = std::fs::read_to_string(rig.home.gate_log(&task(1), NonZeroU32::MIN)).unwrap();
        assert!(
            log.contains("gate command ran"),
            "the gate must run after the listing fails"
        );
        if exit == 0 {
            assert!(matches!(result, Err(GateError::CensusCommand { .. })));
            assert!(!rig.record_file(1).exists());
        } else {
            let record = result.expect("the failed gate must be recorded despite the listing failure");
            assert_eq!(
                record.result.outcome,
                GateOutcome::Failed {
                    exit_code: std::num::NonZeroI32::new(exit).unwrap()
                }
            );
            assert_eq!(rig.saved_record(1), record);
        }
    }
}

/// A nextest listing that prints more than the capture keeps, so its output is refused.
fn census_cargo_flooding(rig: &mut Rig) {
    use std::os::unix::fs::PermissionsExt;
    let bin = rig.home.root().join("census-flood-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let cargo = bin.join("cargo");
    std::fs::write(&cargo, "#!/bin/sh\nhead -c 16777217 /dev/zero\n").unwrap();
    std::fs::set_permissions(cargo, std::fs::Permissions::from_mode(0o700)).unwrap();
    rig.agent_path.insert(0, abs(&bin));
}

#[tokio::test]
async fn a_census_listing_that_is_refused_stops_the_gate_before_it_runs() {
    let mut rig = Rig::new().await;
    let config = agent_core::config::Config::from_toml_str(
        "[agents.codex]\ncli='codex'\n[tiers]\nnormal=['codex']\n[verify]\nsandbox=false\ncensus='nextest'\n",
    )
    .unwrap();
    rig.verify = *config.verify();
    census_cargo_flooding(&mut rig);
    rig.worktree(1);
    let mut service = Service::new(rig.parts()).with_verification(rig.verify, probe_kernel());
    // The gate fails, which is the case where a refused listing used to be recorded as a plain failure.
    let (job, _answer) = rig.job(1, "exit 7", LONG);
    let result = service.execute(&job).await;
    assert!(
        matches!(result, Err(GateError::OutputLimit)),
        "a refused listing must stop the gate with its own error"
    );
    assert!(!rig.record_file(1).exists(), "no gate record for a refused listing");
}

#[tokio::test]
async fn census_rejects_a_run_that_omits_a_default_filtered_binary() {
    use std::os::unix::fs::PermissionsExt;

    let mut rig = Rig::new().await;
    let config = agent_core::config::Config::from_toml_str(
        "[agents.codex]\ncli='codex'\n[tiers]\nnormal=['codex']\n[verify]\nsandbox=false\ncensus='nextest'\n",
    )
    .unwrap();
    rig.verify = *config.verify();
    let bin = rig.home.root().join("filter-cargo");
    std::fs::create_dir(&bin).unwrap();
    let cargo = bin.join("cargo");
    std::fs::write(
        &cargo,
        r#"#!/bin/sh
set -eu
[ -f .config/nextest.toml ]
case " $* " in
    *' --ignore-default-filter '*) cat census-full.json ;;
    *) cat census-filtered.json ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(cargo, std::fs::Permissions::from_mode(0o700)).unwrap();
    rig.agent_path.insert(0, abs(&bin));
    let worktree = rig.worktree(1);
    std::fs::create_dir(worktree.join(".config")).unwrap();
    std::fs::write(
        worktree.join(".config/nextest.toml"),
        "[profile.default]\ndefault-filter = 'not binary(hidden)'\n",
    )
    .unwrap();
    std::fs::write(worktree.join("census-filtered.json"), r#"{"rust-suites":{"visible":{"status":"listed","testcases":{"one":{"ignored":false}}},"hidden":{"status":"skipped-default-filter","testcases":{}}}}"#).unwrap();
    std::fs::write(worktree.join("census-full.json"), r#"{"rust-suites":{"visible":{"status":"listed","testcases":{"one":{"ignored":false}}},"hidden":{"status":"listed","testcases":{"one":{"ignored":false}}}}}"#).unwrap();
    git(
        &worktree,
        &[
            "add",
            ".config/nextest.toml",
            "census-filtered.json",
            "census-full.json",
        ],
    );
    git(&worktree, &["commit", "-qm", "Configure a default-filtered binary"]);
    rig.start();
    let record = recorded(rig.ask(1, "printf 'Summary [0.1s] 1 test run: 1 passed, 1 skipped\n'", LONG)).await;
    assert_eq!(
        record.result.outcome,
        GateOutcome::TestCensusMismatch {
            listed: 2,
            ran: Some(1),
            skipped: Some(1)
        }
    );
}

/// A tiny nextest listing executable that also counts its runs in `counter`, so a test can tell how often it listed.
fn census_counting_cargo(rig: &mut Rig, counter: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let bin = rig.home.root().join("census-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let cargo = bin.join("cargo");
    std::fs::write(
        &cargo,
        format!(
            r#"#!/bin/sh
set -eu
[ "$*" = 'nextest list --workspace --all-features --locked --ignore-default-filter --message-format json' ]
echo listed >> '{}'
cat census.json
"#,
            counter.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(cargo, std::fs::Permissions::from_mode(0o700)).unwrap();
    rig.agent_path.insert(0, abs(&bin));
}

#[tokio::test]
async fn a_census_listing_of_a_commit_is_cached_and_listed_once() {
    let mut rig = Rig::new().await;
    let config = agent_core::config::Config::from_toml_str(
        "[agents.codex]\ncli='codex'\n[tiers]\nnormal=['codex']\n[verify]\nsandbox=false\ncensus='nextest'\n",
    )
    .unwrap();
    rig.verify = *config.verify();
    let counter = rig.home.root().join("listings");
    census_counting_cargo(&mut rig, &counter);
    let worktree = rig.worktree(1);
    std::fs::write(
        worktree.join("census.json"),
        r#"{"rust-suites":{"fixture":{"testcases":{"a":{"ignored":false},"b":{"ignored":false},"ignored":{"ignored":true}}}}}"#,
    )
    .unwrap();
    git(&worktree, &["add", "census.json"]);
    git(&worktree, &["commit", "-qm", "Add census fixture"]);
    let head = agent_core::state::CommitId::from_str(git(&worktree, &["rev-parse", "HEAD"]).trim()).unwrap();
    let (_gates, waiting) = GateQueue::new();
    let (census, census_waiting) = CensusQueue::new();
    let shutdown = CancellationToken::new();
    let configuration = GateConfiguration {
        build: Build::default(),
        verify: rig.verify,
    };
    let service = tokio::spawn(run_configured_with_census(
        waiting,
        census_waiting,
        rig.parts(),
        History::disabled(),
        configuration,
        shutdown.clone(),
    ));

    let first = census
        .list(abs(&worktree), head.clone(), CancellationToken::new())
        .await
        .unwrap();
    let second = census
        .list(abs(&worktree), head.clone(), CancellationToken::new())
        .await
        .unwrap();

    shutdown.cancel();
    service.await.unwrap();
    assert_eq!(first, second);
    assert_eq!(first.runnable_count(), 2);
    assert_eq!(std::fs::read_to_string(&counter).unwrap().lines().count(), 1);
    let cache = rig
        .home
        .root()
        .join("verify")
        .join("census")
        .join(format!("{}.json", head.as_str()));
    assert!(cache.exists(), "{}", cache.display());
}

/// A fake nextest executable whose output stays inside the daemon's captured pipes.
fn census_script(rig: &mut Rig, script: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = rig.home.root().join("census-bin");
    std::fs::create_dir_all(&bin).unwrap();
    let cargo = bin.join("cargo");
    std::fs::write(&cargo, format!("#!/bin/sh\nset -eu\n{script}\n")).unwrap();
    std::fs::set_permissions(&cargo, std::fs::Permissions::from_mode(0o700)).unwrap();
    rig.agent_path.insert(0, abs(&bin));
    cargo
}

#[tokio::test]
async fn census_sandboxed_failure_can_be_retried_without_leftover_attempt_files() {
    let mut rig = Rig::new().await;
    let config = agent_core::config::Config::from_toml_str(
        "[agents.codex]\ncli='codex'\n[tiers]\nnormal=['codex']\n[verify]\ncensus='nextest'\n",
    )
    .unwrap();
    rig.verify = *config.verify();
    let cargo = census_script(&mut rig, "exit 1");
    let worktree = rig.worktree(1);
    let head = CommitId::from_str(&git(&worktree, &["rev-parse", "HEAD"])).unwrap();
    let (_gates, waiting) = GateQueue::new();
    let (census, requests) = CensusQueue::new();
    let shutdown = CancellationToken::new();
    let service = tokio::spawn(run_configured_with_census(
        waiting,
        requests,
        rig.parts(),
        History::disabled(),
        GateConfiguration {
            build: Build::default(),
            verify: rig.verify,
        },
        shutdown.clone(),
    ));
    let first = census
        .list(abs(&worktree), head.clone(), CancellationToken::new())
        .await;
    std::fs::write(&cargo, "#!/bin/sh\nprintf '%s' '{\"rust-suites\":{}}'\n").unwrap();
    let second = census.list(abs(&worktree), head, CancellationToken::new()).await;
    shutdown.cancel();
    service.await.unwrap();
    if !matches!(probe_kernel(), KernelSupport::Landlock(capabilities) if capabilities.fs_write) {
        for result in [first, second] {
            assert!(matches!(
                result,
                Err(GateError::Verification {
                    source: VerificationError::SandboxUnavailable { .. }
                })
            ));
        }
        return;
    }
    assert!(matches!(
        first,
        Err(GateError::CensusCommand {
            outcome: GateOutcome::Failed { .. }
        })
    ));
    assert_eq!(second.unwrap().runnable_count(), 0);
    let directory = rig.home.root().join("verify/census");
    let entries: Vec<_> = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(entries.len(), 1, "only the successful cached JSON remains: {entries:?}");
    assert_eq!(entries.first().unwrap().extension().unwrap(), "json");
}

#[tokio::test]
async fn census_queue_reports_full_and_stopped_without_running_a_command() {
    let rig = Rig::new().await;
    let worktree = rig.worktree(1);
    let head = CommitId::from_str(&git(&worktree, &["rev-parse", "HEAD"])).unwrap();
    let (queue, waiting) = CensusQueue::new();
    for _ in 0..super::QUEUE {
        let pending = queue.list(abs(&worktree), head.clone(), CancellationToken::new());
        tokio::pin!(pending);
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(std::future::Future::poll(pending.as_mut(), cx)))
                .await
                .is_pending()
        );
    }
    let full = queue.list(abs(&worktree), head.clone(), CancellationToken::new()).await;
    assert!(matches!(full, Err(GateError::CensusQueueFull)));
    drop(waiting);
    let stopped = queue.list(abs(&worktree), head, CancellationToken::new()).await;
    assert!(matches!(stopped, Err(GateError::CensusStopped)));
}

/// Executes a census request with explicit kernel capabilities, without a second gate service task.
async fn census_answer(
    rig: &Rig,
    head: &CommitId,
    support: KernelSupport,
) -> Result<agent_core::census::CensusList, GateError> {
    let (reply, answer) = tokio::sync::oneshot::channel();
    let mut service = Service::new(rig.parts()).with_verification(rig.verify, support);
    service
        .serve_census(super::census::CensusJob {
            source: abs(&rig.home.worktree_dir(&repo(), &task(1))),
            head: head.clone(),
            cancel: CancellationToken::new(),
            reply,
        })
        .await;
    answer.await.unwrap()
}

#[tokio::test]
async fn census_refuses_a_kernel_without_landlock_and_creates_no_checkout() {
    let rig = Rig::new().await;
    let worktree = rig.worktree(1);
    let head = CommitId::from_str(&git(&worktree, &["rev-parse", "HEAD"])).unwrap();
    let result = census_answer(&rig, &head, KernelSupport::NoLandlock).await;
    assert!(matches!(
        result,
        Err(GateError::Verification {
            source: VerificationError::SandboxUnavailable { .. }
        })
    ));
    assert_eq!(
        std::fs::read_dir(rig.home.root().join("verify/census"))
            .unwrap()
            .count(),
        0
    );
}

/// Records warning messages emitted by census cleanup, without installing a global subscriber.
#[derive(Clone, Default)]
struct CensusWarnings(Arc<std::sync::Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CensusWarnings {
    fn on_event(&self, event: &tracing::Event<'_>, _context: tracing_subscriber::layer::Context<'_, S>) {
        if *event.metadata().level() == tracing::Level::WARN {
            event.record(&mut self.clone());
        }
    }
}

impl tracing::field::Visit for CensusWarnings {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0.lock().unwrap().push(format!("{value:?}"));
        }
    }
}

#[tokio::test]
async fn census_reports_cleanup_failure_without_losing_the_listing_error() {
    use tracing_subscriber::layer::SubscriberExt;
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    let worktree = rig.worktree(1);
    let head = CommitId::from_str(&git(&worktree, &["rev-parse", "HEAD"])).unwrap();
    census_script(&mut rig, "rm .git\nexit 1");
    let warnings = CensusWarnings::default();
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(warnings.clone()));

    let result = tracing::instrument::WithSubscriber::with_subscriber(
        census_answer(&rig, &head, KernelSupport::NoLandlock),
        dispatch,
    )
    .await;

    assert!(matches!(result, Err(GateError::CensusCommand { .. })));
    assert!(
        warnings
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|message| message.contains("cannot remove census verification checkout"))
    );
}

#[tokio::test]
async fn census_reports_a_cache_write_failure_after_a_successful_listing() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.verify = *agent_core::config::Config::from_toml_str(
        "[agents.codex]\ncli='codex'\n[tiers]\nnormal=['codex']\n[verify]\nsandbox=false\ncensus='nextest'\n",
    )
    .unwrap()
    .verify();
    let worktree = rig.worktree(1);
    let head = CommitId::from_str(&git(&worktree, &["rev-parse", "HEAD"])).unwrap();
    let path = rig
        .home
        .root()
        .join("verify/census")
        .join(format!("{}.json", head.as_str()));
    census_script(
        &mut rig,
        &format!("mkdir '{}'\nprintf '%s' '{{\"rust-suites\":{{}}}}'", path.display()),
    );

    let result = census_answer(&rig, &head, KernelSupport::NoLandlock).await;

    assert!(matches!(result, Err(GateError::CensusCacheWrite { path: failed, .. }) if failed == path));
}

#[tokio::test]
async fn census_distinguishes_unreadable_invalid_and_uncreatable_cache_paths() {
    for kind in ["unreadable", "invalid", "directory"] {
        let rig = Rig::new().await;
        let worktree = rig.worktree(1);
        let head = CommitId::from_str(&git(&worktree, &["rev-parse", "HEAD"])).unwrap();
        let directory = rig.home.root().join("verify/census");
        std::fs::create_dir_all(directory.parent().unwrap()).unwrap();
        let path = directory.join(format!("{}.json", head.as_str()));
        match kind {
            "unreadable" => std::fs::create_dir_all(&path).unwrap(),
            "invalid" => {
                std::fs::create_dir(&directory).unwrap();
                std::fs::write(&path, "{").unwrap();
            }
            "directory" => std::fs::write(&directory, "blocked").unwrap(),
            _ => panic!("unknown fixture"),
        }
        let result = census_answer(&rig, &head, KernelSupport::NoLandlock).await;
        match kind {
            "unreadable" => {
                assert!(matches!(result, Err(GateError::CensusCache { path: failed, .. }) if failed == path));
            }
            "invalid" => {
                assert!(matches!(result, Err(GateError::CensusCacheParse { path: failed, .. }) if failed == path));
            }
            "directory" => {
                assert!(matches!(result, Err(GateError::CensusDirectory { path: failed, .. }) if failed == directory));
            }
            _ => panic!("unknown fixture"),
        }
    }
}

#[tokio::test]
async fn census_service_shutdown_cancels_an_active_listing() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    let marker = rig.home.root().join("listing-started");
    census_script(
        &mut rig,
        &format!(
            "mkfifo waiting\nprintf started > '{}'\nread release < waiting",
            marker.display()
        ),
    );
    let worktree = rig.worktree(1);
    let head = CommitId::from_str(&git(&worktree, &["rev-parse", "HEAD"])).unwrap();
    let (_gates, waiting) = GateQueue::new();
    let (queue, requests) = CensusQueue::new();
    let shutdown = CancellationToken::new();
    let mut service = tokio::spawn(run_configured_with_census(
        waiting,
        requests,
        rig.parts(),
        History::disabled(),
        GateConfiguration {
            build: Build::default(),
            verify: rig.verify,
        },
        shutdown.clone(),
    ));
    let cancel = CancellationToken::new();
    let requested = cancel.clone();
    let listing = tokio::spawn(async move { queue.list(abs(&worktree), head, requested).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !marker.exists() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the fake listing started");
    shutdown.cancel();
    let stopped = tokio::time::timeout(Duration::from_secs(5), &mut service).await;
    let ended_on_shutdown = stopped.is_ok();
    if let Ok(result) = stopped {
        result.unwrap();
    } else {
        // Cancel explicitly to clean up the failing implementation before asserting the shutdown behaviour.
        cancel.cancel();
        service.await.unwrap();
    }
    let result = listing.await.unwrap();
    assert!(matches!(result, Err(GateError::Cancelled)));
    assert!(
        ended_on_shutdown,
        "service shutdown must cancel its active census listing"
    );
}

#[tokio::test]
async fn census_never_retains_or_restores_builds_when_keep_target_is_enabled() {
    let mut rig = Rig::new().await;
    let config = agent_core::config::Config::from_toml_str(
        "[agents.codex]\ncli='codex'\n[tiers]\nnormal=['codex']\n[verify]\nsandbox=false\nkeep_target=true\ncensus='nextest'\n",
    )
    .unwrap();
    rig.verify = *config.verify();
    census_script(
        &mut rig,
        r#"test ! -e "$CARGO_TARGET_DIR/poison"
# Occupy the retention destination: fresh census builds never rename into it.
mkdir -p "$CARGO_TARGET_DIR/../../../kept"
printf sentinel > "$CARGO_TARGET_DIR/../../../kept/sentinel"
printf '%s' '{"rust-suites":{}}'"#,
    );
    let worktree = rig.worktree(1);
    let head = CommitId::from_str(&git(&worktree, &["rev-parse", "HEAD"])).unwrap();
    let directory = rig.home.root().join("verify/census");
    let planted = directory.join("kept");
    std::fs::create_dir_all(planted.join("target")).unwrap();
    std::fs::write(planted.join("target/poison"), "untrusted retained build").unwrap();
    let (_gates, waiting) = GateQueue::new();
    let (census, requests) = CensusQueue::new();
    let shutdown = CancellationToken::new();
    let service = tokio::spawn(run_configured_with_census(
        waiting,
        requests,
        rig.parts(),
        History::disabled(),
        GateConfiguration {
            build: Build::default(),
            verify: rig.verify,
        },
        shutdown.clone(),
    ));

    let listed = census
        .list(abs(&worktree), head.clone(), CancellationToken::new())
        .await;
    shutdown.cancel();
    service.await.unwrap();

    assert_eq!(listed.unwrap().runnable_count(), 0);
    assert_eq!(
        std::fs::read_to_string(planted.join("target/poison")).unwrap(),
        "untrusted retained build"
    );
    // Remove only the pre-existing fixture; the listing must leave no build of its own.
    std::fs::remove_dir_all(planted).unwrap();
    let entries: Vec<_> = std::fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(
        entries,
        vec![std::ffi::OsString::from(format!("{}.json", head.as_str()))]
    );
}

/// The checkout a gate ran in, read from the `checkout=` line its script printed.
fn checkout_of(record: &GateRecord) -> PathBuf {
    let log = std::fs::read_to_string(record.result.log.as_path()).expect("daemon-captured output");
    PathBuf::from(
        log.lines()
            .find_map(|line| line.strip_prefix("checkout="))
            .expect("checkout location"),
    )
}

/// The names of the kept step logs of the first gate of task `n`: `gate-1.<step>.log` files, not its own `gate-1.log`.
fn kept_step_logs(rig: &Rig, n: u32) -> Vec<String> {
    std::fs::read_dir(rig.home.task_dir(&task(n)))
        .expect("task directory")
        .map(|entry| {
            entry
                .expect("directory entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| {
            name.starts_with("gate-1.")
                && std::path::Path::new(name).extension() == Some(std::ffi::OsStr::new("log"))
                && name != "gate-1.log"
        })
        .collect()
}

#[tokio::test]
async fn a_failed_gate_keeps_the_full_log_of_each_step_next_to_its_gate_log() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    rig.start();

    let record = recorded(rig.ask(
        1,
        "mkdir -p build/gate && printf 'hello\\n' > build/gate/rust-tests.log; printf 'checkout=%s\\n' \"$PWD\"; exit 1",
        LONG,
    ))
    .await;

    assert!(!checkout_of(&record).exists(), "the checkout is removed after the gate");
    let kept = rig.home.task_dir(&task(1)).join("gate-1.rust-tests.log");
    assert_eq!(std::fs::read_to_string(&kept).expect("kept step log"), "hello\n");
    let gate_log = std::fs::read_to_string(record.result.log.as_path()).expect("gate log");
    assert!(
        gate_log.ends_with(&format!("full log: tasks/{}/gate-1.rust-tests.log\n", task(1).as_str())),
        "the gate log names the kept file last: {gate_log:?}"
    );
}

#[tokio::test]
async fn a_passed_gate_keeps_no_step_log() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    rig.start();

    let record = recorded(rig.ask(
        1,
        "mkdir -p build/gate && printf 'hello\\n' > build/gate/rust-tests.log",
        LONG,
    ))
    .await;

    assert_eq!(record.result.outcome, GateOutcome::Passed);
    assert_eq!(kept_step_logs(&rig, 1), Vec::<String>::new());
}

#[tokio::test]
async fn a_step_log_that_is_a_symlink_is_not_copied_and_the_gate_is_recorded_failed() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    rig.start();
    let outside = rig.home.root().join("outside.log");
    std::fs::write(&outside, "outside the checkout\n").expect("outside file");

    let record = recorded(rig.ask(
        1,
        &format!("mkdir -p build/gate && ln -s {outside:?} build/gate/rust-tests.log; exit 1"),
        LONG,
    ))
    .await;

    assert_eq!(
        record.result.outcome,
        GateOutcome::Failed {
            exit_code: std::num::NonZeroI32::new(1).expect("exit code")
        }
    );
    assert_eq!(kept_step_logs(&rig, 1), Vec::<String>::new());
    let gate_log = std::fs::read_to_string(record.result.log.as_path()).expect("gate log");
    assert!(!gate_log.contains("full log:"), "no step log is named: {gate_log:?}");
}

#[tokio::test]
async fn a_step_named_list_is_kept_under_a_name_the_census_listing_does_not_take() {
    let mut rig = Rig::new().await;
    rig.worktree(1);
    rig.start();

    let record = recorded(rig.ask(
        1,
        "mkdir -p build/gate && printf 'listed\\n' > build/gate/list.log; exit 1",
        LONG,
    ))
    .await;

    let kept = rig.home.task_dir(&task(1)).join("gate-1._list.log");
    assert_eq!(std::fs::read_to_string(&kept).expect("kept step log"), "listed\n");
    let gate_log = std::fs::read_to_string(record.result.log.as_path()).expect("gate log");
    assert!(
        gate_log.ends_with(&format!("full log: tasks/{}/gate-1._list.log\n", task(1).as_str())),
        "the gate log names the kept file last: {gate_log:?}"
    );
}

#[tokio::test]
async fn a_step_log_over_twenty_mebibytes_keeps_its_last_twenty_mebibytes_after_a_line_saying_what_was_cut() {
    const MIB: usize = 1024 * 1024;
    let mut rig = Rig::new().await;
    rig.worktree(1);
    rig.start();

    let record = recorded(rig.ask(
        1,
        &format!(
            "mkdir -p build/gate && {{ head -c {} /dev/zero | tr '\\0' 'a'; printf 'z'; }} > build/gate/rust-tests.log; exit 1",
            21 * MIB - 1
        ),
        LONG,
    ))
    .await;

    assert_eq!(
        record.result.outcome,
        GateOutcome::Failed {
            exit_code: std::num::NonZeroI32::new(1).expect("exit code")
        }
    );
    let kept = std::fs::read(rig.home.task_dir(&task(1)).join("gate-1.rust-tests.log")).expect("kept step log");
    let prefix = b"[first 1048576 bytes cut]\n";
    assert_eq!(
        kept.len(),
        prefix.len() + 20 * MIB,
        "the first line and the last 20 MiB"
    );
    assert_eq!(&kept[..prefix.len()], prefix);
    let body = &kept[prefix.len()..];
    assert!(body[..body.len() - 1].iter().all(|&byte| byte == b'a'));
    assert_eq!(body.last(), Some(&b'z'), "the original's last byte ends the copy");
}

#[tokio::test]
async fn the_end_of_a_gate_is_logged_with_its_outcome_and_head() {
    use agent_core::config::Secrets;
    use agent_core::history::MaxTextBytes;
    use agent_core::log::{LogEvent, LogLevel};
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup, TracingReporter};
    use tracing_subscriber::layer::SubscriberExt;

    let mut rig = Rig::new().await;
    rig.without_sandbox();
    let _dir = rig.worktree(1);
    let db = HistoryDb::open(&rig.home.history_file(), MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(rig.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
    let mut service = Service::new(rig.parts())
        .with_verification(rig.verify, agent_runtime::sandbox::KernelSupport::NoLandlock)
        .with_history(started.history.clone());
    let (job, answer) = rig.job(1, "echo ok", LONG);
    tracing::instrument::WithSubscriber::with_subscriber(service.serve(job), dispatch).await;
    let record = recorded(answer).await;
    started.writer.close().unwrap();

    let rows: Vec<_> = Reader::open(&rig.home.history_file())
        .unwrap()
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|row| row.event() == LogEvent::GateFinished)
        .collect();

    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row.level(), LogLevel::Info);
    assert_eq!(row.team(), Some(&team_id(1)));
    assert_eq!(row.task(), Some(&task(1)));
    assert_eq!(text_field(row, "head"), Some(record.result.head.as_str()), "{row:?}");
    assert_eq!(text_field(row, "outcome"), Some("passed"), "{row:?}");
    assert_eq!(
        text_field(row, "log"),
        Some(record.result.log.as_path().display().to_string().as_str()),
        "{row:?}"
    );
}

#[tokio::test]
async fn a_recorded_gate_logs_gate_started() {
    use agent_core::log::{LogEvent, LogLevel};
    use agent_runtime::history::Reader;

    let mut rig = Rig::new().await;
    rig.without_sandbox();
    let dir = rig.worktree(1);
    let writer = start_rig_with_history(&mut rig);
    let answer = rig.ask(1, "echo ok", LONG);
    let record = recorded(answer).await;
    rig.shutdown.cancel();
    if let Some(handle) = rig.service.take() {
        handle.await.unwrap();
    }
    writer.close().unwrap();

    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let started: Vec<_> = logs
        .iter()
        .filter(|row| row.event() == LogEvent::GateStarted)
        .collect();
    assert_eq!(started.len(), 1, "{started:?}");
    let row = started[0];
    assert_eq!(row.level(), LogLevel::Info);
    assert_eq!(row.task(), Some(&task(1)));
    let head = git(&dir, &["rev-parse", "HEAD"]);
    assert_eq!(text_field(row, "head"), Some(head.as_str()), "{row:?}");
    assert_eq!(record.result.head.as_str(), head);
}

/// Starts `rig`'s gate service wired to a history database and `HistoryLayer` so daemon logs and gate records can be inspected.
fn start_rig_with_history(rig: &mut Rig) -> agent_runtime::history::Writer {
    use agent_core::config::Secrets;
    use agent_core::history::MaxTextBytes;
    use agent_core::log::LogLevel;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Setup, TracingReporter};
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    let db = HistoryDb::open(&rig.home.history_file(), MaxTextBytes::default()).unwrap();
    let started_history = History::start(
        db,
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(rig.clock.clone()),
        Secrets::default(),
        Some(started_history.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
    let parts = rig.parts();
    let waiting = rig.waiting.take().unwrap();
    let configuration = GateConfiguration {
        build: Build::default(),
        verify: rig.verify,
    };
    rig.service = Some(tokio::spawn(
        run_configured(
            waiting,
            parts,
            started_history.history,
            configuration,
            rig.shutdown.clone(),
        )
        .with_subscriber(dispatch),
    ));
    started_history.writer
}

#[tokio::test]
async fn a_queued_gate_of_a_reviewer_whose_run_ended_is_dropped_and_the_next_gate_runs() {
    use agent_core::log::{LogEvent, LogLevel};
    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;
    use agent_runtime::history::Reader;

    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    rig.worktree(2);
    rig.worktree(4);

    let mut state = crate::fixtures::team_state();
    state
        .find_task_mut(&task(4))
        .unwrap()
        .1
        .begin_run(crate::fixtures::run(4), crate::fixtures::at(1), None)
        .unwrap();
    rig.store.save(&state).await.unwrap();
    let history_writer = start_rig_with_history(&mut rig);

    let started = rig.home.root().join("gate1.started");
    let release = rig.home.root().join("gate1.release");
    let reviewer_ran = rig.home.root().join("reviewer.ran");

    let answer1 = rig.ask(
        1,
        &format!("touch {started:?}; while [ ! -f {release:?} ]; do sleep 0.05; done"),
        LONG,
    );
    eventually("the first gate to start", || started.is_file()).await;

    let answer4 = rig.ask(4, &format!("touch {reviewer_ran:?}"), LONG);

    state
        .find_task_mut(&task(4))
        .unwrap()
        .1
        .end_run(
            crate::fixtures::at(2),
            RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .unwrap();
    rig.store.save(&state).await.unwrap();

    let answer2 = rig.ask(2, "echo member_ok", LONG);
    std::fs::write(&release, "").unwrap();

    let _first = recorded(answer1).await;
    let failure = refused(answer4).await;
    let member_record = recorded(answer2).await;

    rig.shutdown.cancel();
    if let Some(handle) = rig.service.take() {
        handle.await.unwrap();
    }
    history_writer.close().unwrap();

    assert_eq!(failure.kind, FailureKind::Conflict);
    assert_eq!(
        failure.message,
        "the run that asked for this gate has ended; the gate was not run"
    );
    assert!(!reviewer_ran.exists(), "the ended reviewer's gate must not run");
    assert!(!rig.record_file(4).exists(), "no gate.json for a dropped gate");
    assert_eq!(member_record.result.outcome, GateOutcome::Passed);
    assert!(rig.record_file(2).exists(), "the member's gate record must be written");

    let reader = Reader::open(&rig.home.history_file()).unwrap();
    let dropped_logs: Vec<_> = reader
        .daemon_logs()
        .unwrap()
        .into_iter()
        .filter(|row| row.event() == LogEvent::GateDropped)
        .collect();
    assert_eq!(dropped_logs.len(), 1, "{dropped_logs:?}");
    assert_eq!(dropped_logs[0].level(), LogLevel::Info);
    assert_eq!(dropped_logs[0].task(), Some(&task(4)));
    assert_eq!(dropped_logs[0].team(), Some(&team_id(1)));

    let gate_events: Vec<_> = reader
        .team_records(&team_id(1))
        .unwrap()
        .into_iter()
        .filter(|stored| {
            matches!(
                &stored.record,
                Record::Event(event)
                    if matches!(&event.event, HistoryEvent::Gate { task: recorded_task, .. } if *recorded_task == task(4))
            )
        })
        .collect();
    assert!(
        gate_events.is_empty(),
        "no history gate record for dropped reviewer gate: {gate_events:?}"
    );
}

#[tokio::test]
async fn a_queued_gate_of_a_member_whose_run_ended_still_runs() {
    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;

    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    rig.worktree(2);

    let mut state = crate::fixtures::team_state();
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .begin_run(crate::fixtures::run(2), crate::fixtures::at(1), None)
        .unwrap();
    rig.store.save(&state).await.unwrap();
    rig.start();

    let started = rig.home.root().join("gate1.started");
    let release = rig.home.root().join("gate1.release");

    let answer1 = rig.ask(
        1,
        &format!("touch {started:?}; while [ ! -f {release:?} ]; do sleep 0.05; done"),
        LONG,
    );
    eventually("the first gate to start", || started.is_file()).await;

    let answer2 = rig.ask(2, "echo member_still_runs", LONG);

    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .end_run(
            crate::fixtures::at(2),
            RunEnd::Reported {
                outcome: RunOutcome::Sleeping,
            },
        )
        .unwrap();
    rig.store.save(&state).await.unwrap();
    std::fs::write(&release, "").unwrap();

    let _first = recorded(answer1).await;
    let member_record = recorded(answer2).await;

    assert_eq!(member_record.result.outcome, GateOutcome::Passed);
    assert!(rig.record_file(2).exists());
}

#[tokio::test]
async fn a_queued_gate_of_an_investigator_whose_run_ended_is_dropped() {
    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;

    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    rig.worktree(5);

    let mut state = crate::fixtures::team_state();
    state
        .add_reviewer(
            &team_id(0),
            crate::fixtures::member(5, crate::fixtures::investigator("inv-gemini")).with_role(Role::Investigator),
        )
        .unwrap();
    state
        .find_task_mut(&task(5))
        .unwrap()
        .1
        .begin_run(crate::fixtures::run(5), crate::fixtures::at(1), None)
        .unwrap();
    rig.store.save(&state).await.unwrap();
    rig.start();

    let started = rig.home.root().join("gate1.started");
    let release = rig.home.root().join("gate1.release");
    let inv_ran = rig.home.root().join("inv.ran");

    let answer1 = rig.ask(
        1,
        &format!("touch {started:?}; while [ ! -f {release:?} ]; do sleep 0.05; done"),
        LONG,
    );
    eventually("the first gate to start", || started.is_file()).await;

    let answer5 = rig.ask(5, &format!("touch {inv_ran:?}"), LONG);

    state
        .find_task_mut(&task(5))
        .unwrap()
        .1
        .end_run(
            crate::fixtures::at(2),
            RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .unwrap();
    rig.store.save(&state).await.unwrap();
    std::fs::write(&release, "").unwrap();

    let _first = recorded(answer1).await;
    let failure = refused(answer5).await;

    assert_eq!(failure.kind, FailureKind::Conflict);
    assert_eq!(
        failure.message,
        "the run that asked for this gate has ended; the gate was not run"
    );
    assert!(!inv_ran.exists(), "the ended investigator's gate must not run");
    assert!(!rig.record_file(5).exists());
}

#[tokio::test]
async fn a_queued_gate_of_a_coordinator_whose_run_ended_still_runs() {
    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;

    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    rig.worktree(2);

    let mut state = crate::fixtures::team_state();
    state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .begin_run(crate::fixtures::run(1), crate::fixtures::at(1), None)
        .unwrap();
    rig.store.save(&state).await.unwrap();
    rig.start();

    let started = rig.home.root().join("gate2.started");
    let release = rig.home.root().join("gate2.release");

    let answer2 = rig.ask(
        2,
        &format!("touch {started:?}; while [ ! -f {release:?} ]; do sleep 0.05; done"),
        LONG,
    );
    eventually("the first gate to start", || started.is_file()).await;

    let answer1 = rig.ask(1, "echo coordinator_still_runs", LONG);

    state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .end_run(
            crate::fixtures::at(2),
            RunEnd::Reported {
                outcome: RunOutcome::Sleeping,
            },
        )
        .unwrap();
    rig.store.save(&state).await.unwrap();
    std::fs::write(&release, "").unwrap();

    let _first = recorded(answer2).await;
    let coord_record = recorded(answer1).await;

    assert_eq!(coord_record.result.outcome, GateOutcome::Passed);
    assert!(rig.record_file(1).exists());
}

#[tokio::test]
async fn a_queued_gate_of_a_reviewer_whose_run_is_live_still_runs() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    rig.worktree(4);

    let mut state = crate::fixtures::team_state();
    state
        .find_task_mut(&task(4))
        .unwrap()
        .1
        .begin_run(crate::fixtures::run(4), crate::fixtures::at(1), None)
        .unwrap();
    rig.store.save(&state).await.unwrap();
    rig.start();

    let started = rig.home.root().join("gate1.started");
    let release = rig.home.root().join("gate1.release");

    let answer1 = rig.ask(
        1,
        &format!("touch {started:?}; while [ ! -f {release:?} ]; do sleep 0.05; done"),
        LONG,
    );
    eventually("the first gate to start", || started.is_file()).await;

    let answer4 = rig.ask(4, "echo reviewer_still_runs", LONG);
    std::fs::write(&release, "").unwrap();

    let _first = recorded(answer1).await;
    let reviewer_record = recorded(answer4).await;

    assert_eq!(reviewer_record.result.outcome, GateOutcome::Passed);
    assert!(rig.record_file(4).exists(), "the live reviewer's gate must be recorded");
}

#[tokio::test]
async fn a_queued_gate_of_an_investigator_whose_run_is_live_still_runs() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    rig.worktree(5);

    let mut state = crate::fixtures::team_state();
    state
        .add_reviewer(
            &team_id(0),
            crate::fixtures::member(5, crate::fixtures::investigator("inv-gemini")).with_role(Role::Investigator),
        )
        .unwrap();
    state
        .find_task_mut(&task(5))
        .unwrap()
        .1
        .begin_run(crate::fixtures::run(5), crate::fixtures::at(1), None)
        .unwrap();
    rig.store.save(&state).await.unwrap();
    rig.start();

    let started = rig.home.root().join("gate1.started");
    let release = rig.home.root().join("gate1.release");

    let answer1 = rig.ask(
        1,
        &format!("touch {started:?}; while [ ! -f {release:?} ]; do sleep 0.05; done"),
        LONG,
    );
    eventually("the first gate to start", || started.is_file()).await;

    let answer5 = rig.ask(5, "echo investigator_still_runs", LONG);
    std::fs::write(&release, "").unwrap();

    let _first = recorded(answer1).await;
    let investigator_record = recorded(answer5).await;

    assert_eq!(investigator_record.result.outcome, GateOutcome::Passed);
    assert!(
        rig.record_file(5).exists(),
        "the live investigator's gate must be recorded"
    );
}

#[tokio::test]
async fn a_queued_gate_of_a_reviewer_whose_run_ended_still_runs_when_the_state_cannot_be_read() {
    use agent_core::state::RunEnd;
    use agent_core::status::RunOutcome;

    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(4);

    let mut state = crate::fixtures::team_state();
    state
        .find_task_mut(&task(4))
        .unwrap()
        .1
        .begin_run(crate::fixtures::run(4), crate::fixtures::at(1), None)
        .unwrap();
    state
        .find_task_mut(&task(4))
        .unwrap()
        .1
        .end_run(
            crate::fixtures::at(2),
            RunEnd::Reported {
                outcome: RunOutcome::Done,
            },
        )
        .unwrap();
    rig.store.save(&state).await.unwrap();

    let (job, answer) = rig.job(4, "echo reviewer_runs_without_state", LONG);
    std::fs::write(rig.home.state_file(), "{ this is not a state file").unwrap();
    rig.start();
    rig.queue.enqueue(job).unwrap();

    let record = recorded(answer).await;

    assert_eq!(record.result.outcome, GateOutcome::Passed);
    assert!(
        rig.record_file(4).exists(),
        "a gate whose state cannot be read is run, not dropped"
    );
}

/// Checkouts of tasks `ns` that all hold the same commit: one README with the same text, author and date.
fn same_commit_worktrees(rig: &Rig, ns: &[u32]) {
    for &n in ns {
        let dir = rig.home.worktree_dir(&repo(), &task(n));
        recorded_worktree::create_on_branch(
            &rig.home,
            &dir,
            "main",
            Some(recorded_worktree::FIXTURE_COMMIT_DATE),
            "the same commit\n",
        );
    }
}

#[tokio::test]
async fn a_pass_of_another_task_on_the_same_commit_answers_the_gate_without_running() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    same_commit_worktrees(&rig, &[1, 2]);
    rig.start();
    let count = rig.home.root().join("count");
    let script = counted(&count, "echo all passed");

    let first = recorded(rig.ask(1, &script, LONG)).await;
    let other = recorded(rig.ask(2, &script, LONG)).await;

    assert_eq!(runs(&count), 1, "the gate of task 2 must not run");
    assert_eq!(
        other.result.head, first.result.head,
        "the fixture gives both tasks one commit"
    );
    assert_eq!(other.result.outcome, GateOutcome::Passed);
    assert_eq!(other.tree, GateTree::Clean);
    assert_eq!(
        other.result.finished_at, first.result.finished_at,
        "the pass told is the one that ran"
    );
    assert_ne!(other.result.log, first.result.log, "the answer has a log of its own");
    let told = told(&other);
    assert!(told.starts_with("all passed\n"), "{told}");
    let note = told.lines().last().unwrap();
    assert!(
        note.contains("not run again") && note.contains(task(1).as_str()),
        "the note names the task whose gate ran: {told}"
    );
    assert_eq!(rig.saved_record(2), other);
}

#[tokio::test]
async fn a_failure_of_another_task_on_the_same_commit_does_not_answer_the_gate() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    same_commit_worktrees(&rig, &[1, 2]);
    rig.start();
    let count = rig.home.root().join("count");
    let script = counted(&count, "exit 3");
    recorded(rig.ask(1, &script, LONG)).await;
    recorded(rig.ask(1, &script, LONG)).await;

    let other = recorded(rig.ask(2, &script, LONG)).await;

    assert_eq!(
        runs(&count),
        3,
        "a failure is reused only for the task whose gate failed"
    );
    assert!(!told(&other).contains("not run again"), "{}", told(&other));
}

#[tokio::test]
async fn a_pass_of_another_task_with_another_command_does_not_answer_the_gate() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    same_commit_worktrees(&rig, &[1, 2]);
    rig.start();
    let count = rig.home.root().join("count");
    recorded(rig.ask(1, &counted(&count, "true"), LONG)).await;

    recorded(rig.ask(2, &counted(&count, "echo other"), LONG)).await;

    assert_eq!(runs(&count), 2);
}

#[tokio::test]
async fn a_pass_of_another_task_does_not_answer_a_gate_on_a_tree_that_is_not_clean() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    same_commit_worktrees(&rig, &[1, 2]);
    rig.start();
    let count = rig.home.root().join("count");
    let script = counted(&count, "true");
    recorded(rig.ask(1, &script, LONG)).await;
    std::fs::write(rig.home.worktree_dir(&repo(), &task(2)).join("new.txt"), "new\n").unwrap();

    let other = recorded(rig.ask(2, &script, LONG)).await;

    assert_eq!(runs(&count), 2);
    assert_eq!(other.tree, GateTree::NotClean);
}

#[tokio::test]
async fn a_pass_of_a_task_of_another_team_on_the_same_commit_does_not_answer_the_gate() {
    let mut rig = Rig::new().await;
    // This fixture writes its counter outside the verification checkout.
    rig.without_sandbox();
    same_commit_worktrees(&rig, &[1, 2]);
    rig.start();
    let count = rig.home.root().join("count");
    let script = counted(&count, "echo all passed");
    recorded(rig.ask(1, &script, LONG)).await;
    let (mut job, answer) = rig.job(2, &script, LONG);
    job.team = team_id(2);
    rig.queue.enqueue(job).unwrap();

    let other = recorded(answer).await;

    assert_eq!(
        runs(&count),
        2,
        "a pass is shared only within the team: separate agents gate for themselves"
    );
    assert!(!told(&other).contains("not run again"), "{}", told(&other));
}

/// The harness's texts as the daemon loads them, from the repository's `prompts/`.
async fn harness_texts() -> Arc<HarnessPrompts> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts");
    Arc::new(
        HarnessPrompts::load(&dir, &agent_core::config::Language::default())
            .await
            .expect("harness texts"),
    )
}

/// The note a failed sandboxed gate's log ends with when the full logs of `steps` show refused file access.
fn refusal_note(texts: &HarnessPrompts, steps: &str) -> String {
    let values = agent_core::prompt::Variables::new()
        .with("steps", steps)
        .expect("variables");
    texts
        .render(agent_core::prompt::HarnessPrompt::GateSandboxRefusals, &values)
        .expect("note")
}

/// Whether the kernel can run a sandboxed gate here; a test of one is moot where it cannot.
fn sandbox_runs_here() -> bool {
    matches!(probe_kernel(), KernelSupport::Landlock(capabilities) if capabilities.fs_write)
}

/// The script of a gate whose `rust-tests` step logs `text` to its full log and fails.
fn failing_step_script(text: &str) -> String {
    format!("mkdir -p build/gate && printf '{text}\\n' > build/gate/rust-tests.log; exit 1")
}

// Rule (#876): a failed sandboxed gate whose step log shows refused file access ends its log, which `agent gate`
// shows last, with the sandbox's contract: the gate's rules are the daemon's and what a test may write.
#[tokio::test]
async fn a_failed_sandboxed_gate_with_a_refused_write_ends_with_the_sandbox_contract() {
    if !sandbox_runs_here() {
        return;
    }
    let rig = Rig::new().await;
    rig.worktree(1);
    let texts = harness_texts().await;
    let (job, _answer) = rig.job(1, &failing_step_script("Permission denied (os error 13)"), LONG);
    let mut service = Service::new(rig.parts())
        .with_verification(rig.verify, probe_kernel())
        .with_texts(Arc::clone(&texts));

    let record = service.execute(&job).await.expect("gate record");

    assert!(!record.counts_as_pass());
    let gate_log = std::fs::read_to_string(record.result.log.as_path()).expect("gate log");
    let note = refusal_note(&texts, "rust-tests");
    assert!(
        gate_log.ends_with(&note),
        "the gate log ends with the note: {gate_log:?}"
    );
    assert!(
        gate_log.contains(&format!("full log: tasks/{}/gate-1.rust-tests.log\n", task(1).as_str())),
        "the kept step log is still named: {gate_log:?}"
    );
    assert!(
        note.contains("$TMPDIR"),
        "the note names what a test may write: {note:?}"
    );
}

// Rule (#876): a failed sandboxed gate whose step logs show no refused file access gets no note.
#[tokio::test]
async fn a_failed_sandboxed_gate_without_a_refusal_gets_no_note() {
    if !sandbox_runs_here() {
        return;
    }
    let rig = Rig::new().await;
    rig.worktree(1);
    let (job, _answer) = rig.job(1, &failing_step_script("assertion failed"), LONG);
    let mut service = Service::new(rig.parts())
        .with_verification(rig.verify, probe_kernel())
        .with_texts(harness_texts().await);

    let record = service.execute(&job).await.expect("gate record");

    let gate_log = std::fs::read_to_string(record.result.log.as_path()).expect("gate log");
    assert!(
        gate_log.ends_with(&format!("full log: tasks/{}/gate-1.rust-tests.log\n", task(1).as_str())),
        "the gate log ends with the kept step log: {gate_log:?}"
    );
}

// Rule (#876): a gate the human runs without the sandbox was not refused by it, so its log gets no note.
#[tokio::test]
async fn an_unsandboxed_gate_with_permission_denied_gets_no_note() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let (job, _answer) = rig.job(1, &failing_step_script("Permission denied (os error 13)"), LONG);
    let mut service = Service::new(rig.parts())
        .with_verification(rig.verify, probe_kernel())
        .with_texts(harness_texts().await);

    let record = service.execute(&job).await.expect("gate record");

    let gate_log = std::fs::read_to_string(record.result.log.as_path()).expect("gate log");
    assert!(
        gate_log.ends_with(&format!("full log: tasks/{}/gate-1.rust-tests.log\n", task(1).as_str())),
        "the gate log ends with the kept step log: {gate_log:?}"
    );
}

// ---- gates of different tasks that run at once (`[verify] gates_at_once`) ------------------------------------------

/// The verification policy of a test that runs `gates` gates at once, without the sandbox.
fn beside(gates: usize) -> Verify {
    let config = agent_core::config::Config::from_toml_str(&format!(
        "[agents.codex]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex\"]\n[verify]\nsandbox = false\ngates_at_once = {gates}\n"
    ))
    .expect("policy with gates at once");
    *config.verify()
}

/// A gate script that appends its start and its end to `order`, and ends when `release` exists.
fn held(order: &Path, release: &Path) -> String {
    format!(
        "task=$(basename \"$(dirname \"$(dirname \"$PWD\")\")\"); echo \"start $task\" >> {order:?}; \
         while [ ! -e {release:?} ]; do sleep 0.05; done; echo \"end $task\" >> {order:?}"
    )
}

/// The lines of `order` that say a gate started, in the order they were written.
fn starts(order: &Path) -> Vec<String> {
    std::fs::read_to_string(order)
        .map(|text| {
            text.lines()
                .filter(|line| line.starts_with("start "))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn two_gates_of_different_tasks_run_at_once_when_gates_at_once_is_two() {
    let mut rig = Rig::new().await;
    rig.verify = beside(2);
    rig.worktree(1);
    rig.worktree(2);
    let order = rig.home.root().join("order");
    let release = rig.home.root().join("release");
    let script = held(&order, &release);
    let first = rig.ask(1, &script, LONG);
    let second = rig.ask(2, &script, LONG);
    rig.start();

    eventually("both gates to start", || starts(&order).len() == 2).await;
    assert!(!release.exists());
    std::fs::write(&release, "").unwrap();

    assert_eq!(recorded(first).await.result.outcome, GateOutcome::Passed);
    assert_eq!(recorded(second).await.result.outcome, GateOutcome::Passed);
}

#[tokio::test]
async fn a_third_gate_waits_while_two_are_in_flight() {
    let mut rig = Rig::new().await;
    rig.verify = beside(2);
    rig.worktree(1);
    rig.worktree(2);
    rig.worktree(3);
    let order = rig.home.root().join("order");
    let release = rig.home.root().join("release");
    let script = held(&order, &release);
    let first = rig.ask(1, &script, LONG);
    let second = rig.ask(2, &script, LONG);
    let third = rig.ask(3, &script, LONG);
    rig.start();

    eventually("two gates to start", || starts(&order).len() == 2).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(starts(&order).len(), 2, "a third gate started while two were in flight");
    std::fs::write(&release, "").unwrap();

    assert_eq!(recorded(first).await.result.outcome, GateOutcome::Passed);
    assert_eq!(recorded(second).await.result.outcome, GateOutcome::Passed);
    assert_eq!(recorded(third).await.result.outcome, GateOutcome::Passed);
}

#[tokio::test]
async fn two_gates_of_one_task_never_run_at_once() {
    let mut rig = Rig::new().await;
    rig.verify = beside(2);
    rig.worktree(1);
    rig.worktree(2);
    let order = rig.home.root().join("order");
    let release = rig.home.root().join("release");
    let script = held(&order, &release);
    let first = rig.ask(1, &script, LONG);
    let again = rig.ask(1, &format!("{script}; echo again"), LONG);
    let other = rig.ask(2, &script, LONG);
    rig.start();

    eventually("the first gate to start", || starts(&order).len() == 1).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        starts(&order).len(),
        1,
        "a gate started while its task had one in flight, or another task overtook"
    );
    std::fs::write(&release, "").unwrap();

    assert_eq!(recorded(first).await.result.outcome, GateOutcome::Passed);
    assert_eq!(recorded(again).await.result.outcome, GateOutcome::Passed);
    assert_eq!(recorded(other).await.result.outcome, GateOutcome::Passed);
    let started = starts(&order);
    assert_eq!(started.len(), 3);
    assert_eq!(started[0], format!("start {}", task(1)));
}

#[tokio::test]
async fn a_gate_that_fails_its_static_step_is_answered_while_another_gate_waits() {
    let mut rig = Rig::new().await;
    rig.verify = beside(2);
    rig.worktree(1);
    rig.worktree(2);
    let release = rig.home.root().join("release");
    // The gate of task 2 exits 3 at once; the gate of task 1 waits for the release.
    let script = format!(
        "task=$(basename \"$(dirname \"$(dirname \"$PWD\")\")\"); if [ \"$task\" = \"{t2}\" ]; then exit 3; fi; \
         while [ ! -e {release:?} ]; do sleep 0.05; done",
        t2 = task(2)
    );
    let first = rig.ask(1, &script, LONG);
    let second = rig.ask(2, &script, LONG);
    rig.start();

    let failed = recorded(second).await;
    assert_eq!(
        failed.result.outcome,
        GateOutcome::Failed {
            exit_code: NonZeroI32::new(3).unwrap()
        }
    );
    std::fs::write(&release, "").unwrap();
    assert_eq!(recorded(first).await.result.outcome, GateOutcome::Passed);
}

#[tokio::test]
async fn gates_that_ran_beside_each_other_keep_their_logs_and_are_remembered_for_their_task() {
    let mut rig = Rig::new().await;
    rig.verify = beside(2);
    rig.worktree(1);
    rig.worktree(2);
    let count = rig.home.root().join("count");
    let other_count = rig.home.root().join("other-count");
    let release = rig.home.root().join("release");
    let first = rig.ask(1, &counted_held(&count, &release), LONG);
    let second = rig.ask(2, &counted_held(&other_count, &release), LONG);
    rig.start();
    eventually("both gates to start", || runs(&count) == 1 && runs(&other_count) == 1).await;
    std::fs::write(&release, "").unwrap();

    let (first, second) = (recorded(first).await, recorded(second).await);
    assert_eq!(first.result.log.as_path(), rig.home.gate_log(&task(1), NonZeroU32::MIN));
    assert_eq!(
        second.result.log.as_path(),
        rig.home.gate_log(&task(2), NonZeroU32::MIN)
    );

    let again = recorded(rig.ask(1, &counted_held(&count, &release), LONG)).await;
    assert_eq!(runs(&count), 1, "task 1 ran again on the commit it passed on");
    assert_eq!(again.result.outcome, GateOutcome::Passed);

    let other = recorded(rig.ask(1, "echo other check", LONG)).await;
    assert_eq!(
        other.result.log.as_path(),
        rig.home.gate_log(&task(1), NonZeroU32::new(3).unwrap())
    );
}

/// [`held`] that also counts its runs in `count`.
fn counted_held(count: &Path, release: &Path) -> String {
    format!(
        "echo run >> {count:?}; {}",
        held(&count.with_extension("order"), release)
    )
}

// ---- the dispatcher's ends: a closed queue, a shutdown, a panicked job --------------------------------------------

/// Records every field of every event it sees as `name=value` text, without installing a global subscriber.
#[derive(Clone, Default)]
struct EventFields(Arc<std::sync::Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for EventFields {
    fn on_event(&self, event: &tracing::Event<'_>, _context: tracing_subscriber::layer::Context<'_, S>) {
        event.record(&mut self.clone());
    }
}

impl tracing::field::Visit for EventFields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.lock().unwrap().push(format!("{}={value:?}", field.name()));
    }
}

#[tokio::test]
async fn a_panicked_gate_job_is_logged_with_its_task_and_frees_its_slot() {
    use tracing_subscriber::layer::SubscriberExt;
    let rig = Rig::new().await;
    rig.worktree(1);
    rig.worktree(2);
    let mut service = Service::new(rig.parts());
    let mut running = Running::new(1);
    let panicking = running
        .jobs
        .spawn(async move { panic!("a gate job panicked for the test") });
    running.tasks.insert(panicking.id(), task(1));
    let (queued, _answer) = rig.job(2, "true", LONG);
    running.insert(GatePriority::Member, queued);

    let ended = running.jobs.join_next_with_id().await.expect("the panicked job ended");
    let fields = EventFields::default();
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(fields.clone()));
    tracing::dispatcher::with_default(&dispatch, || running.finish(&mut service, ended));

    let logged = fields.0.lock().unwrap().clone();
    assert!(
        logged.contains(&format!("event=\"{}\"", LogEvent::GateCannotStart.as_str())),
        "the panicked job is logged as gate_cannot_start: {logged:?}"
    );
    assert!(
        logged.contains(&format!("task=\"{}\"", task(1).as_str())),
        "the log names the task of the panicked job: {logged:?}"
    );
    assert!(running.tasks.is_empty(), "the panicked job no longer holds its task");
    running.start_head(&service);
    assert!(running.pending.is_empty(), "the queued head starts on the freed slot");
    assert_eq!(running.jobs.len(), 1);
    running.jobs.shutdown().await;
}

#[tokio::test]
async fn gates_asked_before_the_queue_closes_all_run_and_the_service_ends() {
    let rig = Rig::new().await;
    rig.worktree(1);
    rig.worktree(2);
    rig.worktree(3);
    let order = rig.home.root().join("order");
    let release = rig.home.root().join("release");
    let script = held(&order, &release);
    let (queue, jobs) = GateQueue::new();
    let (first_job, first) = rig.job(1, &script, LONG);
    queue.enqueue(first_job).unwrap();
    let (second_job, second) = rig.job(2, &script, LONG);
    queue.enqueue(second_job).unwrap();
    let (third_job, third) = rig.job(3, &script, LONG);
    queue.enqueue(third_job).unwrap();
    // The queue closes while the third gate still waits: it must start and finish before the service ends.
    drop(queue);
    let service = tokio::spawn(run_configured(
        jobs,
        rig.parts(),
        History::disabled(),
        GateConfiguration {
            build: Build::default(),
            verify: beside(2),
        },
        rig.shutdown.clone(),
    ));

    eventually("two gates to start", || starts(&order).len() == 2).await;
    std::fs::write(&release, "").unwrap();

    assert_eq!(recorded(first).await.result.outcome, GateOutcome::Passed);
    assert_eq!(recorded(second).await.result.outcome, GateOutcome::Passed);
    assert_eq!(recorded(third).await.result.outcome, GateOutcome::Passed);
    assert_eq!(starts(&order).len(), 3);
    tokio::time::timeout(PATIENCE, service)
        .await
        .expect("the service ends once the queue is closed and every gate is done")
        .expect("the service did not panic");
}

#[tokio::test]
async fn shutdown_stops_every_gate_in_flight_and_answers_each_one() {
    let mut rig = Rig::new().await;
    rig.verify = beside(2);
    rig.worktree(1);
    rig.worktree(2);
    let order = rig.home.root().join("order");
    let release = rig.home.root().join("release");
    let script = held(&order, &release);
    let first = rig.ask(1, &script, LONG);
    let second = rig.ask(2, &script, LONG);
    rig.start();

    eventually("both gates to start", || starts(&order).len() == 2).await;
    rig.shutdown.cancel();

    for answer in [first, second] {
        let outcome = match tokio::time::timeout(PATIENCE, answer)
            .await
            .expect("answered in time")
            .unwrap()
        {
            Ok(Reply::GateRecorded { record }) => Some(record.result.outcome),
            _ => None,
        };
        assert_ne!(
            outcome,
            Some(GateOutcome::Passed),
            "a gate stopped by shutdown does not pass"
        );
    }
    let service = rig.service.take().expect("the service was started");
    tokio::time::timeout(PATIENCE, service)
        .await
        .expect("the service ends on shutdown")
        .expect("the service did not panic");
}

// ---- the harness's own gates first, then members, then reviewers (`GatePriority`) ------------------------------------

/// A queue with its merge lane, and the lanes the service takes its jobs from.
fn lanes() -> (GateQueue, GateLanes) {
    let (queue, jobs) = GateQueue::new();
    let (queue, merge) = queue.with_merge_lane();
    (queue, GateLanes { jobs, merge })
}

/// A gate script that appends its task to `order`, and waits for `release` first when it is given one.
fn appending(order: &Path, release: Option<&Path>) -> String {
    let wait = release.map_or_else(String::new, |release| {
        format!("while [ ! -e {release:?} ]; do sleep 0.05; done; ")
    });
    format!("task=$(basename \"$(dirname \"$(dirname \"$PWD\")\")\"); {wait}echo \"$task\" >> {order:?}")
}

/// The tasks in the order they appended themselves to `order`.
fn order_of(order: &Path) -> Vec<String> {
    std::fs::read_to_string(order)
        .map(|text| text.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

#[tokio::test]
async fn the_harness_own_gate_runs_before_member_gates_asked_before_it() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    rig.worktree(2);
    rig.worktree(3);
    let order = rig.home.root().join("order");
    let release = rig.home.root().join("release");
    let started = rig.home.root().join("started");
    let (queue, lanes) = lanes();
    let blocked = format!("touch {started:?}; {}", appending(&order, Some(&release)));
    let (first_job, first) = rig.job(1, &blocked, LONG);
    queue.enqueue(first_job).unwrap();
    let service = tokio::spawn(run_with_lanes_under(
        lanes,
        rig.parts(),
        GateConfiguration {
            build: Build::default(),
            verify: rig.verify,
        },
        rig.shutdown.clone(),
    ));

    eventually("the first gate to start", || started.is_file()).await;
    let (member_job, member) = rig.job(2, &appending(&order, None), LONG);
    queue.enqueue(member_job).unwrap();
    let (own_job, own) = rig.job(3, &appending(&order, None), LONG);
    queue.enqueue_merge(own_job).unwrap();
    std::fs::write(&release, "").unwrap();

    assert_eq!(recorded(first).await.result.outcome, GateOutcome::Passed);
    assert_eq!(recorded(own).await.result.outcome, GateOutcome::Passed);
    assert_eq!(recorded(member).await.result.outcome, GateOutcome::Passed);
    assert_eq!(
        order_of(&order),
        vec![task(1).to_string(), task(3).to_string(), task(2).to_string()]
    );
    service.abort();
}

#[tokio::test]
async fn member_gates_run_before_reviewer_gates_asked_before_them() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    rig.worktree(2);
    rig.worktree(4);
    let mut state = crate::fixtures::team_state();
    state
        .find_task_mut(&task(4))
        .unwrap()
        .1
        .begin_run(crate::fixtures::run(4), crate::fixtures::at(1), None)
        .unwrap();
    rig.store.save(&state).await.unwrap();
    let order = rig.home.root().join("order");
    let release = rig.home.root().join("release");
    let started = rig.home.root().join("started");
    let (queue, lanes) = lanes();
    let blocked = format!("touch {started:?}; {}", appending(&order, Some(&release)));
    let (first_job, first) = rig.job(1, &blocked, LONG);
    queue.enqueue(first_job).unwrap();
    let (reviewer_job, reviewer) = rig.job(4, &appending(&order, None), LONG);
    queue.enqueue(reviewer_job).unwrap();
    let (member_job, member) = rig.job(2, &appending(&order, None), LONG);
    queue.enqueue(member_job).unwrap();
    let service = tokio::spawn(run_with_lanes_under(
        lanes,
        rig.parts(),
        GateConfiguration {
            build: Build::default(),
            verify: rig.verify,
        },
        rig.shutdown.clone(),
    ));

    eventually("the first gate to start", || started.is_file()).await;
    std::fs::write(&release, "").unwrap();

    assert_eq!(recorded(first).await.result.outcome, GateOutcome::Passed);
    assert_eq!(recorded(member).await.result.outcome, GateOutcome::Passed);
    assert_eq!(recorded(reviewer).await.result.outcome, GateOutcome::Passed);
    assert_eq!(
        order_of(&order),
        vec![task(1).to_string(), task(2).to_string(), task(4).to_string()]
    );
    service.abort();
}

#[tokio::test]
async fn own_gates_keep_the_order_they_were_asked_in() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    rig.worktree(2);
    rig.worktree(3);
    let order = rig.home.root().join("order");
    let release = rig.home.root().join("release");
    let started = rig.home.root().join("started");
    let (queue, lanes) = lanes();
    let blocked = format!("touch {started:?}; {}", appending(&order, Some(&release)));
    let (first_job, first) = rig.job(1, &blocked, LONG);
    queue.enqueue(first_job).unwrap();
    let service = tokio::spawn(run_with_lanes_under(
        lanes,
        rig.parts(),
        GateConfiguration {
            build: Build::default(),
            verify: rig.verify,
        },
        rig.shutdown.clone(),
    ));

    eventually("the first gate to start", || started.is_file()).await;
    let (second_job, second) = rig.job(2, &appending(&order, None), LONG);
    queue.enqueue_merge(second_job).unwrap();
    let (third_job, third) = rig.job(3, &appending(&order, None), LONG);
    queue.enqueue_merge(third_job).unwrap();
    std::fs::write(&release, "").unwrap();

    assert_eq!(recorded(first).await.result.outcome, GateOutcome::Passed);
    assert_eq!(recorded(second).await.result.outcome, GateOutcome::Passed);
    assert_eq!(recorded(third).await.result.outcome, GateOutcome::Passed);
    assert_eq!(
        order_of(&order),
        vec![task(1).to_string(), task(2).to_string(), task(3).to_string()]
    );
    service.abort();
}

#[tokio::test]
async fn the_gate_command_is_told_its_priority_for_the_test_lock_line() {
    let rig = Rig::new().await;
    rig.worktree(2);
    rig.worktree(3);
    rig.worktree(4);
    let mut state = crate::fixtures::team_state();
    state
        .find_task_mut(&task(4))
        .unwrap()
        .1
        .begin_run(crate::fixtures::run(4), crate::fixtures::at(1), None)
        .unwrap();
    rig.store.save(&state).await.unwrap();
    let (queue, lanes) = lanes();
    let (own_job, own) = rig.job(2, r#"test "$TEST_LOCK_PRIORITY" = merge"#, LONG);
    queue.enqueue_merge(own_job).unwrap();
    let (member_job, member) = rig.job(3, r#"test "$TEST_LOCK_PRIORITY" = member"#, LONG);
    queue.enqueue(member_job).unwrap();
    let (reviewer_job, reviewer) = rig.job(4, r#"test -z "${TEST_LOCK_PRIORITY+x}""#, LONG);
    queue.enqueue(reviewer_job).unwrap();
    let service = tokio::spawn(run_with_lanes(lanes, rig.parts(), rig.shutdown.clone()));

    assert_eq!(recorded(own).await.result.outcome, GateOutcome::Passed);
    assert_eq!(recorded(member).await.result.outcome, GateOutcome::Passed);
    assert_eq!(recorded(reviewer).await.result.outcome, GateOutcome::Passed);
    service.abort();
}

#[tokio::test]
async fn a_queue_without_a_merge_lane_takes_the_harness_own_gate_on_its_one_lane() {
    let rig = Rig::new().await;
    let (queue, mut jobs) = GateQueue::new();
    let (job, _answer) = rig.job(1, "true", LONG);

    queue.enqueue_merge(job).unwrap();

    assert_eq!(jobs.try_recv().unwrap().task, task(1));
}

#[tokio::test]
async fn a_merge_gate_that_is_ready_with_a_member_gate_starts_before_it_on_a_free_slot() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(2);
    rig.worktree(3);
    let order = rig.home.root().join("order");
    let (queue, lanes) = lanes();
    let (member_job, member) = rig.job(2, &appending(&order, None), LONG);
    queue.enqueue(member_job).unwrap();
    let (own_job, own) = rig.job(3, &appending(&order, None), LONG);
    queue.enqueue_merge(own_job).unwrap();
    let service = tokio::spawn(run_with_lanes_under(
        lanes,
        rig.parts(),
        GateConfiguration {
            build: Build::default(),
            verify: rig.verify,
        },
        rig.shutdown.clone(),
    ));

    assert_eq!(recorded(own).await.result.outcome, GateOutcome::Passed);
    assert_eq!(recorded(member).await.result.outcome, GateOutcome::Passed);
    assert_eq!(order_of(&order), vec![task(3).to_string(), task(2).to_string()]);
    service.abort();
}

#[tokio::test]
async fn an_unreadable_plan_is_refused_before_the_queue() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let broken = rig.worktree(2);
    std::fs::create_dir_all(broken.join(".agent")).unwrap();
    std::fs::write(
        broken.join(".agent/plan.md"),
        "1. Work\n[>] 1.1 Fix\n    Files: /abs/path\n",
    )
    .unwrap();
    let started = rig.home.root().join("started");
    let release = rig.home.root().join("release");
    let (queue, lanes) = lanes();
    let blocked = format!("touch {started:?}; while [ ! -e {release:?} ]; do sleep 0.05; done");
    let (first_job, mut first) = rig.job(1, &blocked, LONG);
    queue.enqueue(first_job).unwrap();
    let service = tokio::spawn(run_with_lanes_under(
        lanes,
        rig.parts(),
        GateConfiguration {
            build: Build::default(),
            verify: rig.verify,
        },
        rig.shutdown.clone(),
    ));

    eventually("the first gate to start", || started.is_file()).await;
    let (broken_job, broken_answer) = rig.job(2, "true", LONG);
    queue.enqueue(broken_job).unwrap();

    let failure = refused(broken_answer).await;
    assert_eq!(failure.kind, FailureKind::Refused);
    assert!(
        failure.message.contains(".agent/plan.md does not read"),
        "{}",
        failure.message
    );
    assert!(
        failure
            .message
            .contains("Fix the plan so it parses, then run agent gate again."),
        "{}",
        failure.message
    );
    assert!(
        matches!(first.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
        "the first gate must still be running when the broken plan is refused"
    );

    std::fs::write(&release, "").unwrap();
    assert_eq!(recorded(first).await.result.outcome, GateOutcome::Passed);
    service.abort();
}

#[tokio::test]
async fn an_unreadable_plan_already_buffered_is_refused_before_the_queue() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let broken = rig.worktree(2);
    std::fs::create_dir_all(broken.join(".agent")).unwrap();
    std::fs::write(
        broken.join(".agent/plan.md"),
        "1. Work\n[>] 1.1 Fix\n    Files: /abs/path\n",
    )
    .unwrap();
    let started = rig.home.root().join("started");
    let release = rig.home.root().join("release");
    let (queue, lanes) = lanes();
    let blocked = format!("touch {started:?}; while [ ! -e {release:?} ]; do sleep 0.05; done");
    let (first_job, mut first) = rig.job(1, &blocked, LONG);
    let (broken_job, broken_answer) = rig.job(2, "true", LONG);
    queue.enqueue(first_job).unwrap();
    queue.enqueue(broken_job).unwrap();
    let service = tokio::spawn(run_with_lanes_under(
        lanes,
        rig.parts(),
        GateConfiguration {
            build: Build::default(),
            verify: rig.verify,
        },
        rig.shutdown.clone(),
    ));

    let failure = refused(broken_answer).await;
    assert_eq!(failure.kind, FailureKind::Refused);
    assert!(
        failure.message.contains(".agent/plan.md does not read"),
        "{}",
        failure.message
    );
    assert!(!release.exists());
    eventually("the first gate to start", || started.is_file()).await;
    assert!(
        matches!(first.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
        "the first gate must still be running when the buffered broken plan is refused"
    );

    std::fs::write(&release, "").unwrap();
    assert_eq!(recorded(first).await.result.outcome, GateOutcome::Passed);
    service.abort();
}

#[tokio::test]
async fn a_readable_plan_still_waits_its_turn() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let readable = rig.worktree(2);
    std::fs::create_dir_all(readable.join(".agent")).unwrap();
    std::fs::write(
        readable.join(".agent/plan.md"),
        "1. Work\n[x] 1.1 Fix\n    Files: README.md\n",
    )
    .unwrap();
    let started = rig.home.root().join("started");
    let release = rig.home.root().join("release");
    let (queue, lanes) = lanes();
    let blocked = format!("touch {started:?}; while [ ! -e {release:?} ]; do sleep 0.05; done");
    let (first_job, mut first) = rig.job(1, &blocked, LONG);
    queue.enqueue(first_job).unwrap();
    let service = tokio::spawn(run_with_lanes_under(
        lanes,
        rig.parts(),
        GateConfiguration {
            build: Build::default(),
            verify: rig.verify,
        },
        rig.shutdown.clone(),
    ));

    eventually("the first gate to start", || started.is_file()).await;
    let (second_job, mut second) = rig.job(2, "true", LONG);
    queue.enqueue(second_job).unwrap();

    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut second)
            .await
            .is_err(),
        "a readable plan must wait for the running gate, not be answered at once"
    );
    assert!(
        matches!(first.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
        "the first gate must still be running while the second waits"
    );

    std::fs::write(&release, "").unwrap();
    assert_eq!(recorded(first).await.result.outcome, GateOutcome::Passed);
    assert_eq!(recorded(second).await.result.outcome, GateOutcome::Passed);
    service.abort();
}

#[tokio::test]
async fn a_member_gate_that_is_ready_with_a_reviewer_gate_starts_before_it_on_a_free_slot() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(2);
    rig.worktree(4);
    let mut state = crate::fixtures::team_state();
    state
        .find_task_mut(&task(4))
        .unwrap()
        .1
        .begin_run(crate::fixtures::run(4), crate::fixtures::at(1), None)
        .unwrap();
    rig.store.save(&state).await.unwrap();
    let order = rig.home.root().join("order");
    let (queue, lanes) = lanes();
    let (reviewer_job, reviewer) = rig.job(4, &appending(&order, None), LONG);
    queue.enqueue(reviewer_job).unwrap();
    let (member_job, member) = rig.job(2, &appending(&order, None), LONG);
    queue.enqueue(member_job).unwrap();
    let service = tokio::spawn(run_with_lanes_under(
        lanes,
        rig.parts(),
        GateConfiguration {
            build: Build::default(),
            verify: rig.verify,
        },
        rig.shutdown.clone(),
    ));

    assert_eq!(recorded(member).await.result.outcome, GateOutcome::Passed);
    assert_eq!(recorded(reviewer).await.result.outcome, GateOutcome::Passed);
    assert_eq!(order_of(&order), vec![task(2).to_string(), task(4).to_string()]);
    service.abort();
}

// ---- stage jobs --------------------------------------------------------------------------------------------------

/// A queue with its merge and stage lanes, the service's gate lanes, and the stage receiver.
fn stage_lanes() -> (GateQueue, GateLanes, mpsc::Receiver<StageJob>) {
    let (queue, jobs) = GateQueue::new();
    let (queue, merge) = queue.with_merge_lane();
    let (queue, stages) = queue.with_stage_lane();
    (queue, GateLanes { jobs, merge }, stages)
}

/// A stage job of task `n` with `checks` at the task's current commit.
fn stage_job(
    rig: &Rig,
    n: u32,
    checks: Vec<StageCheckJob>,
) -> (StageJob, oneshot::Receiver<Result<Vec<StageCheckRecord>, Failure>>) {
    let tree = rig.home.worktree_dir(&repo(), &task(n));
    let commit = CommitId::from_str(&git(&tree, &["rev-parse", "HEAD"])).unwrap();
    let (reply, answer) = oneshot::channel();
    let job = StageJob {
        task: task(n),
        team: team_id(1),
        source: abs(&tree),
        stage: agent_core::config::StageName::AfterPrMerged,
        commit,
        checks,
        again: RunAgain::Never,
        cancel: rig.shutdown.child_token(),
        reply,
        round: None,
        ticket: None,
    };
    (job, answer)
}

/// Starts a service that takes stage jobs on its stage lane.
fn start_stage_service(rig: &Rig, lanes: GateLanes, stage_jobs: mpsc::Receiver<StageJob>) -> JoinHandle<()> {
    start_stage_service_with_history(rig, lanes, stage_jobs, History::disabled())
}

/// Starts a service that takes stage jobs on its stage lane and records gates in `history`.
fn start_stage_service_with_history(
    rig: &Rig,
    lanes: GateLanes,
    stage_jobs: mpsc::Receiver<StageJob>,
    history: History,
) -> JoinHandle<()> {
    let (_, census) = mpsc::channel(QUEUE);
    let task_git = agent_runtime::git::task::TaskGit::new(rig.home.clone());
    tokio::spawn(run_lanes(
        lanes,
        census,
        rig.parts(),
        ServiceSupport {
            history,
            task_git,
            texts: None,
            stage_jobs,
        },
        GateConfiguration {
            build: Build::default(),
            verify: rig.verify,
        },
        rig.shutdown.clone(),
    ))
}

#[tokio::test]
async fn a_stage_check_past_its_timeout_is_recorded_as_timed_out() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service(&rig, lanes, stage_jobs);
    let checks = vec![
        StageCheckJob {
            name: "slow".parse().unwrap(),
            run: sh("sleep 5"),
            timeout: Duration::from_secs(1),
            token: None,
            needs: Vec::new(),
        },
        StageCheckJob {
            name: "next".parse().unwrap(),
            run: sh("exit 0"),
            timeout: LONG,
            token: None,
            needs: Vec::new(),
        },
    ];
    let (job, answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(job).unwrap();

    let records = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap().unwrap();

    assert_eq!(records.len(), 2);
    assert_eq!(records[0].outcome, StageCheckOutcome::TimedOut);
    assert_eq!(records[0].exit_code, None);
    assert_eq!(records[1].outcome, StageCheckOutcome::Passed);
    assert_eq!(
        records[0].log.as_path().file_name().and_then(|name| name.to_str()),
        Some("stage-1.log")
    );
    assert_eq!(
        records[1].log.as_path().file_name().and_then(|name| name.to_str()),
        Some("stage-2.log")
    );
    assert!(records[0].log.as_path().is_file());
    assert!(records[1].log.as_path().is_file());
    let saved = rig.store.load_stage_records(&task(1)).await.unwrap();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0].outcome, StageCheckOutcome::TimedOut);
    assert_eq!(saved[1].outcome, StageCheckOutcome::Passed);
    service.abort();
}

#[tokio::test]
async fn stage_check_rows_record_their_outcome_level_and_timed_out_has_no_exit_code() {
    use agent_core::config::Secrets;
    use agent_core::history::MaxTextBytes;
    use agent_core::log::{LogEvent, LogLevel};
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Reader, Setup, TracingReporter};
    use tracing_subscriber::layer::SubscriberExt;

    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let db = HistoryDb::open(&rig.home.history_file(), MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(rig.clock.clone()),
        Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch = tracing::Dispatch::new(tracing_subscriber::registry().with(layer));
    let (queue, lanes, stage_jobs) = stage_lanes();
    let (_, census) = mpsc::channel(QUEUE);
    let task_git = agent_runtime::git::task::TaskGit::new(rig.home.clone());
    let service = tokio::spawn(tracing::instrument::WithSubscriber::with_subscriber(
        run_lanes(
            lanes,
            census,
            rig.parts(),
            ServiceSupport {
                history: started.history.clone(),
                task_git,
                texts: None,
                stage_jobs,
            },
            GateConfiguration {
                build: Build::default(),
                verify: rig.verify,
            },
            rig.shutdown.clone(),
        ),
        dispatch,
    ));
    let checks = vec![
        StageCheckJob {
            name: "pass".parse().unwrap(),
            run: sh("exit 0"),
            timeout: LONG,
            token: None,
            needs: Vec::new(),
        },
        StageCheckJob {
            name: "slow".parse().unwrap(),
            run: sh("sleep 5"),
            timeout: Duration::from_secs(1),
            token: None,
            needs: Vec::new(),
        },
    ];
    let (job, answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(job).unwrap();

    let records = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap().unwrap();
    rig.shutdown.cancel();
    tokio::time::timeout(PATIENCE, service).await.unwrap().unwrap();
    started.writer.close().unwrap();

    assert_eq!(records.len(), 2);
    let logs = Reader::open(&rig.home.history_file()).unwrap().daemon_logs().unwrap();
    let rows: Vec<_> = logs
        .iter()
        .filter(|row| row.event() == LogEvent::StageCheckFinished)
        .collect();
    assert_eq!(rows.len(), 2, "{logs:?}");
    let passed = rows
        .iter()
        .find(|row| row.fields().get("check").and_then(serde_json::Value::as_str) == Some("pass"))
        .expect("a row for the passed check");
    let timed_out = rows
        .iter()
        .find(|row| row.fields().get("check").and_then(serde_json::Value::as_str) == Some("slow"))
        .expect("a row for the timed-out check");
    assert_eq!(passed.level(), LogLevel::Info, "{passed:?}");
    assert_eq!(timed_out.level(), LogLevel::Warn, "{timed_out:?}");
    assert_eq!(
        passed.fields().get("outcome").and_then(serde_json::Value::as_str),
        Some("passed")
    );
    assert!(passed.fields().get("exit_code").is_none(), "{passed:?}");
    assert_eq!(
        timed_out.fields().get("outcome").and_then(serde_json::Value::as_str),
        Some("timed_out")
    );
    assert!(timed_out.fields().get("exit_code").is_none(), "{timed_out:?}");
}

#[tokio::test]
async fn a_stage_job_with_a_task_worktree_source_whose_identity_record_is_missing_is_refused_and_records_nothing() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    let tree = rig.worktree(1);
    let record = agent_runtime::git::identity::record_path(&rig.home, &tree).unwrap();
    std::fs::remove_file(record).unwrap();
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service(&rig, lanes, stage_jobs);
    let checks = vec![StageCheckJob {
        name: "head".parse().unwrap(),
        run: sh("exit 0"),
        timeout: LONG,
        token: None,
        needs: Vec::new(),
    }];
    let (job, answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(job).unwrap();

    let answer = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap();
    let failure = answer.expect_err("a task worktree source without its identity record must be refused");

    assert_eq!(failure.kind, FailureKind::Refused);
    assert!(!rig.home.stages_file(&task(1)).exists());
    service.abort();
}

#[tokio::test]
async fn a_recorded_check_is_not_run_again_at_the_same_commit() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let counter = rig.home.root().join("stage-counter");
    let script = format!("echo run >> {counter:?}");
    let checks = vec![StageCheckJob {
        name: "count".parse().unwrap(),
        run: sh(&script),
        timeout: LONG,
        token: None,
        needs: Vec::new(),
    }];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service(&rig, lanes, stage_jobs);

    let (first_job, first_answer) = stage_job(&rig, 1, checks.clone());
    queue.enqueue_stage(first_job).unwrap();
    let first = tokio::time::timeout(PATIENCE, first_answer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.len(), 1);
    let (second_job, second_answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(second_job).unwrap();
    let second = tokio::time::timeout(PATIENCE, second_answer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert_eq!(second.len(), 0);
    assert_eq!(std::fs::read_to_string(&counter).unwrap().lines().count(), 1);
    assert_eq!(rig.store.load_stage_records(&task(1)).await.unwrap().len(), 1);
    service.abort();
}

#[tokio::test]
async fn a_failed_check_is_not_run_again_when_never_asked() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let counter = rig.home.root().join("stage-counter");
    let script = format!("echo run >> {counter:?}; exit 1");
    let checks = vec![StageCheckJob {
        name: "count".parse().unwrap(),
        run: sh(&script),
        timeout: LONG,
        token: None,
        needs: Vec::new(),
    }];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service(&rig, lanes, stage_jobs);

    let (first_job, first_answer) = stage_job(&rig, 1, checks.clone());
    queue.enqueue_stage(first_job).unwrap();
    let first = tokio::time::timeout(PATIENCE, first_answer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].outcome, StageCheckOutcome::Failed);
    assert_eq!(first[0].exit_code, Some(1));

    let (second_job, second_answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(second_job).unwrap();
    let second = tokio::time::timeout(PATIENCE, second_answer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert_eq!(second.len(), 0);
    assert_eq!(std::fs::read_to_string(&counter).unwrap().lines().count(), 1);
    let saved = rig.store.load_stage_records(&task(1)).await.unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].outcome, StageCheckOutcome::Failed);
    assert_eq!(saved[0].exit_code, Some(1));
    service.abort();
}

#[tokio::test]
async fn a_failed_check_runs_again_when_asked_and_its_record_is_replaced() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let counter = rig.home.root().join("stage-counter");
    let marker = rig.home.root().join("stage-pass");
    let script = format!("echo run >> {counter:?}; if [ -e {marker:?} ]; then exit 0; else exit 1; fi");
    let checks = vec![StageCheckJob {
        name: "count".parse().unwrap(),
        run: sh(&script),
        timeout: LONG,
        token: None,
        needs: Vec::new(),
    }];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service(&rig, lanes, stage_jobs);

    let (first_job, first_answer) = stage_job(&rig, 1, checks.clone());
    queue.enqueue_stage(first_job).unwrap();
    let first = tokio::time::timeout(PATIENCE, first_answer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].outcome, StageCheckOutcome::Failed);
    assert_eq!(first[0].exit_code, Some(1));

    std::fs::write(&marker, "pass").unwrap();
    let (mut second_job, second_answer) = stage_job(&rig, 1, checks);
    second_job.again = RunAgain::Failed;
    queue.enqueue_stage(second_job).unwrap();
    let second = tokio::time::timeout(PATIENCE, second_answer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert_eq!(second.len(), 1);
    assert_eq!(second[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(second[0].exit_code, Some(0));
    assert_eq!(std::fs::read_to_string(&counter).unwrap().lines().count(), 2);
    let saved = rig.store.load_stage_records(&task(1)).await.unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].check.as_str(), "count");
    assert_eq!(saved[0].commit, second[0].commit);
    assert_eq!(saved[0].outcome, StageCheckOutcome::Passed);
    service.abort();
}

#[tokio::test]
async fn a_timed_out_check_runs_again_when_asked_and_its_record_is_replaced() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let counter = rig.home.root().join("stage-counter");
    let marker = rig.home.root().join("stage-pass");
    let script = format!("echo run >> {counter:?}; if [ -e {marker:?} ]; then exit 0; fi; sleep 5");
    let checks = vec![StageCheckJob {
        name: "slow".parse().unwrap(),
        run: sh(&script),
        timeout: Duration::from_secs(1),
        token: None,
        needs: Vec::new(),
    }];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service(&rig, lanes, stage_jobs);

    let (first_job, first_answer) = stage_job(&rig, 1, checks.clone());
    queue.enqueue_stage(first_job).unwrap();
    let first = tokio::time::timeout(PATIENCE, first_answer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].outcome, StageCheckOutcome::TimedOut);
    assert_eq!(first[0].exit_code, None);

    std::fs::write(&marker, "pass").unwrap();
    let (mut second_job, second_answer) = stage_job(&rig, 1, checks);
    second_job.again = RunAgain::Failed;
    queue.enqueue_stage(second_job).unwrap();
    let second = tokio::time::timeout(PATIENCE, second_answer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert_eq!(second.len(), 1);
    assert_eq!(second[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(std::fs::read_to_string(&counter).unwrap().lines().count(), 2);
    let saved = rig.store.load_stage_records(&task(1)).await.unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].check.as_str(), "slow");
    assert_eq!(saved[0].outcome, StageCheckOutcome::Passed);
    service.abort();
}

#[tokio::test]
async fn a_passed_check_is_not_run_again_even_when_failed_ones_are() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let ok_counter = rig.home.root().join("ok-counter");
    let bad_counter = rig.home.root().join("bad-counter");
    let marker = rig.home.root().join("bad-pass");
    let ok_script = format!("echo run >> {ok_counter:?}");
    let bad_script = format!("echo run >> {bad_counter:?}; if [ -e {marker:?} ]; then exit 0; else exit 1; fi");
    let checks = vec![
        StageCheckJob {
            name: "ok".parse().unwrap(),
            run: sh(&ok_script),
            timeout: LONG,
            token: None,
            needs: Vec::new(),
        },
        StageCheckJob {
            name: "bad".parse().unwrap(),
            run: sh(&bad_script),
            timeout: LONG,
            token: None,
            needs: Vec::new(),
        },
    ];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service(&rig, lanes, stage_jobs);

    let (first_job, first_answer) = stage_job(&rig, 1, checks.clone());
    queue.enqueue_stage(first_job).unwrap();
    let first = tokio::time::timeout(PATIENCE, first_answer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(first[1].outcome, StageCheckOutcome::Failed);

    std::fs::write(&marker, "pass").unwrap();
    let (mut second_job, second_answer) = stage_job(&rig, 1, checks);
    second_job.again = RunAgain::Failed;
    queue.enqueue_stage(second_job).unwrap();
    let second = tokio::time::timeout(PATIENCE, second_answer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert_eq!(second.len(), 2);
    assert_eq!(second[0].check.as_str(), "ok");
    assert_eq!(second[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(second[1].check.as_str(), "bad");
    assert_eq!(second[1].outcome, StageCheckOutcome::Passed);
    assert_eq!(std::fs::read_to_string(&ok_counter).unwrap().lines().count(), 1);
    assert_eq!(std::fs::read_to_string(&bad_counter).unwrap().lines().count(), 2);
    let saved = rig.store.load_stage_records(&task(1)).await.unwrap();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0].check.as_str(), "ok");
    assert_eq!(saved[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(saved[1].check.as_str(), "bad");
    assert_eq!(saved[1].outcome, StageCheckOutcome::Passed);
    service.abort();
}

#[tokio::test]
async fn the_reply_lists_skipped_checks_too() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let counter = rig.home.root().join("stage-counter");
    let script = format!("echo run >> {counter:?}");
    let checks = vec![
        StageCheckJob {
            name: "first".parse().unwrap(),
            run: sh(&script),
            timeout: LONG,
            token: None,
            needs: Vec::new(),
        },
        StageCheckJob {
            name: "second".parse().unwrap(),
            run: sh(&script),
            timeout: LONG,
            token: None,
            needs: Vec::new(),
        },
    ];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service(&rig, lanes, stage_jobs);

    let (first_job, first_answer) = stage_job(&rig, 1, checks.clone());
    queue.enqueue_stage(first_job).unwrap();
    let first = tokio::time::timeout(PATIENCE, first_answer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.len(), 2);

    let (mut second_job, second_answer) = stage_job(&rig, 1, checks);
    second_job.again = RunAgain::Failed;
    queue.enqueue_stage(second_job).unwrap();
    let second = tokio::time::timeout(PATIENCE, second_answer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert_eq!(second.len(), 2);
    assert_eq!(second[0].check.as_str(), "first");
    assert_eq!(second[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(second[1].check.as_str(), "second");
    assert_eq!(second[1].outcome, StageCheckOutcome::Passed);
    assert_eq!(std::fs::read_to_string(&counter).unwrap().lines().count(), 2);
    let saved = rig.store.load_stage_records(&task(1)).await.unwrap();
    assert_eq!(saved.len(), 2);
    service.abort();
}

#[tokio::test]
async fn the_reply_lists_only_checks_of_the_job() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let counter = rig.home.root().join("stage-counter");
    let checks = vec![StageCheckJob {
        name: "wanted".parse().unwrap(),
        run: sh(&format!("echo run >> {counter:?}")),
        timeout: LONG,
        token: None,
        needs: Vec::new(),
    }];
    let (mut job, answer) = stage_job(&rig, 1, checks);
    let commit = job.commit.clone();
    let other_commit = "ffffffffffffffffffffffffffffffffffffffff".parse().unwrap();
    let log = rig.home.stage_log(&task(1), std::num::NonZeroU32::new(1).unwrap());
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::fs::write(&log, "recorded\n").unwrap();
    let log = abs(&log);
    let at = crate::fixtures::at(20);
    let records = vec![
        StageCheckRecord::new(
            StageName::AfterPrMerged,
            "wanted".parse().unwrap(),
            commit.clone(),
            StageCheckResult::Passed,
            log.clone(),
            at,
        ),
        StageCheckRecord::new(
            StageName::BeforePrPublished,
            "wanted".parse().unwrap(),
            commit.clone(),
            StageCheckResult::Passed,
            log.clone(),
            at,
        ),
        StageCheckRecord::new(
            StageName::AfterPrMerged,
            "wanted".parse().unwrap(),
            other_commit,
            StageCheckResult::Passed,
            log.clone(),
            at,
        ),
        StageCheckRecord::new(
            StageName::AfterPrMerged,
            "other".parse().unwrap(),
            commit,
            StageCheckResult::Passed,
            log,
            at,
        ),
    ];
    rig.store.save_stage_records(&task(1), &records).await.unwrap();
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service(&rig, lanes, stage_jobs);

    job.again = RunAgain::Failed;
    queue.enqueue_stage(job).unwrap();
    let reply = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap().unwrap();

    assert_eq!(reply, vec![records[0].clone()]);
    assert!(!counter.exists());
    let saved = rig.store.load_stage_records(&task(1)).await.unwrap();
    assert_eq!(saved, records);
    service.abort();
}

#[tokio::test]
async fn a_cancelled_stage_job_writes_nothing() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let counter = rig.home.root().join("stage-counter");
    let checks = vec![StageCheckJob {
        name: "count".parse().unwrap(),
        run: sh(&format!("echo run >> {counter:?}")),
        timeout: LONG,
        token: None,
        needs: Vec::new(),
    }];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service(&rig, lanes, stage_jobs);
    let (job, answer) = stage_job(&rig, 1, checks);
    job.cancel.cancel();
    queue.enqueue_stage(job).unwrap();

    let failure = tokio::time::timeout(PATIENCE, answer)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();

    assert_eq!(failure.kind, FailureKind::Conflict);
    assert!(!counter.exists());
    assert!(!rig.home.stages_file(&task(1)).exists());
    assert!(!rig.home.stage_log(&task(1), NonZeroU32::new(1).unwrap()).exists());
    service.abort();
}

#[tokio::test]
async fn a_stage_job_writes_no_gate_record_and_does_not_count_as_a_gate_for_reuse() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let counter = rig.home.root().join("runs");
    let script = format!("echo run >> {counter:?}");
    let checks = vec![StageCheckJob {
        name: "count".parse().unwrap(),
        run: sh(&script),
        timeout: LONG,
        token: None,
        needs: Vec::new(),
    }];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service(&rig, lanes, stage_jobs);
    let (job, answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(job).unwrap();

    let records = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap().unwrap();

    assert_eq!(records.len(), 1);
    assert!(!rig.home.gate_record_file(&task(1)).exists());
    let (gate_job, gate_answer) = rig.job(1, &script, LONG);
    queue.enqueue(gate_job).unwrap();
    let gate = recorded(gate_answer).await;
    assert_eq!(gate.result.outcome, GateOutcome::Passed);
    assert_eq!(std::fs::read_to_string(&counter).unwrap().lines().count(), 2);
    assert!(rig.home.gate_record_file(&task(1)).exists());
    service.abort();
}

#[tokio::test]
async fn a_stage_job_adds_no_gate_history_event() {
    use agent_core::history::{HistoryEvent, MaxTextBytes, Record, TeamStart};
    use agent_runtime::history::{History, HistoryDb, Reader, Setup, Store, TracingReporter};

    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let mut db = HistoryDb::open(&rig.home.history_file(), MaxTextBytes::default()).unwrap();
    db.write(&[Record::Team(Box::new(TeamStart {
        team: team_id(1),
        at: crate::fixtures::at(0),
        repo: "example".to_owned(),
        base_branch: "main".parse().unwrap(),
        merge: agent_core::state::MergeMode::NoMerge,
        task_list: "Run a stage.".to_owned(),
        plan: Vec::new(),
    }))])
    .unwrap();
    let recorded_history = History::start(
        db,
        Setup {
            reporter: Arc::new(TracingReporter),
            capacity: 100.try_into().unwrap(),
        },
    )
    .unwrap();
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service_with_history(&rig, lanes, stage_jobs, recorded_history.history.clone());
    let checks = vec![StageCheckJob {
        name: "head".parse().unwrap(),
        run: sh("exit 0"),
        timeout: LONG,
        token: None,
        needs: Vec::new(),
    }];
    let (job, answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(job).unwrap();

    let records = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap().unwrap();

    assert_eq!(records.len(), 1);
    rig.shutdown.cancel();
    tokio::time::timeout(PATIENCE, service).await.unwrap().unwrap();
    recorded_history.writer.close().unwrap();
    assert!(!rig.home.gate_record_file(&task(1)).exists());
    let history = Reader::open(&rig.home.history_file())
        .unwrap()
        .team_records(&team_id(1))
        .unwrap();
    assert!(
        history.iter().all(|row| !matches!(
            &row.record,
            Record::Event(event) if matches!(event.event, HistoryEvent::Gate { .. })
        )),
        "{history:?}"
    );
}

#[tokio::test]
async fn a_check_runs_again_at_a_second_commit_in_its_own_checkout() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    let tree = rig.worktree(1);
    let first_commit = CommitId::from_str(&git(&tree, &["rev-parse", "HEAD"])).unwrap();
    std::fs::write(tree.join("second.txt"), "two\n").unwrap();
    git(&tree, &["add", "second.txt"]);
    git(&tree, &["commit", "-m", "second"]);
    let second_commit = CommitId::from_str(&git(&tree, &["rev-parse", "HEAD"])).unwrap();
    assert_ne!(first_commit, second_commit);

    let counter = rig.home.root().join("stage-counter");
    let heads = rig.home.root().join("stage-heads");
    let script = format!("echo run >> {counter:?}; git rev-parse HEAD >> {heads:?}");
    let checks = vec![StageCheckJob {
        name: "head".parse().unwrap(),
        run: sh(&script),
        timeout: LONG,
        token: None,
        needs: Vec::new(),
    }];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service(&rig, lanes, stage_jobs);

    let (reply, first_answer) = oneshot::channel();
    queue
        .enqueue_stage(StageJob {
            task: task(1),
            team: team_id(1),
            source: abs(&tree),
            stage: agent_core::config::StageName::AfterPrMerged,
            commit: first_commit.clone(),
            checks: checks.clone(),
            again: RunAgain::Never,
            cancel: rig.shutdown.child_token(),
            reply,
            round: None,
            ticket: None,
        })
        .unwrap();
    let first = tokio::time::timeout(PATIENCE, first_answer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].commit, first_commit);
    assert_eq!(
        std::fs::read_to_string(&heads).unwrap(),
        format!("{}\n", first_commit.as_str())
    );

    let (second_job, second_answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(second_job).unwrap();
    let second = tokio::time::timeout(PATIENCE, second_answer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].commit, second_commit);
    assert_eq!(std::fs::read_to_string(&counter).unwrap().lines().count(), 2);
    assert_eq!(
        std::fs::read_to_string(&heads).unwrap(),
        format!("{}\n{}\n", first_commit.as_str(), second_commit.as_str())
    );
    let saved = rig.store.load_stage_records(&task(1)).await.unwrap();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0].commit, first_commit);
    assert_eq!(saved[1].commit, second_commit);
    service.abort();
}

#[test]
fn a_stage_job_is_counted_under_its_round_until_it_is_answered() {
    let ledger = StageLedger::default();
    let round: agent_core::ids::RoundId = "round-20261111-153001-q1w2".parse().unwrap();
    ledger.add(&round);

    assert_eq!(ledger.rounds(), vec![round.clone()]);

    ledger.done(&round);
    assert_eq!(ledger.rounds(), Vec::<agent_core::ids::RoundId>::new());
}

/// A stage job of `round` that no service takes; the queue counts it when it is queued.
fn stage_job_of_round(round: &RoundId) -> StageJob {
    let (reply, _answer) = oneshot::channel();
    StageJob {
        task: task(1),
        team: team_id(1),
        source: abs(Path::new("/nonexistent/checkout")),
        stage: agent_core::config::StageName::BeforeTaskCloses,
        commit: CommitId::from_str("0123456789abcdef0123456789abcdef01234567").unwrap(),
        checks: Vec::new(),
        again: RunAgain::Never,
        cancel: CancellationToken::new(),
        reply,
        ticket: None,
        round: Some(round.clone()),
    }
}

#[test]
fn a_stage_job_of_a_round_stops_counting_when_it_is_dropped_unserved() {
    let (queue, _lanes, mut stages) = stage_lanes();
    let round: RoundId = "round-20261111-153001-q1w2".parse().unwrap();
    queue.enqueue_stage(stage_job_of_round(&round)).unwrap();
    assert_eq!(queue.stage_ledger().rounds(), vec![round.clone()]);

    // The job leaves the queue without being answered, as when a service stops before it takes the job.
    drop(stages.try_recv().expect("the job is queued"));

    assert_eq!(queue.stage_ledger().rounds(), Vec::<RoundId>::new());
}

#[test]
fn a_stage_job_the_queue_refuses_is_not_counted() {
    let (queue, _lanes, _stages) = stage_lanes();
    let queued: RoundId = "round-20261111-153001-q1w2".parse().unwrap();
    let refused: RoundId = "round-20261111-153002-q1w2".parse().unwrap();
    for _ in 0..QUEUE {
        queue.enqueue_stage(stage_job_of_round(&queued)).unwrap();
    }

    let result = queue.enqueue_stage(stage_job_of_round(&refused));

    assert!(matches!(result, Err(StageNotQueued::Full)));
    assert_eq!(queue.stage_ledger().rounds(), vec![queued]);
}

#[tokio::test]
async fn a_stage_job_of_a_round_is_counted_until_the_service_answers_it() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let round: RoundId = "round-20261111-153001-q1w2".parse().unwrap();
    let checks = vec![StageCheckJob {
        name: "pass".parse().unwrap(),
        run: sh("true"),
        timeout: LONG,
        token: None,
        needs: Vec::new(),
    }];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let (job, answer) = stage_job(&rig, 1, checks);
    queue
        .enqueue_stage(StageJob {
            round: Some(round.clone()),
            ..job
        })
        .unwrap();
    // No service takes the job yet, so the count is certain.
    assert_eq!(queue.stage_ledger().rounds(), vec![round.clone()]);

    let service = start_stage_service(&rig, lanes, stage_jobs);
    let records = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap().unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(queue.stage_ledger().rounds(), Vec::<RoundId>::new());
    service.abort();
}

/// A stage job takes the command checks and leaves the agent checks out: an agent check is read and validated, but it
/// records nothing, so it must not hold a stage.
#[test]
fn a_stage_job_takes_command_checks_and_leaves_agent_checks_out() {
    let command = stage_check("site", "true");
    let agent: agent_core::config::StageCheck = serde_json::from_value(serde_json::json!({
        "name": "judge",
        "kind": "agent",
        "checklist": "cl.md",
    }))
    .expect("an agent check");

    let command_job = StageCheckJob::from_check(&command).expect("a command check has a job");
    assert_eq!(command_job.name.as_str(), "site");
    assert!(
        StageCheckJob::from_check(&agent).is_none(),
        "an agent check has no stage job"
    );

    let jobs: Vec<StageCheckJob> = [command, agent].iter().filter_map(StageCheckJob::from_check).collect();
    assert_eq!(jobs.len(), 1, "only the command check is queued");
    assert_eq!(jobs[0].name.as_str(), "site");
}

const STAGE_TOKEN_CONFIG: &str = r#"
[agents.codex]
cli = "codex"

[tiers]
normal = ["codex"]

[repos.team-agents]
base_branch = "main"
gate = ["true"]
"#;

/// Loads settings for a stage-token test from a rules file and a secrets file in the rig's home.
async fn stage_token_settings(rig: &Rig, rules: &str, secrets: &str) -> Arc<agent_runtime::settings::Settings> {
    use std::os::unix::fs::PermissionsExt as _;

    let home = &rig.home;
    std::fs::write(home.config_file(), STAGE_TOKEN_CONFIG).unwrap();
    std::fs::create_dir_all(home.rules_dir()).unwrap();
    std::fs::write(home.rules_dir().join("team-agents.toml"), rules).unwrap();
    let path = home.secrets_file();
    std::fs::write(&path, secrets).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    Arc::new(agent_runtime::settings::Settings::load(home).await.unwrap())
}

#[tokio::test]
async fn a_token_name_missing_from_secrets_stops_the_start() {
    let rig = Rig::new().await;
    let home = &rig.home;
    std::fs::write(home.config_file(), STAGE_TOKEN_CONFIG).unwrap();
    std::fs::create_dir_all(home.rules_dir()).unwrap();
    let rule = home.rules_dir().join("team-agents.toml");
    std::fs::write(
        &rule,
        "[repo.stages]\nafter_pr_merged = [{ name = \"deploy\", run = [\"true\"], token = \"deploy\" }]\n",
    )
    .unwrap();
    let secrets = home.secrets_file();
    std::fs::write(&secrets, "[stage_tokens]\nother = \"other-token\"\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&secrets, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    let error = agent_runtime::settings::Settings::load(home)
        .await
        .expect_err("a stage check token absent from secrets must stop the start");

    let agent_runtime::settings::SettingsError::Config { path, source } = &error else {
        panic!("expected a configuration error, got {error:?}");
    };
    assert_eq!(path, &rule);
    let message = source.to_string();
    assert!(message.contains("after_pr_merged"), "{message}");
    assert!(message.contains("deploy"), "{message}");
    assert!(message.contains("token"), "{message}");
}

#[tokio::test]
async fn the_check_gets_its_token_and_others_do_not() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    rig.store.save(&crate::fixtures::team_state()).await.unwrap();
    let settings = stage_token_settings(
        &rig,
        "[repo.stages]\nafter_pr_merged = [\n  { name = \"deploy\", run = [\"true\"], token = \"deploy\" },\n  { name = \"plain\", run = [\"true\"] },\n]\n",
        "[stage_tokens]\ndeploy = \"stage-token-value-123\"\n",
    )
    .await;
    let with_file = rig.home.root().join("with-token");
    let without_file = rig.home.root().join("without-token");
    let with_script = format!(
        "printf '%s' \"${{AGENT_STAGE_TOKEN-unset}}\" > '{}'",
        with_file.display()
    );
    let without_script = format!(
        "printf '%s' \"${{AGENT_STAGE_TOKEN-unset}}\" > '{}'",
        without_file.display()
    );
    let with_token: agent_core::config::StageCheck = serde_json::from_value(serde_json::json!({
        "name": "deploy",
        "run": ["sh", "-c", with_script],
        "timeout_minutes": 1,
        "token": "deploy",
    }))
    .unwrap();
    let without_token: agent_core::config::StageCheck = serde_json::from_value(serde_json::json!({
        "name": "plain",
        "run": ["sh", "-c", without_script],
        "timeout_minutes": 1,
    }))
    .unwrap();
    let checks = vec![
        StageCheckJob::from_check(&with_token).expect("a command check has a job"),
        StageCheckJob::from_check(&without_token).expect("a command check has a job"),
    ];
    let mut service = Service::new(rig.parts())
        .with_verification(rig.verify, probe_kernel())
        .with_settings(settings);
    let (mut job, _answer) = stage_job(&rig, 1, checks);
    job.team = team_id(0);

    let records = service.execute_stage(&job).await.unwrap();

    assert_eq!(records.len(), 2);
    assert_eq!(std::fs::read_to_string(with_file).unwrap(), "stage-token-value-123");
    assert_eq!(std::fs::read_to_string(without_file).unwrap(), "unset");
}

#[tokio::test]
async fn the_token_value_is_masked_in_the_stage_log() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    rig.store.save(&crate::fixtures::team_state()).await.unwrap();
    let settings = stage_token_settings(
        &rig,
        "[repo.stages]\nafter_pr_merged = [{ name = \"deploy\", run = [\"true\"], token = \"deploy\" }]\n",
        "[stage_tokens]\ndeploy = \"mask-me-9f3a\"\n",
    )
    .await;
    let script = "printf 'first=%s\\n' \"$AGENT_STAGE_TOKEN\"; printf 'twice %s %s\\n' \"$AGENT_STAGE_TOKEN\" \"$AGENT_STAGE_TOKEN\"; printf '%09000d' 0 | tr '0' 'x'; printf ' %s\\n' \"$AGENT_STAGE_TOKEN\"";
    let check: agent_core::config::StageCheck = serde_json::from_value(serde_json::json!({
        "name": "deploy",
        "run": ["sh", "-c", script],
        "timeout_minutes": 1,
        "token": "deploy",
    }))
    .unwrap();
    let checks = vec![StageCheckJob::from_check(&check).expect("a command check has a job")];
    let mut service = Service::new(rig.parts())
        .with_verification(rig.verify, probe_kernel())
        .with_settings(settings);
    let (mut job, _answer) = stage_job(&rig, 1, checks);
    job.team = team_id(0);

    let records = service.execute_stage(&job).await.unwrap();

    assert_eq!(records.len(), 1);
    let log = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    assert!(log.contains("first=***\n"), "{log}");
    assert!(log.contains("twice *** ***\n"), "{log}");
    assert!(!log.contains("mask-me-9f3a"), "{log}");
    assert!(log.lines().any(|line| line.ends_with(" ***")), "{log}");
    assert!(!format!("{:?}", records[0]).contains("mask-me-9f3a"));
}

#[tokio::test]
async fn the_token_value_is_masked_on_stderr_and_without_a_final_newline() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    rig.store.save(&crate::fixtures::team_state()).await.unwrap();
    let settings = stage_token_settings(
        &rig,
        "[repo.stages]\nafter_pr_merged = [{ name = \"deploy\", run = [\"true\"], token = \"deploy\" }]\n",
        "[stage_tokens]\ndeploy = \"mask-me-stderr-4b2c\"\n",
    )
    .await;
    let script = "printf 'err=%s\\n' \"$AGENT_STAGE_TOKEN\" >&2; printf 'tail=%s' \"$AGENT_STAGE_TOKEN\"";
    let check: agent_core::config::StageCheck = serde_json::from_value(serde_json::json!({
        "name": "deploy",
        "run": ["sh", "-c", script],
        "timeout_minutes": 1,
        "token": "deploy",
    }))
    .unwrap();
    let checks = vec![StageCheckJob::from_check(&check).expect("a command check has a job")];
    let mut service = Service::new(rig.parts())
        .with_verification(rig.verify, probe_kernel())
        .with_settings(settings);
    let (mut job, _answer) = stage_job(&rig, 1, checks);
    job.team = team_id(0);

    let records = service.execute_stage(&job).await.unwrap();

    assert_eq!(records.len(), 1);
    let log = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    assert!(log.contains("err=***\n"), "{log}");
    assert!(log.contains("tail=***"), "{log}");
    assert!(!log.contains("mask-me-stderr-4b2c"), "{log}");
    assert!(!format!("{:?}", records[0]).contains("mask-me-stderr-4b2c"));
}

#[tokio::test]
async fn a_missing_stage_token_error_names_repo_stage_check_and_token() {
    let rig = Rig::new().await;
    let home = &rig.home;
    std::fs::write(home.config_file(), STAGE_TOKEN_CONFIG).unwrap();
    std::fs::create_dir_all(home.rules_dir()).unwrap();
    let rule = home.rules_dir().join("team-agents.toml");
    std::fs::write(
        &rule,
        "[repo.stages]\nafter_pr_merged = [{ name = \"deploy-check\", run = [\"true\"], token = \"deploy-token\" }]\n",
    )
    .unwrap();
    let secrets = home.secrets_file();
    std::fs::write(&secrets, "[stage_tokens]\nother = \"other-token\"\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&secrets, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    let error = agent_runtime::settings::Settings::load(home)
        .await
        .expect_err("a stage check token absent from secrets must stop the start");

    let agent_runtime::settings::SettingsError::Config { path, source } = &error else {
        panic!("expected a configuration error, got {error:?}");
    };
    assert_eq!(path, &rule);
    let agent_core::config::ConfigError::StageTokenMissing(missing) = source else {
        panic!("expected StageTokenMissing, got {source:?}");
    };
    assert_eq!(missing.repo.as_str(), "team-agents");
    assert_eq!(missing.stage, "after_pr_merged");
    assert_eq!(missing.check.as_str(), "deploy-check");
    assert_eq!(missing.token.as_str(), "deploy-token");
}

#[tokio::test]
async fn a_named_token_is_resolved_without_the_team_state() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    rig.store.save(&agent_core::state::State::new()).await.unwrap();
    let settings = stage_token_settings(
        &rig,
        "[repo.stages]\nafter_pr_merged = [{ name = \"deploy\", run = [\"true\"], token = \"deploy-token\" }]\n",
        "[stage_tokens]\ndeploy-token = \"stage-token-value-123\"\n",
    )
    .await;
    let marker = rig.home.root().join("token-seen");
    let script = format!("printf '%s' \"${{AGENT_STAGE_TOKEN-unset}}\" > '{}'", marker.display());
    let check: agent_core::config::StageCheck = serde_json::from_value(serde_json::json!({
        "name": "deploy",
        "run": ["sh", "-c", script],
        "timeout_minutes": 1,
        "token": "deploy-token",
    }))
    .unwrap();
    let checks = vec![StageCheckJob::from_check(&check).expect("a command check has a job")];
    let mut service = Service::new(rig.parts())
        .with_verification(rig.verify, probe_kernel())
        .with_settings(settings);
    let (mut job, _answer) = stage_job(&rig, 1, checks);
    job.team = team_id(0);

    let records = service.execute_stage(&job).await.unwrap();

    assert_eq!(records.len(), 1);
    assert_eq!(std::fs::read_to_string(marker).unwrap(), "stage-token-value-123");
}

#[tokio::test]
async fn a_named_token_missing_at_run_time_fails_the_stage() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    rig.store.save(&crate::fixtures::team_state()).await.unwrap();
    let settings = stage_token_settings(
        &rig,
        "[repo.stages]\nafter_pr_merged = [{ name = \"other\", run = [\"true\"] }]\n",
        "[stage_tokens]\nother-token = \"other-value\"\n",
    )
    .await;
    let marker = rig.home.root().join("token-stage-ran");
    let script = format!("printf ran > '{}'", marker.display());
    let check: agent_core::config::StageCheck = serde_json::from_value(serde_json::json!({
        "name": "deploy",
        "run": ["sh", "-c", script],
        "timeout_minutes": 1,
        "token": "deploy-token",
    }))
    .unwrap();
    let checks = vec![StageCheckJob::from_check(&check).expect("a command check has a job")];
    let mut service = Service::new(rig.parts())
        .with_verification(rig.verify, probe_kernel())
        .with_settings(settings);
    let (mut job, _answer) = stage_job(&rig, 1, checks);
    job.team = team_id(0);

    let error = service
        .execute_stage(&job)
        .await
        .expect_err("a named token must never silently disappear");

    assert!(
        matches!(
            error,
            GateError::StageTokenMissing { stage, ref check, ref token }
                if stage == "after_pr_merged" && check.as_str() == "deploy" && token.as_str() == "deploy-token"
        ),
        "{error:?}"
    );
    assert!(!marker.exists(), "the check must not run without its token");
}

/// Starts a stage lane service wired to `resources`.
fn start_stage_service_with_resources(
    rig: &Rig,
    lanes: GateLanes,
    stage_jobs: mpsc::Receiver<StageJob>,
    resources: Arc<crate::daemon::resources::Board>,
) -> JoinHandle<()> {
    let (_, census) = mpsc::channel(QUEUE);
    let task_git = agent_runtime::git::task::TaskGit::new(rig.home.clone());
    let history = History::disabled();
    tokio::spawn(run_lanes_with_resources(
        lanes,
        census,
        rig.parts(),
        ServiceSupport {
            history,
            task_git,
            texts: None,
            stage_jobs,
        },
        GateConfiguration {
            build: Build::default(),
            verify: rig.verify,
        },
        resources,
        rig.shutdown.clone(),
    ))
}

/// Waits until `board` reports at least `expected` waiters on `name`, or panics after `PATIENCE`.
async fn wait_for_resource_waiter(
    board: &crate::daemon::resources::Board,
    name: &agent_core::config::CheckName,
    expected: u32,
) {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    loop {
        if board
            .statuses()
            .iter()
            .any(|status| &status.name == name && status.waiting >= expected)
        {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {expected} waiter(s) on {name}: {:?}",
            board.statuses()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_check_that_needs_a_resource_waits_for_its_holder() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let rp2350: agent_core::config::CheckName = "rp2350".parse().unwrap();
    let limits = agent_core::decide::resources::Limits::new(Duration::from_secs(60), Duration::from_secs(60));
    let board = Arc::new(crate::daemon::resources::Board::new(
        BTreeMap::from([(rp2350.clone(), limits)]),
        BTreeMap::new(),
    ));
    let holder = agent_core::decide::resources::Caller {
        task: task(2),
        what: agent_core::decide::resources::Use::Command("flash".to_owned()),
        at: crate::fixtures::at(0),
    };
    assert!(matches!(
        board.acquire(&rp2350, holder).unwrap(),
        agent_core::decide::resources::Acquisition::Holds
    ));

    let marker = rig.home.root().join("flash-ran");
    let checks = vec![StageCheckJob {
        name: "flash-test".parse().unwrap(),
        run: sh(&format!("touch {marker:?}")),
        // Shorter than the hold below so passing proves the check's own timeout starts only when it runs.
        timeout: Duration::from_secs(2),
        token: None,
        needs: vec![rp2350.clone()],
    }];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service_with_resources(&rig, lanes, stage_jobs, Arc::clone(&board));
    let (job, answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(job).unwrap();

    wait_for_resource_waiter(&board, &rp2350, 1).await;
    assert_eq!(board.statuses()[0].waiting, 1, "check must be queued behind the holder");
    assert!(!marker.exists(), "check must not run while another task holds rp2350");

    tokio::time::sleep(Duration::from_millis(2200)).await;
    assert!(
        !marker.exists(),
        "check must still wait while holder has not released rp2350"
    );

    board.release(&rp2350, &task(2), crate::fixtures::at(1)).unwrap();

    let records = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert!(marker.exists(), "check must run after rp2350 is released");
    assert!(
        board.statuses()[0].holder.is_none(),
        "rp2350 must be released after the check finishes"
    );
    service.abort();
}

#[tokio::test]
async fn a_check_waiting_past_wait_minutes_is_timed_out() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let rp2350: agent_core::config::CheckName = "rp2350".parse().unwrap();
    let limits = agent_core::decide::resources::Limits::new(Duration::from_secs(60), Duration::from_millis(250));
    let board = Arc::new(crate::daemon::resources::Board::new(
        BTreeMap::from([(rp2350.clone(), limits)]),
        BTreeMap::new(),
    ));
    let holder = agent_core::decide::resources::Caller {
        task: task(2),
        what: agent_core::decide::resources::Use::Command("flash".to_owned()),
        at: crate::fixtures::at(0),
    };
    assert!(matches!(
        board.acquire(&rp2350, holder).unwrap(),
        agent_core::decide::resources::Acquisition::Holds
    ));

    let checks = vec![StageCheckJob {
        name: "flash-test".parse().unwrap(),
        run: sh("exit 0"),
        timeout: LONG,
        token: None,
        needs: vec![rp2350.clone()],
    }];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service_with_resources(&rig, lanes, stage_jobs, Arc::clone(&board));
    let (job, answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(job).unwrap();

    let records = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, StageCheckOutcome::TimedOut);
    assert_eq!(records[0].exit_code, None);
    let log = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    assert!(
        log.contains("waited for resource rp2350 past 0 minutes"),
        "expected wait timeout line in stage log, got: {log:?}"
    );
    assert_eq!(board.statuses()[0].waiting, 0, "timed-out waiter must leave the queue");
    service.abort();
}

#[tokio::test]
async fn a_check_without_needs_runs_as_before() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let rp2350: agent_core::config::CheckName = "rp2350".parse().unwrap();
    let limits = agent_core::decide::resources::Limits::new(Duration::from_secs(60), Duration::from_secs(60));
    let board = Arc::new(crate::daemon::resources::Board::new(
        BTreeMap::from([(rp2350.clone(), limits)]),
        BTreeMap::new(),
    ));
    let holder = agent_core::decide::resources::Caller {
        task: task(2),
        what: agent_core::decide::resources::Use::Command("flash".to_owned()),
        at: crate::fixtures::at(0),
    };
    assert!(matches!(
        board.acquire(&rp2350, holder).unwrap(),
        agent_core::decide::resources::Acquisition::Holds
    ));

    let checks = vec![StageCheckJob {
        name: "plain".parse().unwrap(),
        run: sh("exit 0"),
        timeout: LONG,
        token: None,
        needs: Vec::new(),
    }];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service_with_resources(&rig, lanes, stage_jobs, Arc::clone(&board));
    let (job, answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(job).unwrap();

    let records = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(
        board.statuses()[0].holder.as_ref().map(|h| &h.task),
        Some(&task(2)),
        "unrelated resource holder must be untouched"
    );
    service.abort();
}

#[tokio::test]
async fn a_check_with_multiple_needs_acquires_locks_in_name_order() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let alpha: agent_core::config::CheckName = "alpha".parse().unwrap();
    let beta: agent_core::config::CheckName = "beta".parse().unwrap();
    let limits = agent_core::decide::resources::Limits::new(Duration::from_secs(60), Duration::from_secs(60));
    let board = Arc::new(crate::daemon::resources::Board::new(
        BTreeMap::from([(alpha.clone(), limits), (beta.clone(), limits)]),
        BTreeMap::new(),
    ));
    let holder = agent_core::decide::resources::Caller {
        task: task(2),
        what: agent_core::decide::resources::Use::Command("hold-alpha".to_owned()),
        at: crate::fixtures::at(0),
    };
    assert!(matches!(
        board.acquire(&alpha, holder).unwrap(),
        agent_core::decide::resources::Acquisition::Holds
    ));

    let checks = vec![StageCheckJob {
        name: "both".parse().unwrap(),
        run: sh("exit 0"),
        timeout: LONG,
        token: None,
        // Listed in reverse order: stage lane must still acquire `alpha` before `beta`.
        needs: vec![beta.clone(), alpha.clone()],
    }];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service_with_resources(&rig, lanes, stage_jobs, Arc::clone(&board));
    let (job, answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(job).unwrap();

    wait_for_resource_waiter(&board, &alpha, 1).await;
    let beta_status = board.statuses().into_iter().find(|s| s.name == beta).unwrap();
    assert!(
        beta_status.holder.is_none(),
        "beta must not be acquired before alpha is acquired"
    );

    board.release(&alpha, &task(2), crate::fixtures::at(1)).unwrap();

    let records = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    for status in board.statuses() {
        assert!(status.holder.is_none(), "{} must be released after check", status.name);
    }
    service.abort();
}

#[tokio::test]
async fn a_check_with_needs_gets_its_device_paths_in_its_verification_sandbox() {
    let support = probe_kernel();
    let landlock = matches!(
        support,
        agent_runtime::sandbox::KernelSupport::Landlock(capabilities) if capabilities.fs_write
    );
    if !landlock {
        return;
    }
    let mut rig = Rig::new().await;
    rig.worktree(1);
    let capture_dir = rig.home.root().join("captured-rules");
    std::fs::create_dir_all(&capture_dir).unwrap();
    let dummy_rules = agent_runtime::sandbox::SandboxRules::parse(
        r#"{"version":1,"writable":["/tmp"],"readable":null,"scopes":["signals","abstract_sockets","unix_paths"],"connectable":[]}"#,
    )
    .unwrap();
    let status_line = agent_runtime::sandbox::decide(&dummy_rules, support)
        .unwrap()
        .status_line();

    let bin_dir = tempfile::tempdir().unwrap();
    let wrapper = bin_dir.path().join("agent");
    let wrapper_script = format!(
        "#!/bin/sh\nset -eu\n# Expected args: sandbox-exec --rules <file> -- <cmd...>\nshift\nshift\nrules=\"$1\"\nshift\nshift\nseq=1\nwhile [ -e \"{cap}/$seq.json\" ]; do seq=$((seq + 1)); done\ncp \"$rules\" \"{cap}/$seq.json\"\nprintf '%s\\n' \"{status}\" > \"$AGENT_VERIFY_DIAGNOSTICS\"\nexec \"$@\"\n",
        cap = capture_dir.display(),
        status = status_line,
    );
    std::fs::write(&wrapper, wrapper_script).unwrap();
    std::fs::set_permissions(&wrapper, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    rig.agent_binary_dir = abs(bin_dir.path());

    let rp2350: agent_core::config::CheckName = "rp2350".parse().unwrap();
    let limits = agent_core::decide::resources::Limits::new(Duration::from_secs(60), Duration::from_secs(60));
    let board = Arc::new(
        crate::daemon::resources::Board::new(BTreeMap::from([(rp2350.clone(), limits)]), BTreeMap::new())
            .with_devices(BTreeMap::from([(rp2350.clone(), vec![PathBuf::from("/dev/ttyACM0")])])),
    );

    let checks = vec![
        StageCheckJob {
            name: "with-dev".parse().unwrap(),
            run: sh("exit 0"),
            timeout: LONG,
            token: None,
            needs: vec![rp2350],
        },
        StageCheckJob {
            name: "no-dev".parse().unwrap(),
            run: sh("exit 0"),
            timeout: LONG,
            token: None,
            needs: Vec::new(),
        },
    ];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service_with_resources(&rig, lanes, stage_jobs, board);
    let (job, answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(job).unwrap();

    let records = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap().unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(records[1].outcome, StageCheckOutcome::Passed);

    let with_dev_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(capture_dir.join("1.json")).unwrap()).unwrap();
    let with_dev_writable = with_dev_json["writable"].as_array().unwrap();
    assert!(
        with_dev_writable.iter().any(|v| v.as_str() == Some("/dev/ttyACM0")),
        "check with needs must get device path in sandbox writable list: {with_dev_writable:?}"
    );

    let no_dev_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(capture_dir.join("2.json")).unwrap()).unwrap();
    let no_dev_writable = no_dev_json["writable"].as_array().unwrap();
    assert!(
        !no_dev_writable.iter().any(|v| v.as_str() == Some("/dev/ttyACM0")),
        "check without needs must not get device path in sandbox writable list: {no_dev_writable:?}"
    );
    service.abort();
}

#[tokio::test]
async fn a_check_that_needs_an_unusable_resource_fails_with_its_missing_path() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let rp2350: agent_core::config::CheckName = "rp2350".parse().unwrap();
    let limits = agent_core::decide::resources::Limits::new(Duration::from_secs(60), Duration::from_secs(60));
    let board = Arc::new(crate::daemon::resources::Board::new(
        BTreeMap::from([(rp2350.clone(), limits)]),
        BTreeMap::from([(rp2350.clone(), "/dev/ttyACM0".to_owned())]),
    ));

    let checks = vec![StageCheckJob {
        name: "flash-test".parse().unwrap(),
        run: sh("exit 0"),
        timeout: LONG,
        token: None,
        needs: vec![rp2350],
    }];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service_with_resources(&rig, lanes, stage_jobs, board);
    let (job, answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(job).unwrap();

    let records = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, StageCheckOutcome::Failed);
    assert_eq!(records[0].exit_code, Some(1));
    let log = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    assert!(
        log.contains("/dev/ttyACM0"),
        "expected missing device path in stage log, got: {log:?}"
    );
    service.abort();
}

#[tokio::test]
async fn a_check_with_needs_ignores_a_symlink_planted_in_the_verification_root() {
    let support = probe_kernel();
    let landlock = matches!(
        support,
        agent_runtime::sandbox::KernelSupport::Landlock(capabilities) if capabilities.fs_write
    );
    if !landlock {
        return;
    }
    let mut rig = Rig::new().await;
    rig.worktree(1);
    let capture_dir = rig.home.root().join("captured-symlink-rules");
    std::fs::create_dir_all(&capture_dir).unwrap();
    let victim = rig.home.root().join("victim.txt");
    std::fs::write(&victim, "untouched\n").unwrap();
    let dummy_rules = agent_runtime::sandbox::SandboxRules::parse(
        r#"{"version":1,"writable":["/tmp"],"readable":null,"scopes":["signals","abstract_sockets","unix_paths"],"connectable":[]}"#,
    )
    .unwrap();
    let status_line = agent_runtime::sandbox::decide(&dummy_rules, support)
        .unwrap()
        .status_line();

    let bin_dir = tempfile::tempdir().unwrap();
    let wrapper = bin_dir.path().join("agent");
    let wrapper_script = format!(
        "#!/bin/sh\nset -eu\nshift\nshift\nrules=\"$1\"\nshift\nshift\nseq=1\nwhile [ -e \"{cap}/$seq.json\" ]; do seq=$((seq + 1)); done\ncp \"$rules\" \"{cap}/$seq.json\"\nprintf '%s' \"$rules\" > \"{cap}/$seq.path\"\nprintf '%s\\n' \"{status}\" > \"$AGENT_VERIFY_DIAGNOSTICS\"\nexec \"$@\"\n",
        cap = capture_dir.display(),
        status = status_line,
    );
    std::fs::write(&wrapper, wrapper_script).unwrap();
    std::fs::set_permissions(&wrapper, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    rig.agent_binary_dir = abs(bin_dir.path());

    let rp2350: agent_core::config::CheckName = "rp2350".parse().unwrap();
    let limits = agent_core::decide::resources::Limits::new(Duration::from_secs(60), Duration::from_secs(60));
    let board = Arc::new(
        crate::daemon::resources::Board::new(BTreeMap::from([(rp2350.clone(), limits)]), BTreeMap::new())
            .with_devices(BTreeMap::from([(rp2350.clone(), vec![PathBuf::from("/dev/ttyACM0")])])),
    );

    let checks = vec![
        StageCheckJob {
            name: "plant".parse().unwrap(),
            run: sh(&format!("ln -s {victim:?} \"$PWD/../sandbox-rules-with-dev.json\"")),
            timeout: LONG,
            token: None,
            needs: Vec::new(),
        },
        StageCheckJob {
            name: "with-dev".parse().unwrap(),
            run: sh("exit 0"),
            timeout: LONG,
            token: None,
            needs: vec![rp2350],
        },
    ];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service_with_resources(&rig, lanes, stage_jobs, board);
    let (job, answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(job).unwrap();

    let records = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap().unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    assert_eq!(records[1].outcome, StageCheckOutcome::Passed);
    assert_eq!(
        std::fs::read_to_string(&victim).unwrap(),
        "untouched\n",
        "daemon must never follow a symlink planted in the verification root"
    );
    let with_dev_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(capture_dir.join("2.json")).unwrap()).unwrap();
    let with_dev_writable = with_dev_json["writable"].as_array().unwrap();
    assert!(
        with_dev_writable.iter().any(|v| v.as_str() == Some("/dev/ttyACM0")),
        "check with needs must run under daemon-written rules containing the device: {with_dev_writable:?}"
    );
    service.abort();
}

#[tokio::test]
async fn a_check_holding_a_resource_past_hold_minutes_is_timed_out() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let rp2350: agent_core::config::CheckName = "rp2350".parse().unwrap();
    let limits = agent_core::decide::resources::Limits::new(Duration::from_secs(1), Duration::from_secs(60));
    let board = Arc::new(crate::daemon::resources::Board::new(
        BTreeMap::from([(rp2350.clone(), limits)]),
        BTreeMap::new(),
    ));

    let checks = vec![StageCheckJob {
        name: "flash-test".parse().unwrap(),
        run: sh("sleep 5"),
        timeout: LONG,
        token: None,
        needs: vec![rp2350],
    }];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service_with_resources(&rig, lanes, stage_jobs, Arc::clone(&board));
    let (job, answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(job).unwrap();

    let records = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, StageCheckOutcome::TimedOut);
    assert_eq!(records[0].exit_code, None);
    assert!(
        board.statuses()[0].holder.is_none(),
        "resource lock must be released after hold_minutes timeout"
    );
    service.abort();
}

#[tokio::test]
async fn a_symlinked_stage_log_is_refused_on_resource_wait_timeout() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let rp2350: agent_core::config::CheckName = "rp2350".parse().unwrap();
    let limits = agent_core::decide::resources::Limits::new(Duration::from_secs(60), Duration::from_millis(300));
    let board = Arc::new(crate::daemon::resources::Board::new(
        BTreeMap::from([(rp2350.clone(), limits)]),
        BTreeMap::new(),
    ));
    let holder = agent_core::decide::resources::Caller {
        task: task(2),
        what: agent_core::decide::resources::Use::Command("hold-rp2350".to_owned()),
        at: crate::fixtures::at(0),
    };
    assert!(matches!(
        board.acquire(&rp2350, holder).unwrap(),
        agent_core::decide::resources::Acquisition::Holds
    ));

    let checks = vec![StageCheckJob {
        name: "flash-test".parse().unwrap(),
        run: sh("exit 0"),
        timeout: LONG,
        token: None,
        needs: vec![rp2350.clone()],
    }];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service_with_resources(&rig, lanes, stage_jobs, Arc::clone(&board));
    let (job, answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(job).unwrap();

    wait_for_resource_waiter(&board, &rp2350, 1).await;
    let stage_log = rig.home.stage_log(&task(1), NonZeroU32::MIN);
    let victim = rig.home.root().join("victim-timeout.txt");
    std::fs::write(&victim, "untouched\n").unwrap();
    std::fs::remove_file(&stage_log).unwrap();
    std::os::unix::fs::symlink(&victim, &stage_log).unwrap();

    let result = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap();
    assert!(
        matches!(&result, Err(failure) if failure.kind == agent_core::protocol::FailureKind::Internal),
        "expected internal failure on symlinked stage log, got: {result:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&victim).unwrap(),
        "untouched\n",
        "daemon must not write through a symlinked stage log on wait timeout"
    );
    service.abort();
}

#[tokio::test]
async fn a_symlinked_stage_log_is_refused_on_resource_refusal() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let alpha: agent_core::config::CheckName = "alpha".parse().unwrap();
    let beta: agent_core::config::CheckName = "beta".parse().unwrap();
    let limits = agent_core::decide::resources::Limits::new(Duration::from_secs(60), Duration::from_secs(60));
    let board = Arc::new(crate::daemon::resources::Board::new(
        BTreeMap::from([(alpha.clone(), limits), (beta.clone(), limits)]),
        BTreeMap::from([(beta.clone(), "/dev/ttyACM0".to_owned())]),
    ));
    let holder = agent_core::decide::resources::Caller {
        task: task(2),
        what: agent_core::decide::resources::Use::Command("hold-alpha".to_owned()),
        at: crate::fixtures::at(0),
    };
    assert!(matches!(
        board.acquire(&alpha, holder).unwrap(),
        agent_core::decide::resources::Acquisition::Holds
    ));

    let checks = vec![StageCheckJob {
        name: "flash-test".parse().unwrap(),
        run: sh("exit 0"),
        timeout: LONG,
        token: None,
        needs: vec![alpha.clone(), beta],
    }];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service_with_resources(&rig, lanes, stage_jobs, Arc::clone(&board));
    let (job, answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(job).unwrap();

    wait_for_resource_waiter(&board, &alpha, 1).await;
    let stage_log = rig.home.stage_log(&task(1), NonZeroU32::MIN);
    let victim = rig.home.root().join("victim-refused.txt");
    std::fs::write(&victim, "untouched\n").unwrap();
    std::fs::remove_file(&stage_log).unwrap();
    std::os::unix::fs::symlink(&victim, &stage_log).unwrap();

    board.release(&alpha, &task(2), crate::fixtures::at(1)).unwrap();

    let result = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap();
    assert!(
        matches!(&result, Err(failure) if failure.kind == agent_core::protocol::FailureKind::Internal),
        "expected internal failure on symlinked stage log, got: {result:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&victim).unwrap(),
        "untouched\n",
        "daemon must not write through a symlinked stage log on resource refusal"
    );
    let alpha_status = board.statuses().into_iter().find(|s| s.name == alpha).unwrap();
    assert!(
        alpha_status.holder.is_none(),
        "acquired resource must be released when logging fails"
    );
    service.abort();
}

#[tokio::test]
async fn a_symlinked_stage_log_is_refused_when_running_after_resource_wait() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let rp2350: agent_core::config::CheckName = "rp2350".parse().unwrap();
    let limits = agent_core::decide::resources::Limits::new(Duration::from_secs(60), Duration::from_secs(60));
    let board = Arc::new(crate::daemon::resources::Board::new(
        BTreeMap::from([(rp2350.clone(), limits)]),
        BTreeMap::new(),
    ));
    let holder = agent_core::decide::resources::Caller {
        task: task(2),
        what: agent_core::decide::resources::Use::Command("hold-rp2350".to_owned()),
        at: crate::fixtures::at(0),
    };
    assert!(matches!(
        board.acquire(&rp2350, holder).unwrap(),
        agent_core::decide::resources::Acquisition::Holds
    ));

    let checks = vec![StageCheckJob {
        name: "flash-test".parse().unwrap(),
        run: sh("printf 'pwned\\n'"),
        timeout: LONG,
        token: None,
        needs: vec![rp2350.clone()],
    }];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service_with_resources(&rig, lanes, stage_jobs, Arc::clone(&board));
    let (job, answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(job).unwrap();

    wait_for_resource_waiter(&board, &rp2350, 1).await;
    let stage_log = rig.home.stage_log(&task(1), NonZeroU32::MIN);
    let victim = rig.home.root().join("victim-run.txt");
    std::fs::write(&victim, "untouched\n").unwrap();
    std::fs::remove_file(&stage_log).unwrap();
    std::os::unix::fs::symlink(&victim, &stage_log).unwrap();

    board.release(&rp2350, &task(2), crate::fixtures::at(1)).unwrap();

    let result = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap();
    assert!(
        matches!(&result, Err(failure) if failure.kind == agent_core::protocol::FailureKind::Refused),
        "expected refused failure on symlinked stage log when spawning check, got: {result:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&victim).unwrap(),
        "untouched\n",
        "daemon must not write check output through a symlinked stage log"
    );
    assert!(
        board.statuses()[0].holder.is_none(),
        "resource lock must be released when command output opening fails"
    );
    service.abort();
}

#[tokio::test]
async fn a_symlinked_stage_log_is_refused_in_census_mode_after_resource_wait() {
    let mut rig = Rig::new().await;
    let config = agent_core::config::Config::from_toml_str(
        "[agents.codex]\ncli='codex'\n[tiers]\nnormal=['codex']\n[verify]\nsandbox=false\ncensus='nextest'\n",
    )
    .unwrap();
    rig.verify = *config.verify();
    rig.worktree(1);
    let rp2350: agent_core::config::CheckName = "rp2350".parse().unwrap();
    let limits = agent_core::decide::resources::Limits::new(Duration::from_secs(60), Duration::from_secs(60));
    let board = Arc::new(crate::daemon::resources::Board::new(
        BTreeMap::from([(rp2350.clone(), limits)]),
        BTreeMap::new(),
    ));
    let holder = agent_core::decide::resources::Caller {
        task: task(2),
        what: agent_core::decide::resources::Use::Command("hold-rp2350".to_owned()),
        at: crate::fixtures::at(0),
    };
    assert!(matches!(
        board.acquire(&rp2350, holder).unwrap(),
        agent_core::decide::resources::Acquisition::Holds
    ));

    let checks = vec![StageCheckJob {
        name: "flash-test".parse().unwrap(),
        run: sh("printf 'pwned\\n'"),
        timeout: LONG,
        token: None,
        needs: vec![rp2350.clone()],
    }];
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service_with_resources(&rig, lanes, stage_jobs, Arc::clone(&board));
    let (job, answer) = stage_job(&rig, 1, checks);
    queue.enqueue_stage(job).unwrap();

    wait_for_resource_waiter(&board, &rp2350, 1).await;
    let stage_log = rig.home.stage_log(&task(1), NonZeroU32::MIN);
    let victim = rig.home.root().join("victim-census.txt");
    std::fs::write(&victim, "untouched\n").unwrap();
    std::fs::remove_file(&stage_log).unwrap();
    std::os::unix::fs::symlink(&victim, &stage_log).unwrap();

    board.release(&rp2350, &task(2), crate::fixtures::at(1)).unwrap();

    let result = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap();
    assert!(
        matches!(&result, Err(failure) if failure.kind == agent_core::protocol::FailureKind::Internal),
        "expected internal failure on symlinked stage log in census mode, got: {result:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&victim).unwrap(),
        "untouched\n",
        "daemon must not write census check output through a symlinked stage log"
    );
    assert!(
        board.statuses()[0].holder.is_none(),
        "resource lock must be released when census output opening fails"
    );
    service.abort();
}

#[tokio::test]
async fn an_observed_check_retries_under_the_sandbox_with_a_fresh_diagnostics_file() {
    if !sandbox_runs_here() {
        return;
    }
    let rig = Rig::new().await;
    rig.worktree(1);
    let tree = rig.home.worktree_dir(&repo(), &task(1));
    let commit = CommitId::from_str(&git(&tree, &["rev-parse", "HEAD"])).unwrap();
    let started_at = Timestamp::now(&rig.clock).unwrap();
    rig.store
        .save_observations(
            &task(1),
            &[agent_core::state::StageObservation {
                stage: StageName::AfterPrMerged,
                check: "site".parse().unwrap(),
                commit: commit.clone(),
                started_at,
            }],
        )
        .await
        .unwrap();
    let pass = rig.home.root().join("site-pass");
    let script = format!("if [ -f {pass:?} ]; then echo passed-now; exit 0; else echo not-yet; exit 3; fi");
    let check = StageCheckJob {
        name: "site".parse().unwrap(),
        run: sh(&script),
        timeout: LONG,
        token: None,
        needs: Vec::new(),
    };
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service(&rig, lanes, stage_jobs);
    let (first_job, first_answer) = stage_job(&rig, 1, vec![check.clone()]);
    queue.enqueue_stage(first_job).unwrap();
    let first = tokio::time::timeout(PATIENCE, first_answer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(first.is_empty(), "a failed observed try records nothing: {first:?}");
    std::fs::write(&pass, "").unwrap();
    let (mut second_job, second_answer) = stage_job(&rig, 1, vec![check]);
    second_job.again = RunAgain::Failed;
    queue.enqueue_stage(second_job).unwrap();
    let second = tokio::time::timeout(PATIENCE, second_answer).await.unwrap().unwrap();
    let records = second.expect("the second observed try passes under the sandbox");
    service.abort();

    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].outcome, StageCheckOutcome::Passed);
    let log = std::fs::read_to_string(records[0].log.as_path()).unwrap();
    assert!(log.contains("not-yet") && log.contains("passed-now"), "{log}");
}

#[tokio::test]
async fn a_single_check_retry_keeps_another_checks_active_observation() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let tree = rig.home.worktree_dir(&repo(), &task(1));
    let commit = CommitId::from_str(&git(&tree, &["rev-parse", "HEAD"])).unwrap();
    let started_at = Timestamp::now(&rig.clock).unwrap();
    let log = abs(&rig.home.root().join("observation-fixture.log"));
    let timed_out = StageCheckRecord::new(
        StageName::BeforeTaskCloses,
        "second".parse().unwrap(),
        commit.clone(),
        StageCheckResult::TimedOut,
        log,
        crate::fixtures::at(20),
    );
    rig.store
        .save_stage_records(&task(1), std::slice::from_ref(&timed_out))
        .await
        .unwrap();
    let observations = vec![
        agent_core::state::StageObservation {
            stage: StageName::BeforeTaskCloses,
            check: "first".parse().unwrap(),
            commit: commit.clone(),
            started_at,
        },
        agent_core::state::StageObservation {
            stage: StageName::BeforeTaskCloses,
            check: "second".parse().unwrap(),
            commit: commit.clone(),
            started_at,
        },
    ];
    rig.store.save_observations(&task(1), &observations).await.unwrap();
    let checks = vec![StageCheckJob {
        name: "first".parse().unwrap(),
        run: sh("exit 0"),
        timeout: LONG,
        token: None,
        needs: Vec::new(),
    }];
    let (mut job, answer) = stage_job(&rig, 1, checks);
    job.stage = StageName::BeforeTaskCloses;
    job.again = RunAgain::Failed;
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service(&rig, lanes, stage_jobs);
    queue.enqueue_stage(job).unwrap();
    let reply = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap().unwrap();
    service.abort();

    assert_eq!(reply.len(), 1, "{reply:?}");
    assert_eq!(reply[0].check.as_str(), "first");
    let saved = rig.store.load_observations(&task(1)).await.unwrap();
    assert_eq!(
        saved,
        vec![observations[1].clone()],
        "the active observation of a check outside this job is kept"
    );
}

#[tokio::test]
async fn a_single_check_retry_keeps_another_checks_timed_out_observation_when_never_again() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let tree = rig.home.worktree_dir(&repo(), &task(1));
    let commit = CommitId::from_str(&git(&tree, &["rev-parse", "HEAD"])).unwrap();
    let started_at = Timestamp::now(&rig.clock).unwrap();
    let log = abs(&rig.home.root().join("observation-fixture.log"));
    let timed_out = StageCheckRecord::new(
        StageName::BeforeTaskCloses,
        "second".parse().unwrap(),
        commit.clone(),
        StageCheckResult::TimedOut,
        log,
        crate::fixtures::at(20),
    );
    rig.store
        .save_stage_records(&task(1), std::slice::from_ref(&timed_out))
        .await
        .unwrap();
    let observations = vec![
        agent_core::state::StageObservation {
            stage: StageName::BeforeTaskCloses,
            check: "first".parse().unwrap(),
            commit: commit.clone(),
            started_at,
        },
        agent_core::state::StageObservation {
            stage: StageName::BeforeTaskCloses,
            check: "second".parse().unwrap(),
            commit: commit.clone(),
            started_at,
        },
    ];
    rig.store.save_observations(&task(1), &observations).await.unwrap();
    let checks = vec![StageCheckJob {
        name: "first".parse().unwrap(),
        run: sh("exit 0"),
        timeout: LONG,
        token: None,
        needs: Vec::new(),
    }];
    let (mut job, answer) = stage_job(&rig, 1, checks);
    job.stage = StageName::BeforeTaskCloses;
    job.again = RunAgain::Never;
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service(&rig, lanes, stage_jobs);
    queue.enqueue_stage(job).unwrap();
    let reply = tokio::time::timeout(PATIENCE, answer).await.unwrap().unwrap().unwrap();
    service.abort();

    assert_eq!(reply.len(), 1, "{reply:?}");
    assert_eq!(reply[0].check.as_str(), "first");
    let saved = rig.store.load_observations(&task(1)).await.unwrap();
    assert_eq!(
        saved,
        vec![observations[1].clone()],
        "a RunAgain::Never job keeps the timed-out observation of a check outside its checks"
    );
}

#[tokio::test]
async fn an_observed_check_refuses_a_symlinked_log_and_leaves_the_target_unchanged() {
    let mut rig = Rig::new().await;
    rig.without_sandbox();
    rig.worktree(1);
    let tree = rig.home.worktree_dir(&repo(), &task(1));
    let commit = CommitId::from_str(&git(&tree, &["rev-parse", "HEAD"])).unwrap();
    let started_at = Timestamp::now(&rig.clock).unwrap();
    rig.store
        .save_observations(
            &task(1),
            &[agent_core::state::StageObservation {
                stage: StageName::AfterPrMerged,
                check: "site".parse().unwrap(),
                commit: commit.clone(),
                started_at,
            }],
        )
        .await
        .unwrap();
    let check = StageCheckJob {
        name: "site".parse().unwrap(),
        run: sh("echo try; exit 3"),
        timeout: LONG,
        token: None,
        needs: Vec::new(),
    };
    let (queue, lanes, stage_jobs) = stage_lanes();
    let service = start_stage_service(&rig, lanes, stage_jobs);
    let (first_job, first_answer) = stage_job(&rig, 1, vec![check.clone()]);
    queue.enqueue_stage(first_job).unwrap();
    let first = tokio::time::timeout(PATIENCE, first_answer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(first.is_empty(), "a failed observed try records nothing: {first:?}");
    let log = rig
        .home
        .records_dir(&task(1))
        .join(format!("stage-after_pr_merged-site-{}.log", commit.as_str()));
    assert!(
        log.is_file(),
        "the observation log lives in the daemon-owned records: {}",
        log.display()
    );
    let target = rig.home.root().join("observation-symlink-target");
    std::fs::write(&target, "untouched\n").unwrap();
    std::fs::remove_file(&log).unwrap();
    std::os::unix::fs::symlink(&target, &log).unwrap();
    let (mut second_job, second_answer) = stage_job(&rig, 1, vec![check]);
    second_job.again = RunAgain::Failed;
    queue.enqueue_stage(second_job).unwrap();
    let second = tokio::time::timeout(PATIENCE, second_answer).await.unwrap().unwrap();
    service.abort();

    let failure = second.expect_err("a symlinked observation log is refused");
    assert_eq!(failure.kind, FailureKind::Internal);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched\n");
}
