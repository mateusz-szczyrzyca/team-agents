//! Unit tests for [`super::apply_limit_hit_notice`].

use std::collections::BTreeMap;
use std::fs;
use std::num::NonZeroU32;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use agent_core::cgroup::RunLimitHit;
use agent_core::cgroup::RunLimits;
use agent_core::cli::{RunMode, SessionId};
use agent_core::config::{AbsolutePath, CliArgs};
use agent_core::ids::{RunId, TaskId};
use agent_core::kinds::CliKind;
use agent_core::state::{NewRun, State};
use agent_core::status::TaskStatus;
use agent_runtime::cgroup::{CgroupTree, SetupOutcome, setup_tree};
use agent_runtime::git::CommitIdentity;
use agent_runtime::process::Supervisor;
use agent_runtime::run::{EngineParts, FinishedRun, RunEngine, RunJob, RunTimings, RunVerdict};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing_subscriber::layer::SubscriberExt;

use super::apply_limit_hit_notice;
use super::fixture::{Daemon, LogEvents, pair_state};
use super::{MAX_RUNS, Owner};
use crate::daemon::control::Halt;
use crate::daemon::notice::Notice;
use crate::daemon::notifier::{self, Delivery};
use crate::fixtures::{at, run, task};

fn abs(path: &Path) -> AbsolutePath {
    AbsolutePath::from_str(path.to_str().expect("utf8")).expect("abs")
}

fn make_fake_cgroup_tree(base: &Path, limits: RunLimits) -> Arc<CgroupTree> {
    let pid = std::process::id();
    fs::create_dir_all(base.join("daemon")).expect("mkdir daemon");
    fs::create_dir_all(base.join("runs")).expect("mkdir runs");
    fs::write(base.join("cgroup.procs"), format!("{pid}\n")).expect("write procs");
    fs::write(base.join("cgroup.controllers"), "memory cpu pids\n").expect("write controllers");
    fs::write(base.join("cgroup.subtree_control"), "").expect("write subtree");
    fs::write(base.join("daemon/cgroup.procs"), "").expect("write daemon procs");
    fs::write(base.join("runs/cgroup.subtree_control"), "").expect("write runs subtree");
    match setup_tree(base, pid, limits) {
        SetupOutcome::Applied(tree) => Arc::new(tree),
        SetupOutcome::NotApplied(err) => panic!("expected Applied fake tree, got {err}"),
    }
}

fn install_fake_agent_wrapper(bin_dir: &Path, oom_kill: u64, pids_max: u64) {
    fs::create_dir_all(bin_dir).expect("mkdir bin");
    let script = format!(
        r#"#!/usr/bin/env bash
set -euo pipefail
cg=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--cgroup" ]; then
    cg="$arg"
    break
  fi
  prev="$arg"
done
if [ -n "$cg" ]; then
  printf 'populated 0\n' > "$cg/cgroup.events"
  printf 'low 0\nhigh 0\nmax 0\noom 0\noom_kill {oom_kill}\n' > "$cg/memory.events"
  printf 'max {pids_max}\n' > "$cg/pids.events"
fi
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--" ]; then
    shift
    break
  fi
  shift
done
exec "$@"
"#
    );
    let path = bin_dir.join("agent");
    fs::write(&path, script).expect("write fake agent");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod fake agent");
}

fn install_script_cli(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("#!/usr/bin/env bash\n{body}\n")).expect("write cli");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod cli");
    path
}

fn running_pair_state() -> State {
    let mut state = pair_state();
    state
        .begin_run(
            &task(1),
            NewRun {
                id: run(1),
                at: at(10),
                session: None,
                rounds: Vec::new(),
            },
        )
        .expect("begin run");
    state
        .find_task_mut(&task(1))
        .expect("task 1")
        .1
        .transition(TaskStatus::Running)
        .expect("running");
    state
}

