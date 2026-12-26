//! The gate service: the repository's gate command, with at most `[verify] gates_at_once` gates of different tasks at
//! once (one by default) and never two of one task. The gates start by priority: the harness's own gate (Merge), then
//! the gates of members (Member), then those of reviewers and investigators (Review); within one priority, in the order
//! they were asked.
//!
//! `agent gate` asks the owner, which checks the task and puts a [`GateJob`] on the queue; this service takes the jobs
//! into `pending` ordered by priority, and starts the first of them when there is room for it and no gate of its task
//! runs. A job runs the gate command in a detached verification checkout under a timeout, records the commit, whether
//! the tree was clean and how the command ended, and answers the client that waits. A run that waits for its gate holds
//! the watchdog off (`WatchdogHold`), so that its silence is not taken for a hang.
//!
//! A gate asked again for what it has an answer for is not run: when the worktree is clean at the commit and the command
//! of the task's last gate that gated its commit, and that gate passed, or failed there [`FAILED_RUNS_PER_COMMIT`]
//! times in a row, the client gets that record with a log of its own: the output of that gate and a note that it was
//! not run again. The service remembers this while it runs; a restarted daemon runs the next gate of every task.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::num::{NonZeroI32, NonZeroU32, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use agent_core::config::{
    AbsolutePath, Build, CheckKind, CheckName, CommandLine, EnvName, InvalidValue, Program, Secret, StageCheck,
    StageName, Verify,
};
use agent_core::history::{EventRecord, HistoryEvent, LostCause, LostKind, Record};
use agent_core::ids::{RoundId, TaskId, TeamId};
use agent_core::kinds::Role;
use agent_core::log::LogEvent;
use agent_core::protocol::{Event, EventKind, Failure, FailureKind, Reply};
use agent_core::state::{
    CommitId, GateOutcome, GateRecord, GateResult, GateTree, InvalidTimestamp, StageCheckOutcome, StageCheckRecord,
    StageCheckResult, Timestamp,
};
use agent_runtime::clock::SharedClock;
use agent_runtime::git::{CommitIdentity, Git, GitError, MergeState, Revision, TreeState};
use agent_runtime::harness_prompts::HarnessPrompts;
use agent_runtime::history::{CaptureKind, History, log_outside_call};
use agent_runtime::process::{ExitReport, ProcessError, ProcessSpec, Supervisor, error_chain};
use agent_runtime::run::HoldGuard;
use agent_runtime::sandbox::{KernelSupport, probe_kernel};
use agent_runtime::settings::Settings;
use agent_runtime::store::{Home, StateStore, StoreError};
use agent_runtime::test_lock::{
    Expired, TEST_LOCK_MARK_VARIABLE, TEST_LOCK_PRIORITY_VARIABLE, TEST_LOCK_WAIT_VARIABLE, TimeoutTracker, WaitMark,
    read_wait_mark,
};
use agent_runtime::text_file::{ReplaceError, TextFileError, read_text_file, replace_text_file};
use agent_runtime::verification::{VERIFY_DIAGNOSTICS, VerificationCheckout, VerificationError, VerificationRequest};
use tokio::io::AsyncWriteExt;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::{JoinError, JoinSet};
use tokio_util::sync::CancellationToken;
use tracing::Instrument;
use tracing::instrument::WithSubscriber;

mod census;
mod output;
mod stage_resources;
mod step_logs;
pub(in crate::daemon) use census::CensusQueue;

use super::owner::{GatePlanFileError as PlanFileError, try_read_plan};

/// How many gates may wait for their turn; a gate asked for beyond that is refused.
pub(super) const QUEUE: usize = 16;

/// How many times in a row a gate runs and fails on one clean commit with one command: one failure may be a flaky
/// test and is run once more, the gate asked for after the second is answered with that failure without running.
const FAILED_RUNS_PER_COMMIT: u32 = 2;

/// The exit code of a gate command that `tools/test-lock.sh` refused with "another tests are running now - please wait
/// before you try again": it ran no check, so it tells nothing about the commit and does not count as a failure.
const LOCK_BUSY_EXIT: i32 = 75;

/// [`LOCK_BUSY_EXIT`] as a non-zero exit code for [`GateOutcome::Failed`], proven non-zero at compile time.
const LOCK_BUSY_CODE: NonZeroI32 = NonZeroI32::new(LOCK_BUSY_EXIT).unwrap();

/// Non-zero exit code recorded when a stage check cannot acquire a required resource because it is unusable or invalid.
const RESOURCE_REFUSED_CODE: NonZeroI32 = NonZeroI32::new(1).unwrap();

/// How long a gate may wait for the machine test lock in one stretch before it is stopped and recorded as if the lock
/// had refused it: a wait longer than this is not the gate's own work and is told as a busy lock.
pub(super) const LOCK_WAIT_LIMIT: Duration = Duration::from_mins(90);

/// How often the timeout of a running command is checked: a wait for the machine test lock is seen at the next tick.
const TIMEOUT_TICK: Duration = Duration::from_secs(2);

/// What the service is made of.
#[derive(Clone)]
pub(super) struct GateParts {
    /// The store, for the layout of the home, the activity logs and the records.
    pub(super) store: Arc<StateStore>,
    /// The clock that stamps the records.
    pub(super) clock: SharedClock,
    /// Where the events go.
    pub(super) events: broadcast::Sender<Event>,
    /// The directory of the daemon executable, prepended to `PATH`.
    pub(super) agent_binary_dir: AbsolutePath,
    /// The directories of the gate command's `PATH`: the agents' own.
    pub(super) agent_path: Vec<AbsolutePath>,
    /// How long a stopped gate has to end after `SIGTERM` before `SIGKILL`.
    pub(super) stop_grace: Duration,
    /// How long a gate may wait for the machine test lock in one stretch before it is stopped as a busy lock.
    pub(super) lock_wait_limit: Duration,
}

/// Policies fixed when the gate service starts.
#[derive(Debug)]
pub(super) struct GateConfiguration {
    /// Cargo incremental compilation policy.
    pub(super) build: Build,
    /// Verification sandbox and retained cache policy.
    pub(super) verify: Verify,
}

impl From<&agent_core::config::Config> for GateConfiguration {
    fn from(config: &agent_core::config::Config) -> Self {
        Self {
            build: *config.build(),
            verify: *config.verify(),
        }
    }
}

impl From<Build> for GateConfiguration {
    fn from(build: Build) -> Self {
        Self {
            build,
            verify: Verify::default(),
        }
    }
}

/// One gate to run.
#[derive(Debug)]
pub(super) struct GateJob {
    /// The task whose commit the gate judges; the command runs in a detached checkout of that commit.
    pub(super) task: TaskId,
    /// The task's team.
    pub(super) team: TeamId,
    /// The task's role in its team. A reviewer's or an investigator's gate is dropped at its turn when the run that
    /// asked for it has ended; the other roles always run.
    pub(super) role: Role,
    /// The live worktree from which the judged commit is read.
    pub(super) worktree: AbsolutePath,
    /// The repository's gate command.
    pub(super) command: CommandLine,
    /// The repository's `[repo.stages] before_pr_published` checks, run in order after the gate command passes.
    pub(super) checks: Vec<StageCheck>,
    /// How long the command may run before it is stopped and the gate counts as failed.
    pub(super) timeout: Duration,
    /// The newest answer of the human to a question of the task, when one was answered.
    pub(super) answered_at: Option<Timestamp>,
    /// Cancelled when the task is stopped or paused or the daemon shuts down: a gate that runs is stopped, and one that
    /// waits is answered without running when its turn comes (it keeps its place in the queue until then); neither is
    /// recorded.
    pub(super) cancel: CancellationToken,
    /// Holds the watchdog off the task's run while the gate waits and runs; `None` when the task has no run going.
    pub(super) hold: Option<HoldGuard>,
    /// Where the answer goes: the client waits for it.
    pub(super) reply: oneshot::Sender<Result<Reply, Failure>>,
}

/// One check of a stage job: its name, command, own timeout, the token name it asks for and its required shared
/// resources.
#[derive(Debug, Clone)]
pub(super) struct StageCheckJob {
    /// The check's name in its stage.
    pub(super) name: CheckName,
    /// The command line, judged by its exit code.
    pub(super) run: CommandLine,
    /// How long the check may run before it is stopped and counts as timed out.
    pub(super) timeout: Duration,
    /// The name of the token in `[stage_tokens]` of `secrets.toml`, when the check names one.
    pub(super) token: Option<CheckName>,
    /// Declared `[resources.NAME]` locks the stage lane acquires in name order before running this check.
    pub(super) needs: Vec<CheckName>,
}

impl StageCheckJob {
    /// The job of `check`, or `None` for an agent check: agent checks run through the pool, so they are left out of
    /// every command stage job and record nothing here.
    pub(super) fn from_check(check: &StageCheck) -> Option<Self> {
        let CheckKind::Command { run } = check.kind() else {
            return None;
        };
        Some(Self {
            name: check.name().clone(),
            run: run.clone(),
            timeout: check.timeout().as_duration(),
            token: check.token().cloned(),
            needs: check.needs().to_vec(),
        })
    }
}

/// Whether a stage job runs a check again when a record of it exists at the same stage and commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RunAgain {
    /// Every recorded check is skipped, whatever its outcome.
    Never,
    /// A check recorded as failed or timed out is run again; a passed check is still skipped.
    Failed,
}

impl RunAgain {
    /// Whether a check recorded as `outcome` is run again in a job with this setting.
    pub(super) fn reruns(self, outcome: StageCheckOutcome) -> bool {
        self == Self::Failed && outcome != StageCheckOutcome::Passed
    }
}

/// Whether `record` belongs to the check `name` at `stage` and `commit`.
fn is_record_of(record: &StageCheckRecord, stage: StageName, commit: &CommitId, name: &CheckName) -> bool {
    record.stage == stage && &record.commit == commit && &record.check == name
}

/// The records a stage job replies with: only the checks it ran for [`RunAgain::Never`], and every check of the job at
/// its commit for [`RunAgain::Failed`].
fn stage_reply(job: &StageJob, records: &[StageCheckRecord], newly: Vec<StageCheckRecord>) -> Vec<StageCheckRecord> {
    match job.again {
        RunAgain::Never => newly,
        RunAgain::Failed => records
            .iter()
            .filter(|record| {
                job.checks
                    .iter()
                    .any(|check| is_record_of(record, job.stage, &job.commit, &check.name))
            })
            .cloned()
            .collect(),
    }
}

/// The stage jobs queued or running, counted per round: the owner reads the rounds for `restart-check`, and a job takes its
/// count off when it is answered or dropped (see [`StageTicket`]).
#[derive(Debug, Default)]
pub(in crate::daemon) struct StageLedger {
    /// Jobs counted per round; a round with no job has no entry, so the keys are the rounds with jobs in flight.
    counts: Mutex<BTreeMap<RoundId, usize>>,
}

impl StageLedger {
    /// Counts one more stage job of `round`.
    fn add(&self, round: &RoundId) {
        let mut counts = self.lock();
        *counts.entry(round.clone()).or_insert(0) += 1;
    }

    /// Takes one stage job of `round` off the count; a round whose count reaches zero leaves the ledger.
    fn done(&self, round: &RoundId) {
        let mut counts = self.lock();
        if let Some(count) = counts.get_mut(round) {
            *count -= 1;
            if *count == 0 {
                counts.remove(round);
            }
        }
    }

    /// The rounds that have a stage job queued or running, in ascending order.
    pub(in crate::daemon) fn rounds(&self) -> Vec<RoundId> {
        self.lock().keys().cloned().collect()
    }