async fn owner_with_fake_cgroup(
    state: &State,
    worktree: &Path,
    cg_base: &Path,
    bin_dir: &Path,
    cli_path: &Path,
    limits: RunLimits,
) -> (Daemon, Owner, mpsc::Receiver<Delivery>) {
    let daemon = Daemon::new(state, None);
    let config = format!(
        "[agents.claude-1]\ncli = \"claude\"\n[agents.claude-2]\ncli = \"claude\"\n\
         [investigators.inv-1]\ncli = \"claude\"\n[plan]\nbounces = 0\n\
         [tiers]\nnormal = [\"claude-1\", \"claude-2\"]\n\
         [binaries]\nclaude = \"{}\"\n\
         [replacement]\nmode = \"off\"\nnew_sessions = 0\n\
         [limits]\nrun_memory_max_mib = {}\nrun_tasks_max = {}\n\
         [verify]\nsandbox = false\n\
         [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n",
        cli_path.display(),
        limits.memory_max_mib,
        limits.tasks_max,
    );
    fs::write(daemon.config_file(), config).expect("write config");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let tree = make_fake_cgroup_tree(cg_base, limits);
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
        agent_binary_dir: abs(bin_dir),
    })
    .with_cgroup_tree(tree);
    let (tx, rx) = mpsc::channel(notifier::QUEUE);
    owner.parts.notices = tx;
    fs::create_dir_all(worktree).expect("mkdir worktree");
    (daemon, owner, rx)
}

async fn run_engine_job(owner: &Owner, task_id: TaskId, run_id: RunId, worktree: &Path) -> FinishedRun {
    let job = RunJob {
        sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
        task: task_id,
        run: run_id,
        cli: CliKind::Claude,
        model: None,
        extra_args: CliArgs::default(),
        mode: RunMode::New {
            session_id: SessionId::from_str("0c4e9a52-7a11-4d0b-8f3e-5b2c6d1e9a07").expect("sess"),
        },
        prompt: "hi".to_owned(),
        working_dir: abs(worktree),
        identity: CommitIdentity::new("Agent".to_owned(), "agent@example.com".to_owned(), None),
        mcp_servers: BTreeMap::new(),
        context: None,
        output: None,
    };
    match owner
        .parts
        .engine
        .run(job, &CancellationToken::new())
        .await
        .expect("engine run")
    {
        RunVerdict::Finished(finished) => *finished,
        other @ RunVerdict::Interrupted { .. } => panic!("expected RunVerdict::Finished, got {other:?}"),
    }
}

#[test]
fn apply_limit_hit_notice_replaces_failure_notices_and_adds_process_limit_notice_on_clean_exit() {
    let memory_hit = Some(RunLimitHit::Memory { limit_mib: 64 });
    let process_hit = Some(RunLimitHit::Processes { limit_tasks: 32 });

    // Signal failure with memory OOM replaces NoStatus with RunLimitHit.
    assert_eq!(
        apply_limit_hit_notice(Some(Notice::NoStatus { exit: None }), memory_hit),
        Some(Notice::RunLimitHit {
            reason: "the run went over its memory limit of 64 MiB".to_owned(),
        })
    );

    // Non-terminal retry (notice = None) with memory hit does not emit premature notice.
    assert_eq!(apply_limit_hit_notice(None, memory_hit), None);

    // Clean exit (notice = None) with pids limit hit still notifies about the process limit.
    assert_eq!(
        apply_limit_hit_notice(None, process_hit),
        Some(Notice::RunLimitHit {
            reason: "the run reached its limit of 32 processes".to_owned(),
        })
    );

    // STATUS: FAILED with pids limit hit keeps Notice::Failed and appends the limit-hit sentence.
    assert_eq!(
        apply_limit_hit_notice(
            Some(Notice::Failed {
                message: "fork failed".to_owned(),
            }),
            process_hit,
        ),
        Some(Notice::Failed {
            message: "fork failed\n\nthe run reached its limit of 32 processes".to_owned(),
        })
    );

    // Questions notice is never overwritten by a limit hit.
    let questions = Some(Notice::Questions {
        number: NonZeroU32::new(1).expect("nz"),
        file: PathBuf::from("questions-1.md"),
    });
    assert_eq!(apply_limit_hit_notice(questions.clone(), process_hit), questions);

    // No limit hit leaves any notice unchanged.
    assert_eq!(
        apply_limit_hit_notice(Some(Notice::NoStatus { exit: None }), None),
        Some(Notice::NoStatus { exit: None })
    );
}

#[test]
fn apply_limit_hit_notice_preserves_failed_no_tool_and_empty_failed_messages() {
    let process_hit = Some(RunLimitHit::Processes { limit_tasks: 32 });

    assert_eq!(
        apply_limit_hit_notice(
            Some(Notice::FailedNoTool {
                message: "no tool called".to_owned(),
            }),
            process_hit,
        ),
        Some(Notice::FailedNoTool {
            message: "no tool called\n\nthe run reached its limit of 32 processes".to_owned(),
        })
    );

    assert_eq!(
        apply_limit_hit_notice(Some(Notice::Failed { message: String::new() }), process_hit,),
        Some(Notice::Failed {
            message: "the run reached its limit of 32 processes".to_owned(),
        })
    );
}

#[tokio::test]
async fn owner_finish_records_memory_oom_in_logs_and_notice() {
    let dir = tempfile::tempdir().expect("tempdir");
    let worktree = dir.path().join("wt");
    let cg_base = dir.path().join("cg");
    let bin_dir = dir.path().join("bin");
    install_fake_agent_wrapper(&bin_dir, 1, 0);
    let cli = install_script_cli(dir.path(), "oom-cli.sh", "kill -9 $$");

    let limits = RunLimits {
        memory_max_mib: 64,
        cpu_percent: 0,
        tasks_max: 0,
    };
    let state = running_pair_state();
    let (_daemon, mut owner, mut deliveries) =
        owner_with_fake_cgroup(&state, &worktree, &cg_base, &bin_dir, &cli, limits).await;

    let finished = run_engine_job(&owner, task(1), run(1), &worktree).await;
    let events = LogEvents::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.finished(&task(1), finished).await.expect("owner finished");

    let ended = events.named("run_ended");
    assert!(
        ended
            .iter()
            .any(|row| row.get("limit_hit").map(String::as_str)
                == Some("the run went over its memory limit of 64 MiB")),
        "run_ended must record limit_hit; got {ended:?}"
    );
    let no_status = events.named("run_ended_without_status");
    assert!(
        no_status
            .iter()
            .any(|row| row.get("reason").map(String::as_str) == Some("the run went over its memory limit of 64 MiB")),
        "run_ended_without_status must record reason; got {no_status:?}"
    );
    let delivered = deliveries.try_recv().expect("memory limit notice");
    assert!(
        delivered
            .notification
            .body()
            .contains("the run went over its memory limit of 64 MiB"),
        "notice body must mention memory limit; got {:?}",
        delivered.notification.body()
    );
}

#[tokio::test]
async fn owner_finish_records_clean_exit_pids_limit_in_logs_and_notice() {
    let dir = tempfile::tempdir().expect("tempdir");
    let worktree = dir.path().join("wt");
    let cg_base = dir.path().join("cg");
    let bin_dir = dir.path().join("bin");
    install_fake_agent_wrapper(&bin_dir, 0, 2);
    let cli = install_script_cli(
        dir.path(),
        "done-cli.sh",
        r#"printf '{"type":"result","subtype":"success","result":"STATUS: DONE"}\n'"#,
    );

    let limits = RunLimits {
        memory_max_mib: 0,
        cpu_percent: 0,
        tasks_max: 32,
    };
    let state = running_pair_state();
    let (_daemon, mut owner, mut deliveries) =
        owner_with_fake_cgroup(&state, &worktree, &cg_base, &bin_dir, &cli, limits).await;

    let finished = run_engine_job(&owner, task(1), run(1), &worktree).await;
    let events = LogEvents::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.finished(&task(1), finished).await.expect("owner finished");

    let ended = events.named("run_ended");
    assert!(
        ended
            .iter()
            .any(|row| row.get("limit_hit").map(String::as_str) == Some("the run reached its limit of 32 processes")),
        "run_ended must record limit_hit on clean exit with pids max; got {ended:?}"
    );
    let delivered = deliveries.try_recv().expect("process limit notice");
    assert!(
        delivered
            .notification
            .body()
            .contains("the run reached its limit of 32 processes"),
        "notice body must mention process limit; got {:?}",
        delivered.notification.body()
    );
}