    /// The counts, locked. A poisoned lock still holds consistent counts, because each change is one step, so its data
    /// is read as it is.
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<RoundId, usize>> {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One count of a stage job on a [`StageLedger`], taken off when the ticket is dropped: a job that is answered, refused,
/// cancelled or lost to a panic stops counting by the same path, and nothing else can take a count off.
#[derive(Debug)]
pub(super) struct StageTicket {
    /// The ledger the job is counted in.
    ledger: Arc<StageLedger>,
    /// The round the job is counted under.
    round: RoundId,
}

impl StageTicket {
    /// Counts one job of `round` in `ledger` until the returned ticket is dropped.
    fn count(ledger: Arc<StageLedger>, round: RoundId) -> Self {
        ledger.add(&round);
        Self { ledger, round }
    }
}

impl Drop for StageTicket {
    /// Takes the job's count off the ledger it was counted in.
    fn drop(&mut self) {
        self.ledger.done(&self.round);
    }
}

/// One stage of a pull request to run through the gate service: its checks, in order, in one verification checkout.
#[derive(Debug)]
pub(super) struct StageJob {
    /// The task whose records and logs keep the results.
    pub(super) task: TaskId,
    /// The task's team.
    pub(super) team: TeamId,
    /// A repository checkout outside the protected task worktrees, or a task worktree whose recorded identity is
    /// validated before every git command, from which the commit is verified.
    pub(super) source: AbsolutePath,
    /// The stage the checks belong to.
    pub(super) stage: StageName,
    /// The commit the checks judge.
    pub(super) commit: CommitId,
    /// The stage's checks, in order.
    pub(super) checks: Vec<StageCheckJob>,
    /// Whether a recorded failed or timed-out check runs again.
    pub(super) again: RunAgain,
    /// Cancelled when the task is stopped or the daemon shuts down: the running check is stopped and nothing of it is
    /// recorded.
    pub(super) cancel: CancellationToken,
    /// Where the results of the checks that finished go.
    pub(super) reply: oneshot::Sender<Result<Vec<StageCheckRecord>, Failure>>,
    /// The round the stage belongs to; `None` for a stage before the task of its round starts, which no ledger counts.
    pub(super) round: Option<RoundId>,
    /// The count of this job in the queue's ledger, taken by [`GateQueue::enqueue_stage`]; `None` until the job is
    /// queued, and for a job of no round. Dropping the job drops the count.
    pub(super) ticket: Option<StageTicket>,
}

/// Why a stage job could not be queued.
#[derive(Debug)]
pub(super) enum StageNotQueued {
    /// [`QUEUE`] stage jobs are waiting already.
    Full,
    /// The service has ended: the daemon is shutting down.
    Stopped,
    /// The queue has no stage lane.
    Unavailable,
}

/// The optional extra lanes of a queue, kept behind one pointer so the queue stays small inside the owner.
#[derive(Debug, Clone, Default)]
struct ExtraLanes {
    /// The lane of the harness's own gates; `None` when the queue has none, and then they wait in `jobs`.
    merge: Option<mpsc::Sender<GateJob>>,
    /// The lane of the stage jobs; `None` when the queue has none.
    stage: Option<mpsc::Sender<StageJob>>,
}

/// The way to the queue of the service.
#[derive(Debug, Clone)]
pub(super) struct GateQueue {
    /// The jobs waiting, oldest first.
    jobs: mpsc::Sender<GateJob>,
    /// The extra lanes; `None` when the queue has none.
    lanes: Option<Box<ExtraLanes>>,
    /// The census listings the service takes too; `None` when the owner was given no census, so that it lists nothing.
    census: Option<CensusQueue>,
    /// The stage jobs queued or running, shared with every stage job of this queue.
    stages: Arc<StageLedger>,
}

/// A job that could not be queued, given back so that its client can be answered.
#[derive(Debug)]
pub(super) enum NotQueued {
    /// [`QUEUE`] gates are waiting already.
    Full(Box<GateJob>),
    /// The service has ended: the daemon is shutting down.
    Stopped(Box<GateJob>),
}

impl GateQueue {
    /// A queue and the end the service takes jobs from.
    pub(super) fn new() -> (Self, mpsc::Receiver<GateJob>) {
        let (jobs, waiting) = mpsc::channel(QUEUE);
        (
            Self {
                jobs,
                lanes: None,
                census: None,
                stages: Arc::new(StageLedger::default()),
            },
            waiting,
        )
    }

    /// The same queue, with the census listings of the rounds' prechecks asked of `census`.
    pub(super) fn with_census(mut self, census: CensusQueue) -> Self {
        self.census = Some(census);
        self
    }

    /// The ledger of the stage jobs queued or running through this queue.
    pub(super) fn stage_ledger(&self) -> Arc<StageLedger> {
        Arc::clone(&self.stages)
    }

    /// The census listings queue, `None` when this queue has none.
    pub(super) fn census(&self) -> Option<&CensusQueue> {
        self.census.as_ref()
    }

    /// Puts `job` behind the ones waiting.
    ///
    /// # Errors
    /// [`NotQueued`], with the job.
    pub(super) fn enqueue(&self, job: GateJob) -> Result<(), NotQueued> {
        send(&self.jobs, job)
    }

    /// The same queue with a merge lane for the harness's own gates, and the receiver the service takes them from.
    pub(super) fn with_merge_lane(mut self) -> (Self, mpsc::Receiver<GateJob>) {
        let (merge, lane) = mpsc::channel(QUEUE);
        self.lanes.get_or_insert_with(Box::default).merge = Some(merge);
        (self, lane)
    }

    /// Puts the harness's own gate `job` on the merge lane, or behind the others when the queue has no lane.
    ///
    /// # Errors
    /// [`NotQueued`], with the job.
    pub(super) fn enqueue_merge(&self, job: GateJob) -> Result<(), NotQueued> {
        match self.lanes.as_ref().and_then(|lanes| lanes.merge.as_ref()) {
            Some(merge) => send(merge, job),
            None => self.enqueue(job),
        }
    }

    /// The same queue with a lane for stage jobs, and the receiver the service takes them from.
    pub(super) fn with_stage_lane(mut self) -> (Self, mpsc::Receiver<StageJob>) {
        let (stage, lane) = mpsc::channel(QUEUE);
        self.lanes.get_or_insert_with(Box::default).stage = Some(stage);
        (self, lane)
    }

    /// Puts the stage `job` on the stage lane, counted in this queue's ledger under its round until the service answers it.
    ///
    /// # Errors
    /// [`StageNotQueued`]. The job is dropped with it, which takes its count off the ledger again.
    pub(super) fn enqueue_stage(&self, mut job: StageJob) -> Result<(), StageNotQueued> {
        let Some(stage) = self.lanes.as_ref().and_then(|lanes| lanes.stage.as_ref()) else {
            return Err(StageNotQueued::Unavailable);
        };
        // Counted before the send: the service may answer the job before this function returns.
        if let Some(round) = job.round.clone() {
            job.ticket = Some(StageTicket::count(Arc::clone(&self.stages), round));
        }
        stage.try_send(job).map_err(|refused| match refused {
            mpsc::error::TrySendError::Full(_) => StageNotQueued::Full,
            mpsc::error::TrySendError::Closed(_) => StageNotQueued::Stopped,
        })
    }
}

/// The order in which the service starts the gates it holds: the harness's own gates first, then the gates of members,
/// coordinators, workers and solo tasks, then those of reviewers and investigators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum GatePriority {
    /// The harness's own gate: the merge gate of a done lead or of an approved item.
    Merge,
    /// The gate of a member, coordinator, worker or solo task.
    Member,
    /// The gate of a reviewer or an investigator.
    Review,
}

impl GatePriority {
    /// The priority of a gate asked by a task of `role`: a member, coordinator, worker or solo task is a member; a
    /// reviewer and an investigator wait behind them.
    pub(super) fn of_role(role: Role) -> Self {
        match role {
            Role::Solo | Role::Coordinator | Role::Member | Role::Worker => Self::Member,
            Role::Reviewer | Role::Investigator | Role::Security => Self::Review,
        }
    }

    /// The value the gate command gets in [`TEST_LOCK_PRIORITY_VARIABLE`]: the machine's test-lock line orders the
    /// waiters by it. `None` for reviewers and investigators, who get no variable.
    pub(super) fn lock_value(self) -> Option<&'static str> {
        match self {
            Self::Merge => Some("merge"),
            Self::Member => Some("member"),
            Self::Review => None,
        }
    }
}

/// The lanes the service takes jobs from: the queue of the gates, and the merge lane of the harness's own gates.
pub(super) struct GateLanes {
    /// The jobs of the gates asked for by the tasks, oldest first.
    pub(super) jobs: mpsc::Receiver<GateJob>,
    /// The harness's own gates; a closed lane is not the end of the service.
    pub(super) merge: mpsc::Receiver<GateJob>,
}

/// What a service run keeps from the daemon besides its lanes and its gate parts.
pub(super) struct ServiceSupport {
    /// The history the gates are recorded in.
    pub(super) history: History,
    /// The task git the gates read the task's checkout state with.
    pub(super) task_git: agent_runtime::git::task::TaskGit,
    /// The harness's prompt texts; `None` when the run has none and the service keeps its default.
    pub(super) texts: Option<Arc<HarnessPrompts>>,
    /// The stage jobs waiting, oldest first.
    pub(super) stage_jobs: mpsc::Receiver<StageJob>,
}

/// Puts `job` on `sender` without waiting: a full lane and a closed one are told apart, each with the job back.
fn send(sender: &mpsc::Sender<GateJob>, job: GateJob) -> Result<(), NotQueued> {
    sender.try_send(job).map_err(|refused| match refused {
        mpsc::error::TrySendError::Full(job) => NotQueued::Full(Box::new(job)),
        mpsc::error::TrySendError::Closed(job) => NotQueued::Stopped(Box::new(job)),
    })
}

/// The signal numbers are added to this to make the exit code a shell shows for a command that a signal ended.
const SIGNAL_EXIT_BASE: i32 = 128;

/// The name of the program git is run with for the questions about a worktree: no commit is made, but a handle has one.
const LOOKUP_NAME: &str = "team-agents";

/// The e-mail of [`LOOKUP_NAME`].
const LOOKUP_EMAIL: &str = "agent@localhost.invalid";

/// The environment variable the gate command's programs are looked up through.
const PATH_VARIABLE: &str = "PATH";

/// The environment variable that gives a stage check its named token, and no other process gets it.
const STAGE_TOKEN_VARIABLE: &str = "AGENT_STAGE_TOKEN";

/// The name of the wait mark inside a checkout's temporary directory.
const TEST_LOCK_MARK_FILE: &str = "test-lock.mark";

/// Maximum bytes accepted for the wrapper transcript or its small verification record.
const VERIFICATION_METADATA_BYTES: usize = 4096;

/// Why a gate could not be run or recorded.
#[derive(Debug, thiserror::Error)]
pub(super) enum GateError {
    /// Captured verification output could not be collected.
    #[error("cannot collect verification output")]
    Output {
        /// Pipe or log I/O failure.
        source: io::Error,
    },
    /// A command exceeded the daemon's bounded capture.
    #[error("verification output exceeds its capture limit")]
    OutputLimit,
    /// Nextest did not return a valid test inventory.
    #[error("invalid nextest test inventory")]
    CensusList {
        /// Inventory parser failure.
        #[from]
        source: agent_core::census::ListParseError,
    },
    /// The inventory command failed before comparison.
    #[error("nextest list failed: {outcome:?}")]
    CensusCommand {
        /// Result of the supervised listing.
        outcome: GateOutcome,
    },
    /// The inventory is not UTF-8 JSON.
    #[error("nextest inventory is not UTF-8")]
    CensusEncoding {
        /// UTF-8 decoder failure.
        #[from]
        source: std::string::FromUtf8Error,
    },
    /// The fixed census executable cannot be represented.
    #[error("invalid census executable")]
    CensusProgram {
        /// Executable validation failure.
        source: InvalidValue,
    },
    /// The private wrapper transcript is absent, invalid or unreadable.
    #[error("the gate command cannot be started: invalid sandbox diagnostics {path:?}")]
    Wrapper {
        /// Daemon-owned transcript outside the command's writable paths.
        path: PathBuf,
        /// Read failure, when the transcript could not be inspected.
        source: Option<TextFileError>,
    },
    /// The verification metadata of an earlier gate could not be read: the daemon's own record, not the command's.
    #[error("cannot read the verification metadata of an earlier gate {path:?}")]
    ReadMetadata {
        /// Daemon-owned companion file of the earlier gate's log.
        path: PathBuf,
        /// Read failure of the companion file.
        source: TextFileError,
    },
    /// Verification metadata could not be published atomically.
    #[error("cannot save gate verification metadata")]
    Metadata(#[from] ReplaceError),
    /// The pinned verification checkout cannot be prepared or removed.
    #[error("cannot verify the gate commit")]
    Verification {
        /// Checkout or sandbox failure.
        #[from]
        source: VerificationError,
    },
    /// The worktree plan cannot be parsed, so the agent must repair it before gating.
    #[error(
        "the gate is refused: .agent/plan.md does not read — {error}. Fix the plan so it parses, then run agent gate again."
    )]
    PlanUnreadable {
        /// The parser's line and reason for refusing the plan.
        #[source]
        error: agent_core::plan::PlanError,
    },
    /// The task was stopped, or the daemon is shutting down, before the gate was over.
    #[error("the gate was cancelled: its task was stopped or the daemon is shutting down")]
    Cancelled,
    /// The reviewer or investigator run that asked for this queued gate has ended before its turn came.
    #[error("the run that asked for this gate has ended; the gate was not run")]
    RunEnded,
    /// A `before_pr_published` check is an agent check. The stage refuses agent checks when the rules file is read, so
    /// a check without a command here is a daemon bug, and the gate names it instead of running nothing.
    #[error("the before_pr_published check `{name}` is an agent check; agent checks are not run yet")]
    AgentCheckBeforePublishing {
        /// The name of the agent check in its stage.
        name: CheckName,
    },
    /// Git cannot say what the worktree has out.
    #[error("the gate cannot run in {worktree:?}: git cannot read the worktree")]
    Git {
        /// The worktree.
        worktree: PathBuf,
        /// What git said.
        source: GitError,
    },
    /// The gate ran, and git cannot say what its worktree has out afterwards.
    #[error(
        "the gate ran, but git cannot read the worktree {worktree:?} after it, so nothing is recorded; its output is in {log:?}"
    )]
    GitAfter {
        /// The worktree.
        worktree: PathBuf,
        /// The file with the output of the gate that ran.
        log: PathBuf,
        /// What git said.
        source: GitError,
    },
    /// The census listing could not be queued: the service has as many requests waiting as it takes.
    #[error("the census listing cannot be queued: the gate queue is full; ask again later")]
    CensusQueueFull,
    /// The census listing was not answered: the gate service has stopped, the daemon is shutting down.
    #[error("the census listing was not answered: the gate service has stopped")]
    CensusStopped,
    /// The cached census listing of a commit cannot be read.
    #[error("cannot read the cached test census {path:?}")]
    CensusCache {
        /// The cache file.
        path: PathBuf,
        /// What reading it failed with.
        source: TextFileError,
    },
    /// The cached census listing of a commit does not parse, or cannot be written as JSON.
    #[error("invalid cached test census {path:?}")]
    CensusCacheParse {
        /// The cache file.
        path: PathBuf,
        /// The JSON error.
        source: serde_json::Error,
    },
    /// The cached census listing of a commit cannot be written.
    #[error("cannot write the cached test census {path:?}")]
    CensusCacheWrite {
        /// The cache file.
        path: PathBuf,
        /// What writing it failed with.
        source: ReplaceError,
    },
    /// The directory of the cached census listings cannot be made.
    #[error("cannot make the census directory {path:?}")]
    CensusDirectory {
        /// The directory.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// The file for the gate's output cannot be made.
    #[error("the gate cannot run: cannot make its log {path:?}")]
    Log {
        /// The log.
        path: PathBuf,
        /// What the operating system said.
        source: io::Error,
    },
    /// Every number of a task's gate logs is taken.
    #[error("the gate cannot run: task {task} has no gate log number left")]
    LogNumbers {
        /// The task.
        task: TaskId,
    },
    /// A path is not usable text.
    #[error("the gate cannot run: the path {path:?} is not valid")]
    Path {
        /// The path.
        path: PathBuf,
        /// What is wrong with it, when it is text.
        source: Option<InvalidValue>,
    },
    /// The `PATH` of the gate command cannot be made.
    #[error("the gate cannot run: the directories of agent_path cannot make a PATH")]
    AgentPath {
        /// What the standard library refused.
        source: std::env::JoinPathsError,
    },
    /// The name of an environment variable is not valid.
    #[error("the gate cannot run: {name:?} is not a valid name of an environment variable")]
    EnvName {
        /// The name.
        name: &'static str,
        /// What is wrong with it.
        source: InvalidValue,
    },
    /// The sandbox wrapper of a gate is missing, so the gate is refused before it starts anything.
    #[error("the gate command cannot be started: the sandbox wrapper {path:?} is missing")]
    SandboxWrapper {
        /// The `agent` binary the daemon runs its sandboxed gates through.
        path: PathBuf,
        /// Why the wrapper cannot be read; absent when it is there but is not a file.
        source: Option<io::Error>,
    },
    /// The gate command cannot be started.
    #[error("the gate command cannot be started: check `gate` of the repository in agents.toml")]
    Start {
        /// What the supervisor said.
        source: ProcessError,
    },
    /// The gate command cannot be waited for or stopped.
    #[error("the gate command cannot be supervised")]
    Supervise {
        /// What the supervisor said.
        source: ProcessError,
    },
    /// The clock gives a time that cannot be recorded.
    #[error("the clock gives a time that cannot be recorded")]
    Clock(#[from] InvalidTimestamp),
    /// The record of a gate that ran cannot be saved.
    #[error("the gate ran but its record for task {task} cannot be saved")]
    Record {
        /// The task.
        task: TaskId,
        /// What the store said.
        source: StoreError,
    },
    /// The stage check results of a task cannot be read or saved.
    #[error("the stage check results of task {task} cannot be used")]
    StageRecords {
        /// The task.
        task: TaskId,
        /// What the store said.
        source: StoreError,
    },
    /// A stage check names a token that `[stage_tokens]` of `secrets.toml` does not set.
    #[error(
        "stage check `{check}` of `{stage}` names token `{token}` that secrets.toml does not set in [stage_tokens]"
    )]
    StageTokenMissing {
        /// The key of the stage of the check.
        stage: &'static str,
        /// The check that names the token.
        check: CheckName,
        /// The token name absent from `secrets.toml`.
        token: CheckName,
    },
    /// A stage check ended with a test census mismatch, which stage checks do not run.
    #[error("a stage check ended with a test census mismatch, which stage checks do not run")]
    StageCensusMismatch,
}

impl GateError {
    /// What the client is told: a refusal when the gate itself or its configuration is wrong, a conflict when it was
    /// cancelled or dropped because the run that asked for it has ended, an internal failure for the rest.
    fn failure(&self) -> Failure {
        let kind = match self {
            Self::Cancelled | Self::RunEnded => FailureKind::Conflict,
            Self::PlanUnreadable { .. }
            | Self::Git { .. }
            | Self::Start { .. }
            | Self::SandboxWrapper { .. }
            | Self::Verification { .. }
            | Self::Wrapper { .. } => FailureKind::Refused,
            Self::Output { .. }
            | Self::OutputLimit
            | Self::CensusQueueFull
            | Self::CensusStopped
            | Self::CensusCache { .. }
            | Self::CensusCacheParse { .. }
            | Self::CensusCacheWrite { .. }
            | Self::CensusDirectory { .. }
            | Self::CensusList { .. }
            | Self::CensusCommand { .. }
            | Self::CensusEncoding { .. }
            | Self::CensusProgram { .. }
            | Self::Metadata(_)
            | Self::ReadMetadata { .. }
            | Self::Log { .. }
            | Self::LogNumbers { .. }
            | Self::Path { .. }
            | Self::AgentPath { .. }
            | Self::EnvName { .. }
            | Self::GitAfter { .. }
            | Self::Supervise { .. }
            | Self::Clock(_)
            | Self::Record { .. }
            | Self::StageRecords { .. }
            | Self::StageTokenMissing { .. }
            | Self::StageCensusMismatch
            | Self::AgentCheckBeforePublishing { .. } => FailureKind::Internal,
        };
        Failure {
            kind,
            message: match self {
                // The refusal already includes the parser text in the required repair instruction.
                Self::PlanUnreadable { .. } => self.to_string(),
                Self::Cancelled
                | Self::RunEnded
                | Self::Output { .. }
                | Self::OutputLimit
                | Self::CensusQueueFull
                | Self::CensusStopped
                | Self::CensusCache { .. }
                | Self::CensusCacheParse { .. }
                | Self::CensusCacheWrite { .. }
                | Self::CensusDirectory { .. }
                | Self::CensusList { .. }
                | Self::CensusCommand { .. }
                | Self::CensusEncoding { .. }
                | Self::CensusProgram { .. }
                | Self::Metadata(_)
                | Self::ReadMetadata { .. }
                | Self::Wrapper { .. }
                | Self::Verification { .. }
                | Self::Git { .. }
                | Self::Start { .. }
                | Self::SandboxWrapper { .. }
                | Self::Log { .. }
                | Self::LogNumbers { .. }
                | Self::Path { .. }
                | Self::AgentPath { .. }
                | Self::EnvName { .. }
                | Self::GitAfter { .. }
                | Self::Supervise { .. }
                | Self::Clock(_)
                | Self::Record { .. }
                | Self::StageRecords { .. }
                | Self::StageTokenMissing { .. }
                | Self::StageCensusMismatch
                | Self::AgentCheckBeforePublishing { .. } => error_chain(self),
            },
        }
    }
}

/// How a gate command's end is recorded: a zero exit is a pass, any other code a failure with that code, and a signal
/// a failure with the code a shell shows for it.
fn outcome_of(exit: ExitReport) -> GateOutcome {
    match exit {
        ExitReport::Exited { code } => {
            NonZeroI32::new(code).map_or(GateOutcome::Passed, |exit_code| GateOutcome::Failed { exit_code })
        }
        ExitReport::Signaled { signal } => GateOutcome::Failed {
            // A signal number is positive, so the sum is never zero; a sum that were zero would still be a failure.
            exit_code: NonZeroI32::new(SIGNAL_EXIT_BASE.saturating_add(signal)).unwrap_or(NonZeroI32::MIN),
        },
    }
}

/// Claims the first unused log file of `task` with `path`, records the next number in `next`, and returns the path,
/// its absolute form and its number.
async fn claim_log(
    home: &agent_runtime::store::Home,
    next: &mut HashMap<TaskId, NonZeroU32>,
    task: &TaskId,
    path: impl Fn(&TaskId, NonZeroU32) -> PathBuf,
) -> Result<(PathBuf, AbsolutePath, NonZeroU32), GateError> {
    let dir = home.task_dir(task);
    tokio::fs::create_dir_all(&dir).await.map_err(|source| GateError::Log {
        path: dir.clone(),
        source,
    })?;
    let mut number = next.get(task).copied().unwrap_or(NonZeroU32::MIN);
    loop {
        let log = path(task, number);
        let made = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&log)
            .await;
        match made {
            Ok(_claimed) => {
                let following = number
                    .checked_add(1)
                    .ok_or_else(|| GateError::LogNumbers { task: task.clone() })?;
                next.insert(task.clone(), following);
                let text = log.to_str().ok_or_else(|| GateError::Path {
                    path: log.clone(),
                    source: None,
                })?;
                let absolute = AbsolutePath::from_str(text).map_err(|source| GateError::Path {
                    path: log.clone(),
                    source: Some(source),
                })?;
                return Ok((log, absolute, number));
            }
            Err(source) if source.kind() == io::ErrorKind::AlreadyExists => {
                number = number
                    .checked_add(1)
                    .ok_or_else(|| GateError::LogNumbers { task: task.clone() })?;
            }
            Err(source) => return Err(GateError::Log { path: log, source }),
        }
    }
}

/// The open flags of an observation log: never follow a symlink at its path, and never block on a FIFO.
fn observation_log_flags() -> io::Result<i32> {
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    i32::try_from(flags.bits()).map_err(io::Error::other)
}

/// The shared log of an observed check: one file per stage, check and commit in the daemon-owned records
/// directory, created with a header on the first try. An existing file must be a regular file and is opened without
/// following a symlink.
pub(super) async fn open_observation_log(
    home: &Home,
    task: &TaskId,
    stage: StageName,
    check: &CheckName,
    commit: &CommitId,
) -> io::Result<(PathBuf, AbsolutePath)> {
    let dir = home.records_dir(task);
    tokio::fs::create_dir_all(&dir).await?;
    let name = format!("stage-{}-{}-{}.log", stage.as_str(), check.as_str(), commit.as_str());
    let path = dir.join(name);
    let text = path
        .to_str()
        .ok_or_else(|| io::Error::other("a stage log path is not UTF-8"))?;
    let absolute = AbsolutePath::from_str(text).map_err(io::Error::other)?;
    let flags = observation_log_flags()?;
    let mut create = tokio::fs::OpenOptions::new();
    create.write(true).append(true).create_new(true).custom_flags(flags);
    let (mut file, created) = match create.open(&path).await {
        Ok(file) => (file, true),
        Err(source) if source.kind() == io::ErrorKind::AlreadyExists => {
            let mut existing = tokio::fs::OpenOptions::new();
            existing.append(true).custom_flags(flags);
            (existing.open(&path).await?, false)
        }
        Err(source) => return Err(source),
    };
    if !file.metadata().await?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "an observation log is not a regular file",
        ));
    }
    if created {
        let header = format!(
            "== stage {} check {} at {} ==\n",
            stage.as_str(),
            check.as_str(),
            commit.as_str()
        );
        file.write_all(header.as_bytes()).await?;
        file.flush().await?;
    }
    Ok((path, absolute))
}

/// Logs a finished stage check at info when it passed and at warn otherwise, with its result fields.
fn log_stage_check_finished(job: &StageJob, record: &StageCheckRecord, result: StageCheckResult) {
    macro_rules! finished {
        ($level:ident $(, $exit_code:expr)?) => {
            tracing::$level!(
                event = LogEvent::StageCheckFinished.as_str(),
                team = %job.team,
                task = %job.task,
                stage = job.stage.as_str(),
                check = record.check.as_str(),
                commit = job.commit.as_str(),
                outcome = record.outcome.as_str(),
                $(exit_code = $exit_code,)?
                log = %record.log.as_path().display(),
                "a stage check finished"
            )
        };
    }
    match result {
        StageCheckResult::Passed => finished!(info),
        StageCheckResult::Failed { exit_code } => finished!(warn, exit_code.get()),
        StageCheckResult::TimedOut => finished!(warn),
    }
}

/// How a stage check's command end is recorded: a zero exit passed, any other code failed, and a timeout timed out.
fn stage_result_of(outcome: GateOutcome) -> Result<StageCheckResult, GateError> {
    match outcome {
        GateOutcome::Passed => Ok(StageCheckResult::Passed),
        GateOutcome::Failed { exit_code } => Ok(StageCheckResult::Failed { exit_code }),
        GateOutcome::TimedOut => Ok(StageCheckResult::TimedOut),
        // Stage checks run no test census, so a mismatch has no valid stage result to record.
        GateOutcome::TestCensusMismatch { .. } => Err(GateError::StageCensusMismatch),
    }
}

/// The name a log record gives `outcome`.
fn outcome_name(outcome: GateOutcome) -> &'static str {
    match outcome {
        GateOutcome::Passed => "passed",
        GateOutcome::Failed { .. } => "failed",
        GateOutcome::TimedOut => "timed_out",
        GateOutcome::TestCensusMismatch { .. } => "test_census_mismatch",
    }
}

/// Whether `record` is the refusal of the busy test lock: the gate command exited with [`LOCK_BUSY_EXIT`], not a
/// `before_pr_published` check.
fn refused_by_busy_lock(record: &GateRecord) -> bool {
    record.result.check.is_none()
        && matches!(record.result.outcome, GateOutcome::Failed { exit_code } if exit_code.get() == LOCK_BUSY_EXIT)
}

/// Whether a gate that ended with `outcome` at `finished_at` may be answered again without running, given the newest
/// answer of the human to the task's questions (`answered_at`, `None` when there is none).
fn answer_allows_reuse(outcome: GateOutcome, answered_at: Option<Timestamp>, finished_at: Timestamp) -> bool {
    match outcome {
        GateOutcome::Passed => true,
        GateOutcome::Failed { .. } | GateOutcome::TimedOut | GateOutcome::TestCensusMismatch { .. } => {
            match answered_at {
                None => true,
                // An answer at the moment the gate ended is an answer to it: the failure is run again.
                Some(at) => at < finished_at,
            }
        }
    }
}

/// The last gate of a task that gated its commit (the tree was clean before and after it), as far as a gate asked again
/// is concerned.
#[derive(Clone)]
struct LastGate {
    /// The team of the task whose gate it is: a pass answers the gates of other tasks of that team only.
    team: TeamId,
    /// The commit it gated.
    head: CommitId,
    /// The command it ran: a gate asked with another command (`agents.toml` changed) is run.
    command: CommandLine,
    /// The `before_pr_published` checks it ran: a gate asked with other checks is run.
    checks: Vec<StageCheck>,
    /// Its record, with the log of the gate that ran.
    record: GateRecord,
    /// How many gates ran and failed in a row on `head` with `command`, this one included; 0 when it passed.
    failures: u32,
}

/// A gate that answers a gate asked again without running, as [`Service::reusable`] found it.
struct Reused {
    /// The record of the gate that ran, with its log.
    record: GateRecord,
    /// How many gates ran and failed in a row on its commit; 0 when it passed.
    failures: u32,
    /// The other task whose gate passed on the same commit; `None` when the gate was the asking task's own.
    from: Option<TaskId>,
}

/// The task and wait-mark path watched for a gate command that may wait in line for the machine test lock.
#[derive(Debug, Clone, Copy)]
struct LockWatch<'a> {
    /// The task the command judges, logged when a wait for the test lock runs past the limit.
    task: &'a TaskId,
    /// The file `tools/test-lock.sh` marks its wait in.
    mark: &'a Path,
    /// The priority the gate runs with, given to the command as [`TEST_LOCK_PRIORITY_VARIABLE`].
    priority: GatePriority,
}

/// How long a command may run and what stops it early: the gate job's, or a census listing's own.
#[derive(Debug, Clone, Copy)]
struct RunControl<'a> {
    /// How long the command may run before it is stopped and counts as timed out.
    timeout: Duration,
    /// Cancelled when the work the command belongs to is cancelled: the command is stopped.
    cancel: &'a CancellationToken,
    /// The task and wait mark watched for a wait in line for the machine test lock; `None` for commands that never
    /// watch a mark (the census listings).
    lock_watch: Option<LockWatch<'a>>,
}

impl<'a> RunControl<'a> {
    /// The control the gate `job` runs its non-gate helper commands with (no wait mark watched).
    fn of(job: &'a GateJob) -> Self {
        Self {
            timeout: job.timeout,
            cancel: &job.cancel,
            lock_watch: None,
        }
    }

    /// The control the gate `job` runs its gate command with, watching `mark` for a wait in line for the machine test
    /// lock.
    fn for_gate(job: &'a GateJob, mark: &'a Path, priority: GatePriority) -> Self {
        Self {
            timeout: job.timeout,
            cancel: &job.cancel,
            lock_watch: Some(LockWatch {
                task: &job.task,
                mark,
                priority,
            }),
        }
    }
}

/// What a wait for the gate command saw.
enum Ended<'a> {
    /// The command ended.
    Exited(Result<ExitReport, ProcessError>),
    /// It ran over its timeout.
    TimedOut,
    /// It waited for the machine test lock in one stretch longer than the limit.
    LockWaitExpired {
        /// The task whose gate waited past the limit.
        task: &'a TaskId,
        /// How long it waited in that one stretch, for the log.
        waited: Duration,
    },
    /// The job was cancelled.
    Cancelled,
}