#[tokio::test]
async fn owner_finish_overruled_suppresses_limit_hit_and_clears_marker() {
    let dir = tempfile::tempdir().expect("tempdir");
    let worktree = dir.path().join("wt");
    let cg_base = dir.path().join("cg");
    let bin_dir = dir.path().join("bin");
    install_fake_agent_wrapper(&bin_dir, 1, 0);
    let cli = install_script_cli(dir.path(), "oom-cli.sh", "kill -9 $$");

    let limits = RunLimits {
        memory_max_mib: 64,
        cpu_percent: 0,
        tasks_max: 0,
    };
    let state = running_pair_state();
    let (_daemon, mut owner, mut deliveries) =
        owner_with_fake_cgroup(&state, &worktree, &cg_base, &bin_dir, &cli, limits).await;

    let finished = run_engine_job(&owner, task(1), run(1), &worktree).await;
    let marker = owner.parts.store.home().task_run_limit_hit_file(&task(1));
    assert!(marker.exists(), "engine run must have written run-limit-hit marker");

    // Human stopped the task before finish settled it: overruling suppresses limit_hit and clears the marker.
    owner.halts.insert(task(1), Halt::Stop);
    let events = LogEvents::default();
    let _logged = tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    owner.finished(&task(1), finished).await.expect("owner finished");

    let ended = events.named("run_ended");
    assert!(
        ended.iter().all(|row| !row.contains_key("limit_hit")),
        "overruled run must not log limit_hit; got {ended:?}"
    );
    assert!(
        deliveries.try_recv().is_err(),
        "overruled run must not send RunLimitHit notice"
    );
    assert!(
        !marker.exists(),
        "overruled run must remove stale tasks/<task>/run-limit-hit marker"
    );
}

#[tokio::test]
async fn owner_settle_joined_drains_limit_hit_on_unknown_task() {
    let dir = tempfile::tempdir().expect("tempdir");
    let worktree = dir.path().join("wt");
    let cg_base = dir.path().join("cg");
    let bin_dir = dir.path().join("bin");
    install_fake_agent_wrapper(&bin_dir, 1, 0);
    let cli = install_script_cli(dir.path(), "oom-cli.sh", "kill -9 $$");

    let limits = RunLimits {
        memory_max_mib: 64,
        cpu_percent: 0,
        tasks_max: 0,
    };
    let state = running_pair_state();
    let (_daemon, mut owner, _deliveries) =
        owner_with_fake_cgroup(&state, &worktree, &cg_base, &bin_dir, &cli, limits).await;

    let unknown_task = TaskId::from_str("task-20261218-100000-unk1").expect("unknown task id");
    let finished = run_engine_job(&owner, unknown_task.clone(), run(2), &worktree).await;

    let mut set = tokio::task::JoinSet::new();
    let join_id = set.spawn(async {}).id();
    owner.running.insert(join_id, unknown_task.clone());
    owner
        .settle_joined(Ok((join_id, Ok(RunVerdict::Finished(Box::new(finished))))))
        .await
        .expect("settle_joined");

    assert_eq!(
        owner.parts.engine.take_run_limit_hit(&unknown_task),
        None,
        "early exit on unknown task must drain run_limit_hits entry"
    );
}

#[tokio::test]
async fn owner_settle_joined_drains_limit_hit_on_sticky_task_git_refusal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let worktree = dir.path().join("wt");
    let cg_base = dir.path().join("cg");
    let bin_dir = dir.path().join("bin");
    install_fake_agent_wrapper(&bin_dir, 1, 0);
    let cli = install_script_cli(dir.path(), "oom-cli.sh", "kill -9 $$");

    let limits = RunLimits {
        memory_max_mib: 64,
        cpu_percent: 0,
        tasks_max: 0,
    };
    let state = running_pair_state();
    let (_daemon, mut owner, _deliveries) =
        owner_with_fake_cgroup(&state, &worktree, &cg_base, &bin_dir, &cli, limits).await;

    let finished = run_engine_job(&owner, task(1), run(1), &worktree).await;

    // Trigger a sticky task_git refusal for task(1) by invoking git on an unrecorded worktree path.
    let wt_abs = AbsolutePath::try_from(worktree.to_str().expect("utf8").to_owned()).expect("abs worktree");
    let refused = owner
        .task_git
        .git(
            &task(1),
            &wt_abs,
            CommitIdentity::new("Agent".to_owned(), "agent@example.com".to_owned(), None),
        )
        .local_branches()
        .await
        .expect_err("unrecorded worktree must be refused by task_git");
    drop(refused);
    let refusal = owner
        .task_git
        .check(&task(1))
        .expect_err("sticky refusal must be recorded on task_git before settle_joined");
    assert_eq!(refusal.task, task(1));

    let mut set = tokio::task::JoinSet::new();
    let join_id = set.spawn(async {}).id();
    owner.running.insert(join_id, task(1));
    owner
        .settle_joined(Ok((join_id, Ok(RunVerdict::Finished(Box::new(finished))))))
        .await
        .expect("settle_joined");

    assert_eq!(
        owner.parts.engine.take_run_limit_hit(&task(1)),
        None,
        "sticky task_git refusal in settle_joined must drain run_limit_hits entry"
    );
}