/// The service: the state of the loop that runs the jobs.
#[derive(Clone)]
struct Service {
    /// What it is made of.
    parts: GateParts,
    /// Cargo cache policy for every command this service launches.
    build: Build,
    /// Verification isolation policy.
    verify: Verify,
    /// Kernel capabilities probed before any verification command starts.
    support: KernelSupport,
    /// Machine test lock path read once when this service starts.
    test_lock: PathBuf,
    /// Where the gates that ran are recorded.
    history: History,
    /// Runs the gate commands: one slot for each gate that may run at once, and one for a census listing beside them.
    supervisor: Supervisor,
    /// The number the next log of each task is tried with.
    next_log: HashMap<TaskId, NonZeroU32>,
    /// The number the next stage check log of each task is tried with.
    next_stage_log: HashMap<TaskId, NonZeroU32>,
    /// The last gate of each task that gated its commit: one entry a task, kept while the service runs.
    last: HashMap<TaskId, LastGate>,
    /// Shared daemon factory binding task and verification Git commands to recorded creation identities.
    task_git: agent_runtime::git::task::TaskGit,
    /// The harness's texts, for the note a failed sandboxed gate gets about refused file access. `None` adds no note.
    texts: Option<Arc<HarnessPrompts>>,
    /// The priority of the job this clone runs; `None` for the service itself, which runs no job.
    priority: Option<GatePriority>,
    /// The settings of the home: the stage checks' token names and their values in `secrets.toml`.
    settings: Option<Arc<Settings>>,
    /// Shared `[resources.NAME]` lock board used by stage checks declaring `needs`.
    resources: Arc<super::resources::Board>,
}

impl Service {
    /// A service made of `parts`.
    fn new(parts: GateParts) -> Self {
        let task_git = agent_runtime::git::task::TaskGit::new(parts.store.home().clone());
        Self {
            parts,
            build: Build::default(),
            verify: Verify::default(),
            support: probe_kernel(),
            test_lock: std::env::var_os("TEST_LOCK_FILE").map_or_else(
                || PathBuf::from(crate::daemon::owner::test_lock::DEFAULT_LOCK_FILE),
                PathBuf::from,
            ),
            history: History::disabled(),
            supervisor: Supervisor::new(NonZeroUsize::MIN),
            next_log: HashMap::new(),
            next_stage_log: HashMap::new(),
            last: HashMap::new(),
            task_git,
            texts: None,
            priority: None,
            settings: None,
            resources: Arc::new(super::resources::Board::default()),
        }
    }

    /// The same service with the home's settings, for the tokens of stage checks.
    fn with_settings(mut self, settings: Arc<Settings>) -> Self {
        self.settings = Some(settings);
        self
    }

    /// The same service, ending the log of a failed sandboxed gate whose step logs show refused file access with the
    /// sandbox's contract from `texts`.
    fn with_texts(mut self, texts: Arc<HarnessPrompts>) -> Self {
        self.texts = Some(texts);
        self
    }

    /// Uses the daemon's shared [`agent_runtime::git::task::TaskGit`] factory so refusals fail the owning task as well as the gate.
    fn with_task_git(mut self, task_git: agent_runtime::git::task::TaskGit) -> Self {
        self.task_git = task_git;
        self
    }

    /// The verification policy and kernel capabilities fixed when the daemon starts.
    fn with_verification(mut self, policy: Verify, support: KernelSupport) -> Self {
        self.supervisor = Supervisor::new(NonZeroUsize::MIN.saturating_add(policy.gates_at_once()));
        self.verify = policy;
        self.support = support;
        self
    }

    /// The same service with the configured Cargo cache policy.
    fn with_build(mut self, build: Build) -> Self {
        self.build = build;
        self
    }

    /// The same service, recording the gates that run in `history`.
    fn with_history(mut self, history: History) -> Self {
        self.history = history;
        self
    }

    /// Takes back what `served`, a clone of this service that ran a job of `task`, did for that task: its next log
    /// number and its last gate. The entries of the other tasks stay as they are.
    fn take_back(&mut self, task: &TaskId, mut served: Service) {
        match served.next_log.remove(task) {
            Some(next) => {
                self.next_log.insert(task.clone(), next);
            }
            None => {
                self.next_log.remove(task);
            }
        }
        match served.next_stage_log.remove(task) {
            Some(next) => {
                self.next_stage_log.insert(task.clone(), next);
            }
            None => {
                self.next_stage_log.remove(task);
            }
        }
        match served.last.remove(task) {
            Some(last) => {
                self.last.insert(task.clone(), last);
            }
            None => {
                self.last.remove(task);
            }
        }
    }

    /// Runs `job` and answers its client.
    async fn serve(&mut self, job: GateJob) {
        let span = tracing::error_span!("gate", team = %job.team, task = %job.task);
        let outcome = match self.execute(&job).instrument(span.clone()).await {
            Err(GateError::PlanUnreadable { error }) => {
                refuse_unreadable_plan(job, error);
                return;
            }
            outcome => outcome,
        };
        let GateJob {
            task,
            team,
            reply,
            hold,
            ..
        } = job;
        // The run's silence is counted from here on: whatever the client does with the answer is the run's own.
        drop(hold);
        let answer = match outcome {
            Ok(record) => Ok(Reply::GateRecorded { record }),
            Err(error) => {
                let _entered = span.enter();
                if matches!(error, GateError::Cancelled) {
                    tracing::warn!(
                        event = LogEvent::RequestRefused.as_str(),
                        task = %task,
                        error = %error_chain(&error),
                        "a gate was not run or not recorded"
                    );
                } else if matches!(error, GateError::RunEnded) {
                    tracing::info!(
                        event = LogEvent::GateDropped.as_str(),
                        task = %task,
                        team = %team,
                        "a queued gate was dropped because its run has ended"
                    );
                } else if let GateError::Verification {
                    source: VerificationError::SandboxUnavailable { .. },
                } = &error
                {
                    tracing::error!(
                        event = LogEvent::SandboxUnavailable.as_str(),
                        task = %task,
                        cause = "sandbox_unavailable",
                        error = %error_chain(&error),
                        "gate sandbox unavailable: the gate is refused before its command starts"
                    );
                } else {
                    tracing::error!(
                        event = LogEvent::GateCannotStart.as_str(),
                        task = %task,
                        error = %error_chain(&error),
                        "a gate was not run or not recorded"
                    );
                }
                Err(error.failure())
            }
        };
        if reply.send(answer).is_err() {
            // The client went away while it waited: nobody is left to tell. The record, if any, is kept all the same.
            tracing::debug!(
                event = LogEvent::PeerGone.as_str(),
                task = %task,
                "the client of a gate went away before its answer"
            );
        }
    }

    /// Runs the stage job `job` and answers its client.
    async fn serve_stage(&mut self, job: StageJob) {
        let span = tracing::error_span!("stage", team = %job.team, task = %job.task, stage = job.stage.as_str());
        let outcome = self.execute_stage(&job).instrument(span.clone()).await;
        let StageJob {
            task,
            team,
            reply,
            ticket,
            ..
        } = job;
        // The count goes off before the answer, so a reader that gets the answer finds the job no longer counted.
        drop(ticket);
        let answer = match outcome {
            Ok(records) => Ok(records),
            Err(error) => {
                let _entered = span.enter();
                if matches!(error, GateError::Cancelled) {
                    tracing::warn!(
                        event = LogEvent::RequestRefused.as_str(),
                        task = %task,
                        error = %error_chain(&error),
                        "a stage check was not run or not recorded"
                    );
                } else {
                    tracing::error!(
                        event = LogEvent::GateCannotStart.as_str(),
                        task = %task,
                        team = %team,
                        error = %error_chain(&error),
                        "a stage check was not run or not recorded"
                    );
                }
                Err(error.failure())
            }
        };
        if reply.send(answer).is_err() {
            tracing::debug!(
                event = LogEvent::PeerGone.as_str(),
                task = %task,
                "the client of a stage check went away before its answer"
            );
        }
    }

    /// Runs the checks of `job` in order; a failed try of an observed check records nothing and appends to its log.
    #[expect(
        clippy::too_many_lines,
        reason = "the observed-check branch shares the stage job's single checkout and loop"
    )]
    async fn execute_stage(&mut self, job: &StageJob) -> Result<Vec<StageCheckRecord>, GateError> {
        if job.cancel.is_cancelled() {
            return Err(GateError::Cancelled);
        }
        let mut records =
            self.parts
                .store
                .load_stage_records(&job.task)
                .await
                .map_err(|source| GateError::StageRecords {
                    task: job.task.clone(),
                    source,
                })?;
        let mut observations =
            self.parts
                .store
                .load_observations(&job.task)
                .await
                .map_err(|source| GateError::StageRecords {
                    task: job.task.clone(),
                    source,
                })?;
        let kept = observations.len();
        observations.retain(|entry| {
            let in_job = entry.stage == job.stage
                && entry.commit == job.commit
                && job.checks.iter().any(|check| check.name == entry.check);
            if !in_job {
                // Another job's active observation: this job neither runs nor settles it.
                return true;
            }
            match records
                .iter()
                .find(|record| is_record_of(record, entry.stage, &entry.commit, &entry.check))
            {
                None => true,
                // Keep an observation whose check this job reruns, so the rerun is observed again.
                Some(record) => job.again.reruns(record.outcome),
            }
        });
        if observations.len() != kept {
            self.parts
                .store
                .save_observations(&job.task, &observations)
                .await
                .map_err(|source| GateError::StageRecords {
                    task: job.task.clone(),
                    source,
                })?;
        }
        let pending: Vec<StageCheckJob> = job
            .checks
            .iter()
            .filter(|check| {
                let recorded = records
                    .iter()
                    .find(|record| is_record_of(record, job.stage, &job.commit, &check.name));
                match recorded {
                    None => true,
                    Some(record) => job.again.reruns(record.outcome),
                }
            })
            .cloned()
            .collect();
        if pending.is_empty() {
            return Ok(stage_reply(job, &records, Vec::new()));
        }
        let number = self.next_stage_log.get(&job.task).copied().unwrap_or(NonZeroU32::MIN);
        let checkout = self.prepare_stage_verification(job, number).await?;
        let mut newly = Vec::with_capacity(pending.len());
        let executed: Result<(), GateError> = async {
            for check in pending {
                if job.cancel.is_cancelled() {
                    return Err(GateError::Cancelled);
                }
                let observed = observations
                    .iter()
                    .any(|entry| entry.stage == job.stage && entry.commit == job.commit && entry.check == check.name);
                let (log, log_path) = if observed {
                    open_observation_log(self.parts.store.home(), &job.task, job.stage, &check.name, &job.commit)
                        .await
                        .map_err(|source| GateError::Log {
                            path: self.parts.store.home().records_dir(&job.task),
                            source,
                        })?
                } else {
                    let (path, absolute, _number) = self.open_stage_log(&job.task).await?;
                    (path, absolute)
                };
                // The shared observation log keeps its name across tries, so its sandbox transcript is removed before
                // each try; `checkout_command` creates the transcript with `create_new`.
                if observed && checkout.sandbox_plan().is_some() {
                    let diagnostics = log_path.as_path().with_extension("sandbox");
                    match tokio::fs::remove_file(&diagnostics).await {
                        Ok(()) => {}
                        Err(source) if source.kind() == io::ErrorKind::NotFound => {}
                        Err(source) => {
                            return Err(GateError::Log {
                                path: diagnostics,
                                source,
                            });
                        }
                    }
                }
                let result = self.run_stage_check(job, &checkout, &check, &log).await?;
                let finished_at = Timestamp::now(&self.parts.clock)?;
                if observed && result != StageCheckResult::Passed {
                    continue;
                }
                let record = StageCheckRecord::new(
                    job.stage,
                    check.name.clone(),
                    job.commit.clone(),
                    result,
                    log_path,
                    finished_at,
                );
                if let Some(existing) = records
                    .iter_mut()
                    .find(|existing| is_record_of(existing, record.stage, &record.commit, &record.check))
                {
                    *existing = record.clone();
                } else {
                    records.push(record.clone());
                }
                // Only this check's record is written: an agent stage check running beside this command check writes its
                // own record from the owner, and saving the whole vector would drop it.
                self.parts
                    .store
                    .upsert_stage_record(&job.task, &record)
                    .await
                    .map_err(|source| GateError::StageRecords {
                        task: job.task.clone(),
                        source,
                    })?;
                log_stage_check_finished(job, &record, result);
                newly.push(record);
                let before = observations.len();
                observations.retain(|entry| {
                    !(entry.stage == job.stage && entry.commit == job.commit && entry.check == check.name)
                });
                if observations.len() != before {
                    self.parts
                        .store
                        .save_observations(&job.task, &observations)
                        .await
                        .map_err(|source| GateError::StageRecords {
                            task: job.task.clone(),
                            source,
                        })?;
                }
            }
            Ok(())
        }
        .await;
        let cleanup = checkout.close().await;
        match executed {
            Ok(()) => {
                cleanup.map_err(|source| GateError::Verification { source })?;
                Ok(stage_reply(job, &records, newly))
            }
            Err(error) => {
                if let Err(cleanup) = cleanup {
                    tracing::warn!(
                        task = %job.task,
                        error = %error_chain(&cleanup),
                        "cannot remove failed stage verification"
                    );
                }
                Err(error)
            }
        }
    }

    /// The process spec of a stage check, with `AGENT_STAGE_TOKEN` when the check names a token, and the token.
    fn stage_command_spec(
        &self,
        job: &StageJob,
        check: &StageCheckJob,
        log: &Path,
    ) -> Result<(ProcessSpec, Option<Secret>), GateError> {
        let token = self.stage_token(job.stage, check)?;
        let mut spec = self.command_spec(check.run.program(), check.run.args().as_slice(), &job.source, log)?;
        if let Some(token) = &token {
            let name = EnvName::from_str(STAGE_TOKEN_VARIABLE).map_err(|source| GateError::EnvName {
                name: STAGE_TOKEN_VARIABLE,
                source,
            })?;
            spec.env.insert(name, token.expose().to_owned());
        }
        Ok((spec, token))
    }

    /// The token value `check` of `stage` names, or `None` when the check names none.
    ///
    /// A check that names a token never runs without it: a missing token or unloaded settings fail the stage with
    /// [`GateError::StageTokenMissing`].
    fn stage_token(&self, stage: StageName, check: &StageCheckJob) -> Result<Option<Secret>, GateError> {
        let Some(token_name) = &check.token else {
            return Ok(None);
        };
        let missing = || GateError::StageTokenMissing {
            stage: stage.as_str(),
            check: check.name.clone(),
            token: token_name.clone(),
        };
        let settings = self.settings.as_ref().ok_or_else(missing)?;
        let secret = settings.secrets.stage_tokens().get(token_name).ok_or_else(missing)?;
        Ok(Some(secret.clone()))
    }

    /// Acquires any declared resources, runs one stage check in `checkout`, releases the locks, and returns its result.
    async fn run_stage_check(
        &self,
        job: &StageJob,
        checkout: &VerificationCheckout,
        check: &StageCheckJob,
        log: &Path,
    ) -> Result<StageCheckResult, GateError> {
        let (spec, token) = self.stage_command_spec(job, check, log)?;
        let (guards, min_hold) = match stage_resources::acquire_in_order(
            &self.resources,
            &self.parts.clock,
            &job.task,
            &check.name,
            &check.needs,
            &job.cancel,
        )
        .await?
        {
            stage_resources::AcquireOutcome::Acquired(guards, min_hold) => (guards, min_hold),
            stage_resources::AcquireOutcome::Cancelled => return Err(GateError::Cancelled),
            stage_resources::AcquireOutcome::TimedOut(r, m) => {
                append_stage_note(log, &format!("waited for resource {r} past {m} minutes\n")).await?;
                return Ok(StageCheckResult::TimedOut);
            }
            stage_resources::AcquireOutcome::Refused(reason) => {
                append_stage_note(log, &format!("{reason}\n")).await?;
                return Ok(StageCheckResult::Failed {
                    exit_code: RESOURCE_REFUSED_CODE,
                });
            }
        };
        let devices: Vec<PathBuf> = check.needs.iter().flat_map(|r| self.resources.devices(r)).collect();
        let run = RunControl {
            timeout: min_hold.map_or(check.timeout, |hold| check.timeout.min(hold)),
            cancel: &job.cancel,
            lock_watch: None,
        };
        let outcome = self
            .checkout_command(
                run,
                log,
                checkout,
                spec,
                token.as_ref(),
                Some((check.name.as_str(), &devices)),
            )
            .await?
            .outcome;
        drop(guards);
        stage_result_of(outcome)
    }

    /// Drops a queued reviewer or investigator gate when the shared state shows its task has no live run.
    async fn check_asking_run_live(&self, job: &GateJob) -> Result<(), GateError> {
        if !matches!(job.role, Role::Reviewer | Role::Investigator | Role::Security) {
            return Ok(());
        }
        match self.parts.store.load().await {
            Ok(state) => {
                if state
                    .find_task(&job.task)
                    .and_then(|found| found.member.current_run())
                    .is_none()
                {
                    return Err(GateError::RunEnded);
                }
            }
            Err(error) => {
                // A state-read failure falls back to running the gate so a live run's gate is not dropped.
                tracing::warn!(
                    task = %job.task,
                    error = %error_chain(&error),
                    "could not read shared state to check whether the asking run is still live; the gate will run"
                );
            }
        }
        Ok(())
    }

    /// Runs the gate of `job`: looks at the worktree, runs the command and records the result.
    async fn execute(&mut self, job: &GateJob) -> Result<GateRecord, GateError> {
        if job.cancel.is_cancelled() {
            return Err(GateError::Cancelled);
        }
        self.check_asking_run_live(job).await?;
        match try_read_plan(&job.worktree).await {
            Ok(None | Some(_)) => {}
            Err(PlanFileError::Parse { source, .. }) => {
                return Err(GateError::PlanUnreadable { error: source });
            }
            Err(error @ PlanFileError::Read(_)) => {
                // Only a parser failure refuses a gate; an I/O failure leaves the existing gate behavior intact.
                tracing::warn!(
                    event = LogEvent::GatePlanUnreadable.as_str(),
                    task = %job.task,
                    error = %error_chain(&error),
                    path = %job.worktree.as_path().join(".agent/plan.md").display(),
                    "the plan could not be read; the gate will run"
                );
            }
        }
        let started_at = Timestamp::now(&self.parts.clock);
        let before_git = self.task_git.git(&job.task, &job.worktree, lookup_identity());
        let before = inspect(&before_git)
            .await
            .map_err(|source| GateError::Git {
                worktree: job.worktree.as_path().to_path_buf(),
                source,
            })
            .inspect_err(|error| self.record_capture_loss_or_clock(job, started_at.as_ref().ok().copied(), error))?;
        let answered_at = job.answered_at;
        if let Some(reused) = self.reusable(job, &before, answered_at) {
            return self.reuse(job, reused).await;
        }
        let (log, log_text) = self.open_log(&job.task).await?;
        announce_gate_started(job, &before.head);
        let (mode, mut outcome, check, finished_at, after) = self
            .run_verification_checkout(job, &before.head, &log, started_at.as_ref().ok().copied())
            .await?;
        if outcome == GateOutcome::Passed && self.task_git.check(&job.task).is_err() {
            const BOUNDARY_EXIT: std::num::NonZeroI32 = std::num::NonZeroI32::new(1).unwrap();
            outcome = GateOutcome::Failed {
                exit_code: BOUNDARY_EXIT,
            };
        }
        if matches!(outcome, GateOutcome::TimedOut) {
            Self::warn_timed_out(job, check.as_ref());
        }
        let head = before.head.clone();
        let record = GateRecord {
            tree: before.merged_with(&after),
            result: GateResult {
                head,
                finished_at,
                outcome,
                log: log_text,
                check,
            },
        };
        if matches!(record.tree, GateTree::NotClean) {
            tracing::warn!(
                event = LogEvent::GateDirtyTree.as_str(),
                task = %job.task,
                "a gate left a dirty worktree or moved HEAD"
            );
        }
        let mode_name = mode.map_or("off", agent_runtime::sandbox::SandboxMode::as_str);
        let metadata = serde_json::json!({"head": &record.result.head, "sandbox": mode_name});
        replace_text_file(&log.with_extension("verification.json"), &metadata.to_string(), 0o600).await?;
        // Only a sandboxed gate logs an event: `sandbox_applied` is documented for Landlock protections;
        // an unsandboxed gate keeps its mode in the companion file and logs nothing here.
        if let Some(mode) = mode {
            tracing::info!(event = LogEvent::SandboxApplied.as_str(),
                task = %job.task, head = %record.result.head, mode = mode.as_str(), log = %log.display(), "gate verification policy");
        }
        match started_at {
            Ok(started_at) => self.record(job, started_at, &record),
            Err(ref error) => self.record_capture_loss(job, finished_at, error),
        }
        self.parts
            .store
            .save_gate_record(&job.task, &record)
            .await
            .map_err(|source| GateError::Record {
                task: job.task.clone(),
                source,
            })?;
        self.parts
            .store
            .save_gate_record_copy(&job.task, &record)
            .await
            .map_err(|source| GateError::Record {
                task: job.task.clone(),
                source,
            })?;
        self.remember(job, &record, answered_at);
        self.announce(job, &record);
        Ok(record)
    }

    /// Prepares, executes and tears down a verification checkout for `head`, preserving primary execution errors.
    async fn run_verification_checkout(
        &self,
        job: &GateJob,
        head: &CommitId,
        log: &Path,
        started_at: Option<Timestamp>,
    ) -> Result<
        (
            Option<agent_runtime::sandbox::SandboxMode>,
            GateOutcome,
            Option<CheckName>,
            Timestamp,
            Inspected,
        ),
        GateError,
    > {
        let checkout = self.prepare_verification(job, head).await?;
        let mode = checkout.sandbox_plan().map(agent_runtime::sandbox::SandboxPlan::mode);
        let executed = self.execute_checkout(job, log, &checkout, started_at).await;
        let cleanup = checkout.close().await;
        match executed {
            Ok((outcome, check, finished_at, after)) => {
                cleanup?;
                Ok((mode, outcome, check, finished_at, after))
            }
            Err(error) => {
                if let Err(cleanup) = cleanup {
                    // Execution already failed; preserve that cause and report teardown separately.
                    tracing::warn!(task = %job.task, error = %error_chain(&cleanup), "cannot remove failed gate verification");
                }
                Err(error)
            }
        }
    }

    /// Prepares precisely the commit inspected before the gate log was claimed.
    async fn prepare_verification(&self, job: &GateJob, head: &CommitId) -> Result<VerificationCheckout, GateError> {
        let number = self
            .next_log
            .get(&job.task)
            .and_then(|next| next.get().checked_sub(1))
            .ok_or_else(|| GateError::LogNumbers { task: job.task.clone() })?;
        let source_git = self.task_git.git(
            &job.task,
            &job.worktree,
            CommitIdentity::new("Verification".into(), "verification@example.com".into(), None),
        );
        self.prepare_verification_checkout(job.task.as_str(), &job.worktree, head, &number.to_string(), source_git)
            .await
    }

    /// Prepares the verification checkout of `job` for its commit, in the directory named after its first log.
    async fn prepare_stage_verification(
        &self,
        job: &StageJob,
        number: NonZeroU32,
    ) -> Result<VerificationCheckout, GateError> {
        let identity = CommitIdentity::new("Verification".into(), "verification@example.com".into(), None);
        let source_git = match self.task_git.home().worktree_of(job.source.as_path()) {
            Some((_repo, task)) => self.task_git.git(&task, &job.source, identity),
            None => self.task_git.checkout(job.source.clone(), identity),
        };
        self.prepare_verification_checkout(
            &format!("stage-{}", job.task.as_str()),
            &job.source,
            &job.commit,
            &format!("check-{}-{number}", std::process::id()),
            source_git,
        )
        .await
    }

    /// Prepares a fresh verification checkout of `head` from `source` under `verify/<owner>/<name>`; the checkout's
    /// directory is named after `owner` so the protected identity record matches it.
    async fn prepare_verification_checkout(
        &self,
        owner: &str,
        source: &AbsolutePath,
        head: &CommitId,
        name: &str,
        source_git: Git,
    ) -> Result<VerificationCheckout, GateError> {
        let directory = self.parts.store.home().root().join("verify").join(owner).join(name);
        VerificationCheckout::prepare_with_git(
            VerificationRequest {
                directory: absolute(&directory)?,
                source: source.clone(),
                head: head.clone(),
                policy: self.verify,
                test_lock: absolute(&self.test_lock)?,
                temporary_root: absolute(&std::env::temp_dir())?,
                support: self.support,
            },
            source_git,
            self.parts.store.home(),
        )
        .await
        .map_err(|source| GateError::Verification { source })
    }

    /// Refuses a sandboxed gate whose `agent` wrapper is not a file, before the gate command is started.
    async fn check_wrapper(&self) -> Result<(), GateError> {
        let path = self.parts.agent_binary_dir.as_path().join("agent");
        match tokio::fs::metadata(&path).await {
            Ok(metadata) if metadata.is_file() => Ok(()),
            Ok(_) => Err(GateError::SandboxWrapper { path, source: None }),
            Err(source) => Err(GateError::SandboxWrapper {
                path,
                source: Some(source),
            }),
        }
    }

    /// Lists the tests inside the same isolated checkout as the gate.
    async fn list_checkout(
        &self,
        run: RunControl<'_>,
        checkout: &VerificationCheckout,
        log: &Path,
    ) -> Result<agent_core::census::CensusList, GateError> {
        let program =
            agent_core::config::Program::from_str("cargo").map_err(|source| GateError::CensusProgram { source })?;
        let args: Vec<String> = [
            "nextest",
            "list",
            "--workspace",
            "--all-features",
            "--locked",
            // A default filter would hide tests from the list and from the run alike, and the counts would match.
            "--ignore-default-filter",
            "--message-format",
            "json",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let spec = self.command_spec(&program, &args, checkout.checkout(), log)?;
        let captured = self.checkout_command(run, log, checkout, spec, None, None).await?;
        if captured.outcome != GateOutcome::Passed {
            return Err(GateError::CensusCommand {
                outcome: captured.outcome,
            });
        }
        Ok(agent_core::census::CensusList::parse_nextest_list(&String::from_utf8(
            captured.stdout,
        )?)?)
    }

    /// Inspects the verification tree only after its complete process group has ended.
    async fn execute_checkout(
        &self,
        job: &GateJob,
        log: &Path,
        checkout: &VerificationCheckout,
        started_at: Option<Timestamp>,
    ) -> Result<(GateOutcome, Option<CheckName>, Timestamp, Inspected), GateError> {
        let listed = if self.verify.census() == agent_core::config::Census::Nextest {
            match self
                .list_checkout(RunControl::of(job), checkout, &log.with_extension("list.log"))
                .await
            {
                Ok(listed) => Some(Ok(listed)),
                // A listing that did not give an inventory is judged with the gate's own outcome below; any other
                // failure (cancellation, a refused or unreadable capture, a sandbox problem) stops the gate before it runs.
                Err(
                    error @ (GateError::CensusCommand { .. }
                    | GateError::CensusList { .. }
                    | GateError::CensusEncoding { .. }),
                ) => Some(Err(error)),
                Err(error) => return Err(error),
            }
        } else {
            None
        };
        let mark = checkout.temporary().as_path().join(TEST_LOCK_MARK_FILE);
        let captured = self
            .checkout_command(
                RunControl::for_gate(
                    job,
                    &mark,
                    self.priority.unwrap_or_else(|| GatePriority::of_role(job.role)),
                ),
                log,
                checkout,
                self.spec(job, log)?,
                None,
                None,
            )
            .await?;
        let mut outcome = captured.outcome;
        let listed = match listed {
            Some(Ok(listed)) => Some(listed),
            Some(Err(error)) if outcome == GateOutcome::Passed => return Err(error),
            Some(Err(error)) => {
                // The gate independently failed; retain its actionable output and recorded failure.
                tracing::debug!(task = %job.task, error = %error_chain(&error), "test inventory unavailable for failed gate");
                None
            }
            None => None,
        };
        if let Some(listed) = listed
            && outcome == GateOutcome::Passed
        {
            let mut bytes = captured.stdout;
            bytes.push(b'\n');
            bytes.extend(captured.stderr);
            let counts = std::str::from_utf8(&bytes).map(agent_core::census::summary_counts);
            let runnable = listed.runnable_count();
            let mismatch = match counts {
                Ok(Ok(counts)) if counts.ran == runnable => None,
                Ok(Ok(counts)) => Some((Some(counts.ran), Some(counts.skipped))),
                Ok(Err(_)) | Err(_) => Some((None, None)),
            };
            if let Some((ran, skipped)) = mismatch {
                outcome = GateOutcome::TestCensusMismatch {
                    listed: runnable,
                    ran,
                    skipped,
                };
                tracing::warn!(event = LogEvent::TestCensusMismatch.as_str(), task = %job.task, listed = runnable, ran = ran, skipped = skipped, log = %log.display(), "gate test census mismatch");
            }
        }
        let mut check = None;
        if outcome == GateOutcome::Passed
            && let Some((failed, failed_check)) = self.run_before_pr_published_checks(job, log, checkout).await?
        {
            outcome = failed;
            check = Some(failed_check);
        }
        let finished_at = Timestamp::now(&self.parts.clock)
            .inspect_err(|error| self.record_capture_loss_or_clock(job, started_at, error))?;
        let after_git = self.task_git.git(&job.task, checkout.checkout(), lookup_identity());
        let after = inspect(&after_git)
            .await
            .map_err(|source| GateError::GitAfter {
                worktree: checkout.checkout().as_path().to_owned(),
                log: log.to_owned(),
                source,
            })
            .inspect_err(|error| self.record_capture_loss(job, finished_at, error))?;
        // The step logs are read from the checkout, which the caller removes once this returns.
        if !matches!(outcome, GateOutcome::Passed) {
            let refused = step_logs::keep(checkout.checkout().as_path(), log, &job.task).await;
            if checkout.sandbox_plan().is_some() && !refused.is_empty() {
                self.explain_refusals(job, log, &refused).await;
            }
        }
        Ok((outcome, check, finished_at, after))
    }

    /// Runs the repository's `before_pr_published` checks in `checkout`, after the gate command passed, in order. Each
    /// check appends its output to `log` under its header and has its own timeout; the first failed or timed-out check
    /// stops the sequence and is returned with its outcome.
    async fn run_before_pr_published_checks(
        &self,
        job: &GateJob,
        log: &Path,
        checkout: &VerificationCheckout,
    ) -> Result<Option<(GateOutcome, CheckName)>, GateError> {
        for stage_check in &job.checks {
            let header = format!("== before_pr_published check {} ==\n", stage_check.name());
            append_note(log, &header).await.map_err(|source| GateError::Log {
                path: log.to_path_buf(),
                source,
            })?;
            // `before_pr_published` refuses agent checks when the rules file is read, so every check has a command; a
            // job that carries one anyway is a daemon bug and is not swallowed.
            let Some(run) = stage_check.run() else {
                return Err(GateError::AgentCheckBeforePublishing {
                    name: stage_check.name().clone(),
                });
            };
            let spec = self.command_spec(run.program(), run.args().as_slice(), checkout.checkout(), log)?;
            let run = RunControl {
                timeout: stage_check.timeout().as_duration(),
                cancel: &job.cancel,
                lock_watch: None,
            };
            // `checkout_command` creates the wrapper transcript at the `.sandbox` sibling of this base, so the
            // `check-` prefix keeps it apart from the gate's own `gate-N.list.sandbox` census diagnostics.
            let diagnostics_base = log.with_extension(format!("check-{}.log", stage_check.name()));
            let captured = self
                .checkout_command(run, &diagnostics_base, checkout, spec, None, None)
                .await?;
            if captured.outcome != GateOutcome::Passed {
                return Ok(Some((captured.outcome, stage_check.name().clone())));
            }
        }
        Ok(None)
    }

    /// Logs a timed-out gate warning with the timeout of the check that timed out, or of the gate command itself.
    fn warn_timed_out(job: &GateJob, check: Option<&CheckName>) {
        let timeout = check
            .and_then(|name| job.checks.iter().find(|stage| stage.name() == name))
            .map_or(job.timeout, |stage| stage.timeout().as_duration());
        tracing::warn!(
            event = LogEvent::GateTimedOut.as_str(),
            task = %job.task,
            timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
            "a gate timed out"
        );
    }

    /// Ends the log `log` of a failed sandboxed gate with the sandbox's contract, for the `steps` whose full log shows
    /// refused file access. The note only explains the failure: when it cannot be written, that is logged and the gate's
    /// outcome stands.
    async fn explain_refusals(&self, job: &GateJob, log: &Path, steps: &[String]) {
        let Some(texts) = &self.texts else {
            return;
        };
        let written = match refusal_note(texts, steps) {
            Ok(note) => append_note(log, &note).await.map_err(RefusalNoteError::Write),
            Err(error) => Err(error),
        };
        if let Err(error) = written {
            tracing::warn!(
                event = LogEvent::GateLogCopyFailed.as_str(),
                task = %job.task,
                path = %log.display(),
                error = %error_chain(&error),
                "the note about refused file access is not added to the gate log"
            );
        }
    }

    /// Executes one step and checks the daemon-owned sandbox diagnostics before trusting its output. The transcript
    /// is written to the `.sandbox` sibling of `diagnostics_base`.
    async fn checkout_command(
        &self,
        run: RunControl<'_>,
        diagnostics_base: &Path,
        checkout: &VerificationCheckout,
        spec: ProcessSpec,
        mask: Option<&Secret>,
        devices: Option<(&str, &[PathBuf])>,
    ) -> Result<output::CommandOutput, GateError> {
        if checkout.sandbox_plan().is_some() {
            self.check_wrapper().await?;
        }
        let mut spec = match devices {
            Some((check_name, paths)) => {
                checkout
                    .process_spec_with_devices(spec, &self.parts.agent_binary_dir, check_name, paths)
                    .await?
            }
            None => checkout.process_spec(spec, &self.parts.agent_binary_dir)?,
        };
        // The wait mark lives in the checkout's temporary directory, which the sandbox leaves writable.
        if let Some(watch) = run.lock_watch {
            let mark_name = EnvName::from_str(TEST_LOCK_MARK_VARIABLE).map_err(|source| GateError::EnvName {
                name: TEST_LOCK_MARK_VARIABLE,
                source,
            })?;
            spec.env.insert(mark_name, watch.mark.display().to_string());
            if let Some(value) = watch.priority.lock_value() {
                let priority_name =
                    EnvName::from_str(TEST_LOCK_PRIORITY_VARIABLE).map_err(|source| GateError::EnvName {
                        name: TEST_LOCK_PRIORITY_VARIABLE,
                        source,
                    })?;
                spec.env.insert(priority_name, value.to_owned());
            }
        }
        let diagnostics = diagnostics_base.with_extension("sandbox");
        if checkout.sandbox_plan().is_some() {
            tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&diagnostics)
                .await
                .map_err(|source| GateError::Log {
                    path: diagnostics.clone(),
                    source,
                })?;
            let name = EnvName::from_str(VERIFY_DIAGNOSTICS).map_err(|source| GateError::EnvName {
                name: VERIFY_DIAGNOSTICS,
                source,
            })?;
            let path = absolute(&diagnostics)?;
            spec.env.insert(name, path.as_path().display().to_string());
        }
        let result = if mask.is_some() || self.verify.census() == agent_core::config::Census::Nextest {
            self.capture_command_masked(run, spec, mask).await?
        } else {
            output::CommandOutput {
                outcome: self.run_command(run, spec, None, CancellationToken::new()).await?,
                stdout: Vec::new(),
                stderr: Vec::new(),
            }
        };
        if let Some(plan) = checkout.sandbox_plan() {
            let transcript = read_text_file(&diagnostics, VERIFICATION_METADATA_BYTES)
                .await
                .map_err(|source| GateError::Wrapper {
                    path: diagnostics.clone(),
                    source: Some(source),
                })?;
            if transcript.as_ref().map(|file| file.text.as_str()) != Some(format!("{}\n", plan.status_line()).as_str())
            {
                return Err(GateError::Wrapper {
                    path: diagnostics,
                    source: None,
                });
            }
        }
        Ok(result)
    }

    /// The gate `job` is answered with without running, and the other task whose gate it was (`None` when it is
    /// `job`'s own). The worktree must be clean at the commit that gate gated, and the command and the
    /// `before_pr_published` checks the same. `job`'s own last gate is used when it passed or failed there
    /// [`FAILED_RUNS_PER_COMMIT`] times in a row; otherwise the last gate of another task of the same team is used only
    /// when it passed: the same commit, command and checks give the same result in its verification checkout, while a
    /// failure of another task is that task's to settle. Separate teams and solo agents each gate for themselves.
    fn reusable(&self, job: &GateJob, before: &Inspected, answered_at: Option<Timestamp>) -> Option<Reused> {
        if before.tree != GateTree::Clean {
            return None;
        }
        let same =
            |last: &LastGate| last.head == before.head && last.command == job.command && last.checks == job.checks;
        if let Some(last) = self.last.get(&job.task).filter(|last| same(last)) {
            let settled = last.record.result.outcome == GateOutcome::Passed || last.failures >= FAILED_RUNS_PER_COMMIT;
            let allowed = answer_allows_reuse(last.record.result.outcome, answered_at, last.record.result.finished_at);
            if settled && allowed {
                return Some(Reused {
                    record: last.record.clone(),
                    failures: last.failures,
                    from: None,
                });
            }
        }
        self.last
            .iter()
            .filter(|(task, last)| {
                **task != job.task
                    && last.team == job.team
                    && same(last)
                    && last.record.result.outcome == GateOutcome::Passed
            })
            .max_by_key(|(_, last)| last.record.result.finished_at)
            .map(|(task, last)| Reused {
                record: last.record.clone(),
                failures: 0,
                from: Some(task.clone()),
            })
    }

    /// Keeps `record`, the pass of another task on the commit `job` gates, as `job`'s task's last gate: its next gate on
    /// the commit is answered by it even when the other task has moved on.
    fn adopt_pass(&mut self, job: &GateJob, record: &GateRecord) {
        self.last.insert(
            job.task.clone(),
            LastGate {
                team: job.team.clone(),
                head: record.result.head.clone(),
                command: job.command.clone(),
                checks: job.checks.clone(),
                record: record.clone(),
                failures: 0,
            },
        );
    }

    /// Keeps `record` of a gate of `job` that ran, when it gated its commit: a gate that did not (the tree was not
    /// clean, or the busy test lock refused its command with [`LOCK_BUSY_EXIT`]) tells nothing about the commit, and
    /// the gate before it is kept.
    fn remember(&mut self, job: &GateJob, record: &GateRecord, answered_at: Option<Timestamp>) {
        if record.tree != GateTree::Clean || refused_by_busy_lock(record) {
            return;
        }
        let failures = match record.result.outcome {
            GateOutcome::Passed => 0,
            // A failure after an answer of the human counts from 1: the failures before it are not reused any more.
            GateOutcome::Failed { .. } | GateOutcome::TimedOut | GateOutcome::TestCensusMismatch { .. } => {
                match self.last.get(&job.task) {
                    Some(last)
                        if last.head == record.result.head
                            && last.command == job.command
                            && last.checks == job.checks
                            && answer_allows_reuse(
                                last.record.result.outcome,
                                answered_at,
                                last.record.result.finished_at,
                            ) =>
                    {
                        last.failures.saturating_add(1)
                    }
                    Some(_) | None => 1,
                }
            }
        };
        self.last.insert(
            job.task.clone(),
            LastGate {
                team: job.team.clone(),
                head: record.result.head.clone(),
                command: job.command.clone(),
                checks: job.checks.clone(),
                record: record.clone(),
                failures,
            },
        );
    }

    /// Answers `job` with `record` of the gate that ran, without running it: the answer gets a log of its own with the
    /// output of that gate and, as its last line, why it was not run again and what to do. The answer is saved as the
    /// task's record and told to the subscribers, as a gate that ran would be; the history keeps the gate that ran.
    /// A pass of another task is kept as this task's last gate too.
    async fn reuse(&mut self, job: &GateJob, reused: Reused) -> Result<GateRecord, GateError> {
        let Reused {
            mut record,
            failures,
            from,
        } = reused;
        if from.is_some() {
            self.adopt_pass(job, &record);
        }
        let from = from.as_ref();
        let (log, log_text) = self.open_log(&job.task).await?;
        let head = record.result.head.as_str().to_owned();
        let note = if let Some(from) = from {
            format!(
                "gate: not run again: it passed on commit {head} at {} with the same command in the gate of task {from}, and the tree has not changed since; the output above is that gate's. A new commit is gated again.",
                record.result.finished_at
            )
        } else if failures == 0 {
            format!(
                "gate: not run again: it passed on commit {head} at {} with the same command, and the tree has not changed since; the output above is that gate's. A new commit is gated again.",
                record.result.finished_at
            )
        } else {
            format!(
                "gate: not run again: it failed {failures} times in a row on commit {head} with the same command, and the tree has not changed since; the output above is the last one's. Fix the cause and commit, or, when the failure is not caused by your change (a flaky test, a broken tool), say so in your questions file; once the human answers, the next gate runs."
            )
        };
        let earlier = record.result.log.as_path();
        let metadata_path = earlier.with_extension("verification.json");
        if let Some(metadata) = read_text_file(&metadata_path, VERIFICATION_METADATA_BYTES)
            .await
            .map_err(|source| GateError::ReadMetadata {
                path: metadata_path,
                source,
            })?
        {
            replace_text_file(&log.with_extension("verification.json"), &metadata.text, 0o600).await?;
        }
        let mut text = match tokio::fs::read(earlier).await {
            Ok(text) => text,
            // The note matters more than the output: it is told without it, and the reader is told why.
            Err(error) => format!(
                "gate: the output of that gate cannot be read from {}: {error}\n",
                earlier.display()
            )
            .into_bytes(),
        };
        if !text.is_empty() && !text.ends_with(b"\n") {
            text.push(b'\n');
        }
        text.extend_from_slice(note.as_bytes());
        text.push(b'\n');
        tokio::fs::write(&log, text).await.map_err(|source| GateError::Log {
            path: log.clone(),
            source,
        })?;
        record.result.log = log_text;
        self.parts
            .store
            .save_gate_record(&job.task, &record)
            .await
            .map_err(|source| GateError::Record {
                task: job.task.clone(),
                source,
            })?;
        self.parts
            .store
            .save_gate_record_copy(&job.task, &record)
            .await
            .map_err(|source| GateError::Record {
                task: job.task.clone(),
                source,
            })?;
        // The gates that ran are in the history; this is the one place a gate answered without running is told.
        tracing::info!(
            event = LogEvent::ChecksDecided.as_str(),
            outcome = "gate_reused",
            task = %job.task,
            from_task = from.map_or("", TaskId::as_str),
            head = head.as_str(),
            gate = outcome_name(record.result.outcome),
            failures,
            "a gate was answered with the gate that ran on the same commit, without running"
        );
        self.announce(job, &record);
        Ok(record)
    }

    /// Makes the file for the output of the next gate of `task`: the first number nobody used.
    async fn open_log(&mut self, task: &TaskId) -> Result<(PathBuf, AbsolutePath), GateError> {
        let home = self.parts.store.home().clone();
        let (path, absolute, _number) = claim_log(&home, &mut self.next_log, task, |task, number| {
            home.gate_log(task, number)
        })
        .await?;
        Ok((path, absolute))
    }

    /// Makes the file for the output of the next stage check of `task`: the first number nobody used.
    async fn open_stage_log(&mut self, task: &TaskId) -> Result<(PathBuf, AbsolutePath, NonZeroU32), GateError> {
        let home = self.parts.store.home().clone();
        claim_log(&home, &mut self.next_stage_log, task, |task, number| {
            home.stage_log(task, number)
        })
        .await
    }

    /// The process of `job`, its output going to `log`.
    fn spec(&self, job: &GateJob, log: &Path) -> Result<ProcessSpec, GateError> {
        self.command_spec(job.command.program(), job.command.args().as_slice(), &job.worktree, log)
    }

    /// The process of `program` with `args` in `worktree`, writing its output to `log`, with the gate's environment.
    fn command_spec(
        &self,
        program: &Program,
        args: &[String],
        worktree: &AbsolutePath,
        log: &Path,
    ) -> Result<ProcessSpec, GateError> {
        let directories =
            agent_runtime::run::agent_path_directories(self.parts.agent_binary_dir.as_path(), &self.parts.agent_path);
        let path = std::env::join_paths(directories)
            .map_err(|source| GateError::AgentPath { source })?
            .into_string()
            .map_err(|path| GateError::Path {
                path: path.into(),
                source: None,
            })?;
        let name = EnvName::from_str(PATH_VARIABLE).map_err(|source| GateError::EnvName {
            name: PATH_VARIABLE,
            source,
        })?;
        let incremental = EnvName::from_str("CARGO_INCREMENTAL").map_err(|source| GateError::EnvName {
            name: "CARGO_INCREMENTAL",
            source,
        })?;
        let value = if self.build.incremental { "1" } else { "0" };
        let wait = EnvName::from_str(TEST_LOCK_WAIT_VARIABLE).map_err(|source| GateError::EnvName {
            name: TEST_LOCK_WAIT_VARIABLE,
            source,
        })?;
        Ok(ProcessSpec {
            remove: Vec::new(),
            program: program.clone(),
            args: args.to_vec(),
            env: BTreeMap::from([(name, path), (incremental, value.to_owned()), (wait, "1".to_owned())]),
            working_dir: worktree.clone(),
            // One file for both streams, as `> log 2>&1` makes it: both are opened for appending.
            stdout_file: log.to_path_buf(),
            stderr_file: log.to_path_buf(),
        })
    }

    /// The wait for the command of `run` to end, checked every [`TIMEOUT_TICK`]: the time the command spends waiting
    /// for the machine test lock does not count towards `run.timeout`, and a wait in one stretch longer than the lock
    /// wait limit ends it as [`Ended::LockWaitExpired`].
    async fn timeout_watch<'a>(&self, run: RunControl<'a>, started: std::time::Instant) -> Ended<'a> {
        let mut tracker = TimeoutTracker::new(started, run.timeout, self.parts.lock_wait_limit);
        loop {
            tokio::time::sleep(TIMEOUT_TICK).await;
            let mark = match run.lock_watch {
                Some(watch) => read_wait_mark(watch.mark).await,
                None => WaitMark::Inactive,
            };
            let now = std::time::Instant::now();
            let now_wall = std::time::SystemTime::now();
            if let Some(expired) = tracker.advance(now, now_wall, mark) {
                return match expired {
                    Expired::Timeout => Ended::TimedOut,
                    Expired::LockWait { waited } => match run.lock_watch {
                        Some(watch) => Ended::LockWaitExpired {
                            task: watch.task,
                            waited,
                        },
                        None => Ended::TimedOut,
                    },
                };
            }
        }
    }

    /// Runs the command of `job` to its end, its timeout or its cancellation.
    async fn run_command(
        &self,
        run: RunControl<'_>,
        spec: ProcessSpec,
        output: Option<(std::process::Stdio, std::process::Stdio)>,
        halt: CancellationToken,
    ) -> Result<GateOutcome, GateError> {
        let started = std::time::Instant::now();
        let command_args: String = std::iter::once(spec.program.as_path().display().to_string())
            .chain(spec.args.iter().cloned())
            .collect::<Vec<_>>()
            .join(" ");
        let mut process = match output {
            Some((stdout, stderr)) => self.supervisor.spawn_with_output(&spec, stdout, stderr).await,
            None => self.supervisor.spawn(&spec).await,
        }
        .map_err(|source| GateError::Start { source })?;
        let ended = tokio::select! {
            exit = process.wait() => Ended::Exited(exit),
            expired = self.timeout_watch(run, started) => expired,
            () = run.cancel.cancelled() => Ended::Cancelled,
            () = halt.cancelled() => Ended::Cancelled,
        };
        let duration = started.elapsed();
        let supervise = |source| GateError::Supervise { source };
        let grace = self.parts.stop_grace;
        match ended {
            Ended::Exited(exit) => {
                let exit = exit.map_err(supervise)?;
                // What the command started may outlive it; the gate is over, so the rest of its group goes too.
                process.stop(grace).await.map_err(supervise)?;
                let code = match exit {
                    ExitReport::Exited { code } => Some(code),
                    ExitReport::Signaled { .. } => None,
                };
                log_outside_call("gate", &command_args, duration, code, "exited");
                Ok(outcome_of(exit))
            }
            Ended::TimedOut => {
                process.stop(grace).await.map_err(supervise)?;
                log_outside_call("gate", &command_args, duration, None, "timed_out");
                Ok(GateOutcome::TimedOut)
            }
            Ended::LockWaitExpired { task, waited } => {
                process.stop(grace).await.map_err(supervise)?;
                log_outside_call("gate", &command_args, duration, None, "timed_out");
                // Milliseconds only overflow u64 after ~584 million years; saturating to u64::MAX is intentional for
                // the diagnostic log field.
                let waited_ms = u64::try_from(waited.as_millis()).unwrap_or(u64::MAX);
                tracing::warn!(
                    event = LogEvent::GateLockWaitExpired.as_str(),
                    task = task.as_str(),
                    waited_ms,
                    "a gate waited too long for the machine test lock"
                );
                // The lock refused the gate as surely as if the command had exited with the busy code: it ran no check.
                Ok(GateOutcome::Failed {
                    exit_code: LOCK_BUSY_CODE,
                })
            }
            Ended::Cancelled => {
                process.stop(grace).await.map_err(supervise)?;
                log_outside_call("gate", &command_args, duration, None, "cancelled");
                Err(GateError::Cancelled)
            }
        }
    }

    /// Hands the history the gate that ran. The rounds are left to the ledger, which knows the task's runs: this service
    /// holds no state of rounds.
    fn record(&self, job: &GateJob, started_at: Timestamp, record: &GateRecord) {
        self.history.record(Record::Event(Box::new(EventRecord {
            at: record.result.finished_at,
            team: job.team.clone(),
            rounds: Vec::new(),
            event: HistoryEvent::Gate {
                task: job.task.clone(),
                started_at,
                record: record.clone(),
            },
        })));
    }

    /// Counts a gate capture failure at `at`, or without a note when `started_at` itself failed.
    fn record_capture_loss_or_clock(&self, job: &GateJob, at: Option<Timestamp>, error: &impl std::error::Error) {
        if let Some(at) = at {
            self.record_capture_loss(job, at, error);
        } else {
            self.history.capture_failed(CaptureKind::Gate, error);
        }
    }

    /// Counts a gate whose worktree state could not be captured, and notes the loss for its round when the history is writing.
    fn record_capture_loss(&self, job: &GateJob, at: Timestamp, error: &impl std::error::Error) {
        self.history.capture_failed(CaptureKind::Gate, error);
        if self.history.is_writing() {
            self.history.record(Record::Event(Box::new(EventRecord {
                at,
                team: job.team.clone(),
                rounds: Vec::new(),
                event: HistoryEvent::Lost {
                    task: Some(job.task.clone()),
                    what: LostKind::Event(agent_core::history::EventKind::Gate),
                    cause: LostCause::CaptureGate,
                    detail: error_chain(error),
                },
            })));
        }
    }

    /// Tells subscribers that the gate ended; its record is already in history.
    fn announce(&self, job: &GateJob, record: &GateRecord) {
        tracing::info!(
            event = LogEvent::GateFinished.as_str(),
            task = %job.task,
            team = %job.team,
            head = record.result.head.as_str(),
            outcome = outcome_name(record.result.outcome),
            log = %record.result.log.as_path().display(),
            "a gate ended"
        );
        let at = record.result.finished_at;
        let finished = EventKind::GateFinished {
            team: job.team.clone(),
            task: job.task.clone(),
            outcome: record.result.outcome,
        };
        if self.parts.events.send(Event::new(at, finished)).is_err() {
            // `send` fails when nobody is subscribed: the event is for nobody.
            tracing::trace!("an event had no subscriber");
        }
    }
}

/// Logs that the recorded gate of `job` started at `head`.
fn announce_gate_started(job: &GateJob, head: &CommitId) {
    tracing::info!(
        event = LogEvent::GateStarted.as_str(),
        task = %job.task,
        head = head.as_str(),
        "a gate started"
    );
}

/// Answers `job`'s client that its plan does not parse: drops the job's hold, logs the refusal at warn and sends the
/// failure. Both the queue, when a requested gate arrives with a broken plan, and `serve`, when a plan changes while
/// the gate waits, refuse through here.
fn refuse_unreadable_plan(job: GateJob, error: agent_core::plan::PlanError) {
    let GateJob {
        task,
        team,
        reply,
        hold,
        ..
    } = job;
    // The run's silence is counted from here on: whatever the client does with the answer is the run's own.
    drop(hold);
    let span = tracing::error_span!("gate", team = %team, task = %task);
    let _entered = span.enter();
    tracing::warn!(
        event = LogEvent::GatePlanUnreadable.as_str(),
        task = %task,
        error = %error,
        "a gate was refused because its plan does not parse"
    );
    let failure = GateError::PlanUnreadable { error }.failure();
    if reply.send(Err(failure)).is_err() {
        // The client went away while it waited: nobody is left to tell.
        tracing::debug!(
            event = LogEvent::PeerGone.as_str(),
            task = %task,
            "the client of a gate went away before its answer"
        );
    }
}

/// Why the note about refused file access could not be added to a gate log.
#[derive(Debug, thiserror::Error)]
enum RefusalNoteError {
    /// The names of the steps are not a value the text can take.
    #[error("cannot name the steps in the note")]
    Variables(#[source] agent_core::prompt::VariablesError),
    /// The text of the note does not render.
    #[error("cannot render the note")]
    Render(#[source] agent_runtime::harness_prompts::RenderTextError),
    /// The gate log cannot be appended to.
    #[error("cannot append the note to the gate log")]
    Write(#[source] io::Error),
}

/// The note for a gate whose `steps` show refused file access, rendered from `texts`.
fn refusal_note(texts: &HarnessPrompts, steps: &[String]) -> Result<String, RefusalNoteError> {
    let values = agent_core::prompt::Variables::new()
        .with("steps", steps.join(", "))
        .map_err(RefusalNoteError::Variables)?;
    texts
        .render(agent_core::prompt::HarnessPrompt::GateSandboxRefusals, &values)
        .map_err(RefusalNoteError::Render)
}

/// Appends `note` to the log at `log`, refusing to follow a symlink.
pub(super) async fn append_note(log: &Path, note: &str) -> io::Result<()> {
    let flags = observation_log_flags()?;
    let mut options = tokio::fs::OpenOptions::new();
    options.append(true).custom_flags(flags);
    let mut file = options.open(log).await?;
    file.write_all(note.as_bytes()).await?;
    file.flush().await
}

/// Appends one note line to an already-claimed regular stage log without following symlinks.
async fn append_stage_note(log: &Path, line: &str) -> Result<(), GateError> {
    use rustix::fs::OFlags;
    use tokio::io::AsyncWriteExt as _;
    let mut opts = tokio::fs::OpenOptions::new();
    opts.append(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits().cast_signed());
    let write = async {
        let mut f = opts.open(log).await?;
        if !f.metadata().await?.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
        }
        f.write_all(line.as_bytes()).await?;
        f.flush().await
    };
    write.await.map_err(|source| GateError::Log {
        path: log.to_path_buf(),
        source,
    })
}

/// What git says about the worktree at one moment: the commit it has out, and whether the tree is clean.
struct Inspected {
    /// The commit the worktree has out.
    head: CommitId,
    /// Whether the tree holds exactly that commit.
    tree: GateTree,
}

impl Inspected {
    /// Whether a gate that began at `self` and ended at `after` gated its commit: the tree was clean at both ends and
    /// `HEAD` did not move.
    fn merged_with(&self, after: &Self) -> GateTree {
        if self.tree == GateTree::Clean && after.tree == GateTree::Clean && self.head == after.head {
            GateTree::Clean
        } else {
            GateTree::NotClean
        }
    }
}

/// Commit identity for read-only gate worktree inspections.
fn lookup_identity() -> CommitIdentity {
    CommitIdentity::new(LOOKUP_NAME.to_owned(), LOOKUP_EMAIL.to_owned(), None)
}

/// What git says about the worktree: the commit it has out, and whether the tree is clean.
///
/// A merge that waits to be committed makes the tree not clean even when it changed nothing: what the gate sees is not
/// what the commit holds.
async fn inspect(git: &Git) -> Result<Inspected, GitError> {
    let head = git.rev_parse(&Revision::Head).await?;
    let changes = git.tree_state().await?;
    let merge = git.merge_state().await?;
    let tree = match (changes, merge) {
        (TreeState::Clean, MergeState::NotMerging) => GateTree::Clean,
        (TreeState::Clean, MergeState::InProgress) | (TreeState::Dirty(_), _) => GateTree::NotClean,
    };
    Ok(Inspected { head, tree })
}

/// Validates a daemon-resolved filesystem path without losing its encoding.
fn absolute(path: &Path) -> Result<AbsolutePath, GateError> {
    let text = path.to_str().ok_or_else(|| GateError::Path {
        path: path.to_owned(),
        source: None,
    })?;
    AbsolutePath::from_str(text).map_err(|source| GateError::Path {
        path: path.to_owned(),
        source: Some(source),
    })
}

/// Runs gates and census requests until shutdown or the gate queue closes,
/// using an explicit shared [`agent_runtime::git::task::TaskGit`] factory.
///
/// Up to `[verify] gates_at_once` gates of different tasks run at once, started by priority, and in the order they
/// were asked within one priority; two gates of one task never run at once. Their tests still take the machine's test lock one at a time.
///
/// Stopped gate jobs keep their queue position and return `conflict` without running.
/// Active census requests are cancelled and cleaned up before shutdown returns.
#[cfg(test)]
#[expect(
    clippy::too_many_arguments,
    reason = "the test wrapper hands over each part it owns; a struct of them would only be unpacked here"
)]
pub(super) async fn run_bound(
    jobs: mpsc::Receiver<GateJob>,
    census: mpsc::Receiver<census::CensusJob>,
    parts: GateParts,
    history: History,
    configuration: impl Into<GateConfiguration>,
    task_git: agent_runtime::git::task::TaskGit,
    texts: Option<Arc<HarnessPrompts>>,
    shutdown: CancellationToken,
) {
    // The senders are dropped at once: the merge and stage lanes are closed from the start, so only `jobs` feeds
    // the service.
    let (_, merge) = mpsc::channel(QUEUE);
    let (_, stage_jobs) = mpsc::channel(QUEUE);
    run_lanes(
        GateLanes { jobs, merge },
        census,
        parts,
        ServiceSupport {
            history,
            task_git,
            texts,
            stage_jobs,
        },
        configuration,
        shutdown,
    )
    .await;
}

/// Runs the service: the jobs of both lanes, in the order of their priority ([`GatePriority`]) and the order they were
/// asked in, and the census requests. It ends when the `jobs` lane closes and no gate is left to start or in flight, or
/// on shutdown; a closed merge lane is not the end.
#[cfg(test)]
pub(super) async fn run_lanes(
    lanes: GateLanes,
    census: mpsc::Receiver<census::CensusJob>,
    parts: GateParts,
    support: ServiceSupport,
    configuration: impl Into<GateConfiguration>,
    shutdown: CancellationToken,
) {
    let resources = Arc::new(super::resources::Board::default());
    run_lanes_with_resources(lanes, census, parts, support, configuration, resources, shutdown).await;
}

/// The daemon state a gate service shares with the rest of the daemon.
pub(super) struct GateEnvironment {
    /// Shared `[resources.NAME]` lock board used by stage checks declaring `needs`.
    pub(super) resources: Arc<super::resources::Board>,
    /// The home's settings for stage-check tokens; `None` runs the service without stage tokens.
    pub(super) settings: Option<Arc<Settings>>,
}

/// Runs the service with the daemon's shared resource board.
#[cfg(test)]
pub(super) async fn run_lanes_with_resources(
    lanes: GateLanes,
    census: mpsc::Receiver<census::CensusJob>,
    parts: GateParts,
    support: ServiceSupport,
    configuration: impl Into<GateConfiguration>,
    resources: Arc<super::resources::Board>,
    shutdown: CancellationToken,
) {
    run_lanes_with_environment(
        lanes,
        census,
        parts,
        support,
        configuration,
        GateEnvironment {
            resources,
            settings: None,
        },
        shutdown,
    )
    .await;
}

/// Runs the service with the daemon's shared resource board and the home's `settings`, for stage-check tokens; `None`
/// runs it without stage tokens.
pub(super) async fn run_lanes_with_environment(
    lanes: GateLanes,
    census: mpsc::Receiver<census::CensusJob>,
    parts: GateParts,
    support: ServiceSupport,
    configuration: impl Into<GateConfiguration>,
    environment: GateEnvironment,
    shutdown: CancellationToken,
) {
    let GateEnvironment { resources, settings } = environment;
    let ServiceSupport {
        history,
        task_git,
        texts,
        mut stage_jobs,
    } = support;
    let GateLanes {
        jobs: mut queued,
        merge: mut own,
    } = lanes;
    let mut census = census;
    let configuration = configuration.into();
    let mut service = Service::new(parts)
        .with_history(history)
        .with_build(configuration.build)
        .with_verification(configuration.verify, probe_kernel())
        .with_task_git(task_git);
    service.resources = resources;
    if let Some(texts) = texts {
        service = service.with_texts(texts);
    }
    if let Some(settings) = settings {
        service = service.with_settings(settings);
    }
    let mut running = Running::new(service.verify.gates_at_once());
    let mut jobs_open = true;
    let mut merge_open = true;
    let mut stage_open = true;
    let mut census_open = true;
    loop {
        running
            .take_ready(
                &mut queued,
                &mut own,
                &mut stage_jobs,
                &mut jobs_open,
                &mut merge_open,
                &mut stage_open,
            )
            .await;
        running.start_ready(&service);
        if !jobs_open && !stage_open && running.idle() {
            break;
        }
        tokio::select! {
            () = shutdown.cancelled() => break,
            job = queued.recv(), if jobs_open && running.waiting() < QUEUE => match job {
                Some(job) => match try_read_plan(&job.worktree).await {
                    Ok(_) | Err(PlanFileError::Read(_)) => running.push(job),
                    Err(PlanFileError::Parse { source, .. }) => refuse_unreadable_plan(job, source),
                },
                None => jobs_open = false,
            },
            job = own.recv(), if merge_open => match job {
                Some(job) => running.push_own(job),
                None => merge_open = false,
            },
            job = stage_jobs.recv(), if stage_open => match job {
                Some(job) => running.push_stage(job),
                None => stage_open = false,
            },
            Some(ended) = running.jobs.join_next_with_id(), if !running.jobs.is_empty() => {
                running.finish(&mut service, ended);
            },
            request = census.recv(), if census_open => match request {
                Some(request) => {
                    let cancel = request.cancel.clone();
                    let serving = service.serve_census(request);
                    tokio::pin!(serving);
                    tokio::select! {
                        () = &mut serving => {},
                        () = shutdown.cancelled() => {
                            cancel.cancel();
                            serving.await;
                        },
                    }
                },
                None => census_open = false,
            },
        }
    }
    // Every job in flight holds a child of the shutdown token: it stops, records its answer and comes back here.
    while let Some(ended) = running.jobs.join_next_with_id().await {
        running.finish(&mut service, ended);
    }
}

/// Runs the service with `lanes` and no census requests, with the default policy, for the tests of the lanes.
#[cfg(test)]
pub(super) async fn run_with_lanes(lanes: GateLanes, parts: GateParts, shutdown: CancellationToken) {
    run_with_lanes_under(lanes, parts, Build::default(), shutdown).await;
}

/// [`run_with_lanes`] under the policy `configuration` gives: a test whose gates write outside their checkout passes a
/// verification policy without the sandbox.
#[cfg(test)]
pub(super) async fn run_with_lanes_under(
    lanes: GateLanes,
    parts: GateParts,
    configuration: impl Into<GateConfiguration>,
    shutdown: CancellationToken,
) {
    let task_git = agent_runtime::git::task::TaskGit::new(parts.store.home().clone());
    let (_, census) = mpsc::channel(QUEUE);
    let (_, stage_jobs) = mpsc::channel(QUEUE);
    run_lanes(
        lanes,
        census,
        parts,
        ServiceSupport {
            history: History::disabled(),
            task_git,
            texts: None,
            stage_jobs,
        },
        configuration,
        shutdown,
    )
    .await;
}

/// A job waiting on the service: a gate or a stage job.
enum PendingJob {
    /// A gate job.
    Gate(GateJob),
    /// A stage job.
    Stage(StageJob),
}

impl PendingJob {
    /// The task whose files the job uses.
    fn task(&self) -> &TaskId {
        match self {
            Self::Gate(job) => &job.task,
            Self::Stage(job) => &job.task,
        }
    }
}

/// The gate jobs that run beside each other: at most `limit` at once, never two of one task, and each one starts
/// after the jobs ranked and asked before it.
struct Running {
    /// The jobs in flight. Each one gives back its task and the clone of the service it ran on.
    jobs: JoinSet<(TaskId, Service)>,
    /// The task of each job in flight, by its task id: a job that panicked still says whose it was.
    tasks: HashMap<tokio::task::Id, TaskId>,
    /// The jobs that have not started, by priority and then by the order they were asked in. The first entry is the
    /// head: a later job never starts before it, so the order holds.
    pending: BTreeMap<(GatePriority, u64), PendingJob>,
    /// How many jobs were ever put in `pending`: the order key of the next one. A `u64` cannot run out in practice;
    /// `saturating_add` keeps it from wrapping if it ever does.
    arrivals: u64,
    /// How many jobs may be in flight at once, from `[verify] gates_at_once`.
    limit: usize,
}

impl Running {
    /// No job in flight and none waiting, at most `limit` at once.
    fn new(limit: usize) -> Self {
        Self {
            jobs: JoinSet::new(),
            tasks: HashMap::new(),
            pending: BTreeMap::new(),
            arrivals: 0,
            limit,
        }
    }

    /// Whether no job is in flight and none waits to start.
    fn idle(&self) -> bool {
        self.jobs.is_empty() && self.pending.is_empty()
    }

    /// How many jobs wait to start.
    fn waiting(&self) -> usize {
        self.pending.len()
    }

    /// Puts `job` behind the jobs waiting in its priority: a gate of a member, reviewer or investigator by its role.
    fn push(&mut self, job: GateJob) {
        let priority = GatePriority::of_role(job.role);
        self.insert(priority, job);
    }

    /// Puts the harness's own gate `job` first of the jobs waiting.
    fn push_own(&mut self, job: GateJob) {
        self.insert(GatePriority::Merge, job);
    }

    /// Puts the stage `job` on the harness's own priority.
    fn push_stage(&mut self, job: StageJob) {
        self.insert_pending(GatePriority::Merge, PendingJob::Stage(job));
    }

    /// Puts the gate `job` in `pending` under `priority`, after the jobs of that priority already waiting.
    fn insert(&mut self, priority: GatePriority, job: GateJob) {
        self.insert_pending(priority, PendingJob::Gate(job));
    }

    /// Puts `job` in `pending` under `priority`, after the jobs of that priority already waiting.
    fn insert_pending(&mut self, priority: GatePriority, job: PendingJob) {
        self.arrivals = self.arrivals.saturating_add(1);
        self.pending.insert((priority, self.arrivals), job);
    }

    /// Moves every job that is ready on either lane into `pending`, without waiting, and starts none: the caller starts
    /// the head jobs afterwards, so that a merge gate ready in the same wake-up as a member gate is ranked before it.
    /// Both lanes are read in each round until neither has a ready job. A lane that is closed is marked so, and not
    /// read again.
    async fn take_ready(
        &mut self,
        queued: &mut mpsc::Receiver<GateJob>,
        own: &mut mpsc::Receiver<GateJob>,
        stage: &mut mpsc::Receiver<StageJob>,
        jobs_open: &mut bool,
        merge_open: &mut bool,
        stage_open: &mut bool,
    ) {
        loop {
            let mut moved = false;
            if *jobs_open && self.waiting() < QUEUE {
                match queued.try_recv() {
                    Ok(job) => {
                        match try_read_plan(&job.worktree).await {
                            Ok(_) | Err(PlanFileError::Read(_)) => self.push(job),
                            Err(PlanFileError::Parse { source, .. }) => {
                                refuse_unreadable_plan(job, source);
                            }
                        }
                        moved = true;
                    }
                    Err(mpsc::error::TryRecvError::Empty) => {}
                    Err(mpsc::error::TryRecvError::Disconnected) => *jobs_open = false,
                }
            }
            if *merge_open {
                match own.try_recv() {
                    Ok(job) => {
                        self.push_own(job);
                        moved = true;
                    }
                    Err(mpsc::error::TryRecvError::Empty) => {}
                    Err(mpsc::error::TryRecvError::Disconnected) => *merge_open = false,
                }
            }
            if *stage_open {
                match stage.try_recv() {
                    Ok(job) => {
                        self.push_stage(job);
                        moved = true;
                    }
                    Err(mpsc::error::TryRecvError::Empty) => {}
                    Err(mpsc::error::TryRecvError::Disconnected) => *stage_open = false,
                }
            }
            if !moved {
                break;
            }
        }
    }

    /// Starts head jobs while there is room and the head's task has none in flight. The head is never overtaken: when it
    /// may not start, nothing starts.
    fn start_ready(&mut self, service: &Service) {
        while self.start_head(service) {}
    }

    /// Starts the head job on a clone of `service` when there is room and no job of its task is in flight. The head
    /// is not overtaken: when it may not start, nothing starts.
    fn start_head(&mut self, service: &Service) -> bool {
        let Some(entry) = self.pending.first_entry() else {
            return false;
        };
        let task = entry.get().task().clone();
        if self.jobs.len() >= self.limit || self.tasks.values().any(|running| *running == task) {
            return false;
        }
        let ((priority, _), job) = entry.remove_entry();
        let owner = task.clone();
        let mut copy = service.clone();
        copy.priority = Some(priority);
        let handle = self.jobs.spawn(
            async move {
                match job {
                    PendingJob::Gate(job) => copy.serve(job).await,
                    PendingJob::Stage(job) => copy.serve_stage(job).await,
                }
                (owner, copy)
            }
            .with_current_subscriber(),
        );
        self.tasks.insert(handle.id(), task);
        true
    }

    /// Takes back what an ended job did for its task. A job that panicked gave back nothing: it is logged, and its task
    /// keeps the entries it had.
    fn finish(&mut self, service: &mut Service, ended: Result<(tokio::task::Id, (TaskId, Service)), JoinError>) {
        match ended {
            Ok((id, (task, copy))) => {
                self.tasks.remove(&id);
                service.take_back(&task, copy);
            }
            Err(error) => {
                let task = self.tasks.remove(&error.id());
                tracing::error!(
                    event = LogEvent::GateCannotStart.as_str(),
                    task = task.map_or_else(|| "unknown".to_owned(), |task| task.to_string()),
                    error = %error,
                    "a gate job ended without an answer"
                );
            }
        }
    }
}

/// Runs gates and census requests as [`run_bound`] does, for callers that supply their own census channel.
#[cfg(test)]
pub(super) async fn run_configured_with_census(
    jobs: mpsc::Receiver<GateJob>,
    census: mpsc::Receiver<census::CensusJob>,
    parts: GateParts,
    history: History,
    configuration: impl Into<GateConfiguration>,
    shutdown: CancellationToken,
) {
    let task_git = agent_runtime::git::task::TaskGit::new(parts.store.home().clone());
    run_bound(jobs, census, parts, history, configuration, task_git, None, shutdown).await;
}

/// Runs the gate service without census requests for callers testing gate jobs alone.
#[cfg(test)]
pub(super) async fn run_configured(
    jobs: mpsc::Receiver<GateJob>,
    parts: GateParts,
    history: History,
    configuration: impl Into<GateConfiguration>,
    shutdown: CancellationToken,
) {
    // No census requests: the sender is dropped at once, so that branch of the loop is closed from the start.
    let (_, census) = mpsc::channel(QUEUE);
    run_configured_with_census(jobs, census, parts, history, configuration, shutdown).await;
}

/// Runs a service with the default build policy for callers that do not supply configuration.
#[cfg(test)]
pub(super) async fn run_recorded(
    jobs: mpsc::Receiver<GateJob>,
    parts: GateParts,
    history: History,
    shutdown: CancellationToken,
) {
    run_configured(jobs, parts, history, Build::default(), shutdown).await;
}

/// [`run_recorded`] with a history that records nothing: what the tests of the service run.
#[cfg(test)]
pub(super) async fn run(jobs: mpsc::Receiver<GateJob>, parts: GateParts, shutdown: CancellationToken) {
    run_recorded(jobs, parts, History::disabled(), shutdown).await;
}

#[cfg(test)]
mod tests;
