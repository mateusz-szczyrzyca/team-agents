//! Integration tests for disk space monitoring, target cleanup and run refusals.

use std::collections::BTreeSet;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::Mutex;

use agent_core::config::AbsolutePath;
use agent_core::history::MaxTextBytes;
use agent_core::ids::AgentName;
use agent_core::log::{LogEntry, LogEvent, LogLevel};
use agent_core::protocol::{AgentList, Client, Command, FailureKind, RunRequest};
use agent_core::state::{ItemPhase, MergeMode, ReviewOutcome, TaskListText};
use agent_runtime::clock::SharedClock;
use agent_runtime::disk::{FreeSpace, FreeSpaceError, GIBIBYTE, SharedFreeSpace};
use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Problem, Reader, Reporter, Setup};
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;

use super::rig::{CHAIN, ONE, Rig, investigator, normal};
use crate::client::{ClientError, Connection};
use crate::daemon::owner::Owner;
use crate::daemon::owner::fixture::Daemon;
use crate::fixtures::{at, run, team_id, team_state};
use crate::fixtures::{repo, solo_state, task};
use agent_core::ids::TaskId;

/// A published lead and two approving reviewers.
async fn rig() -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig
}

/// Waits for a notification containing `needle`.
async fn wait_for_notification(rig: &Rig, needle: &str) -> String {
    rig.wait_for(needle, || rig.notifications().iter().any(|text| text.contains(needle)))
        .await;
    rig.notifications()
        .into_iter()
        .find(|text| text.contains(needle))
        .unwrap()
}

#[tokio::test]
async fn run_request_refused_below_min_free_space() {
    let mut rig = rig().await;
    // Set free space below min_free_gb (20 GB).
    rig.free_space.set(10 * 1024 * 1024 * 1024);
    rig.start().await;

    let names: Vec<AgentName> = vec!["claude-1".parse().unwrap()];
    let request = RunRequest {
        allow_unpushed_base: false,
        repo: "example".parse().unwrap(),
        checkout: AbsolutePath::from_str(rig.repo.to_str().unwrap()).unwrap(),
        agents: AgentList::try_from(names).unwrap(),
        task_list: TaskListText::new(ONE.to_owned()).unwrap(),
        coordinator: None,
        merge: MergeMode::Autopilot,
    };
    let result = Connection::connect(&rig.home.socket_file())
        .await
        .unwrap()
        .request(Client::Cli, Command::Run(request))
        .await;

    match result {
        Err(ClientError::Refused(failure)) => {
            assert_eq!(failure.kind, FailureKind::Refused);
            assert!(
                failure
                    .message
                    .contains("not enough free disk space: 10 GB free, minimum is 20 GB"),
                "unexpected message: {}",
                failure.message
            );
            assert!(
                failure
                    .message
                    .contains("remove build directories or unused worktrees in"),
                "unexpected message: {}",
                failure.message
            );
        }
        other => panic!("expected refused, got {other:?}"),
    }

    rig.stop().await.unwrap();
}

#[tokio::test]
async fn low_disk_notifies_once_and_removes_reviewer_target_on_settle() {
    let mut rig = rig().await;
    // Set space below low_free_gb (100 GB) but above min_free_gb (20 GB).
    rig.free_space.set(50 * 1024 * 1024 * 1024);
    rig.start().await;

    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;

    // Wait until lead finishes and reviewers are active / approved.
    let state = rig
        .item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;

    // Check that low disk notification was delivered.
    let notice = wait_for_notification(&rig, "Low free disk space").await;
    assert!(notice.contains("Low free disk space"));
    assert!(notice.contains("50 GB free"));
    assert!(notice.contains("configured limit of 100 GB"));

    // Verify reviewer target removal on settle.
    let reviewer = state.team(&team).unwrap().reviewers()[0].task().clone();
    let tree = rig.worktree(&reviewer);
    assert!(tree.exists());
    assert!(!tree.join("target").exists(), "reviewer target should not exist");

    rig.stop().await.unwrap();
}

#[tokio::test]
async fn queued_tasks_wait_below_min_free_space_and_resume_when_space_back() {
    let mut rig = rig().await;
    rig.start().await;
    rig.run(&["claude-1"], CHAIN, MergeMode::Autopilot, None).await;

    // 1.1 finishes and merges.
    rig.item_where("1.1", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;

    // Drop free space below min_free_gb (20 GB).
    rig.free_space.set(10 * 1024 * 1024 * 1024);

    // Wait for the disk wait notification.
    let notice = wait_for_notification(&rig, "Rounds waiting for free disk space").await;
    assert!(notice.contains("Rounds waiting for free disk space"));
    assert!(notice.contains("10 GB free"));
    assert!(notice.contains("minimum threshold of 20 GB"));

    // Task 1.2 should not start yet; its task is queued waiting for disk space.
    // No wait is needed: while the space is below the minimum, the task cannot start.
    let state = rig.state();
    let task_1 = state.teams()[0].crew().roster()[0].1.task();
    assert_eq!(
        state.find_task(task_1).unwrap().member.status(),
        agent_core::status::TaskStatus::Queued,
        "task should be queued waiting for disk space"
    );

    // Restore space above min_free_gb.
    rig.free_space.set(200 * 1024 * 1024 * 1024);

    // 1.2 should now start and finish.
    rig.item_where("1.2", "merged", |phase| matches!(phase, ItemPhase::Done { .. }))
        .await;

    rig.stop().await.unwrap();
}

/// A reporter that says nothing: the test reads the row.
#[derive(Debug)]
struct SilentReporter;

impl Reporter for SilentReporter {
    fn report(&self, _problem: &Problem) {}
}

/// Removes a worktree's build directory and records `BuildDirectoryRemoved` in `observed` once its row is found at its level.
pub(super) async fn record_build_directory_removed(observed: &mut BTreeSet<LogEvent>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let daemon = Daemon::new(&solo_state(), None);
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        agent_core::config::Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();

    let worktree_dir = daemon.home.worktree_dir(&repo(), &task(1));
    let target = worktree_dir.join("target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("output.bin"), b"build output").unwrap();

    let (owner, _sinks) = daemon.bare_owner().await;
    let mut owner = owner.with_history(started.history.clone());
    async {
        owner.remove_target(&task(1), &worktree_dir);
        let joined = owner
            .disk_jobs
            .join_next_with_id()
            .await
            .expect("the removal was started");
        owner.disk_job_done(joined).await;
    }
    .with_subscriber(dispatch)
    .await;

    started.writer.close().unwrap();
    let logs = logs_in(&path);
    let removed = row(&logs, LogEvent::BuildDirectoryRemoved);
    assert_eq!(removed.event(), LogEvent::BuildDirectoryRemoved);
    assert_eq!(removed.level(), LogEvent::BuildDirectoryRemoved.level(), "{removed:?}");
    observed.insert(LogEvent::BuildDirectoryRemoved);
}

#[tokio::test]
async fn removing_a_build_directory_is_logged_as_build_directory_removed() {
    let mut observed = BTreeSet::new();
    record_build_directory_removed(&mut observed).await;
    assert!(observed.contains(&LogEvent::BuildDirectoryRemoved));
}

/// Falls below `disk.low_free_gb` with a reviewer build directory waiting and records `DiskReclaimed` in `observed`
/// once its row is found at its level, so the record of one reclaim of a crossing stands in the daemon log.
pub(super) async fn record_disk_reclaimed(observed: &mut BTreeSet<LogEvent>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let daemon = Daemon::new(&team_state(), None);
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        agent_core::config::Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();

    let worktree_dir = daemon.home.worktree_dir(&repo(), &task(4));
    let target = worktree_dir.join("target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("output.bin"), b"build output").unwrap();

    let (owner, _sinks) = daemon.bare_owner().await;
    let mut owner = owner.with_history(started.history.clone());
    owner.parts.free_space = agent_runtime::disk::SharedFreeSpace::new(agent_runtime::disk::FakeFreeSpace::new(
        50 * agent_runtime::disk::GIBIBYTE,
    ));
    async {
        owner.check_free_space();
        let joined = owner
            .disk_jobs
            .join_next_with_id()
            .await
            .expect("the crossing started the reviewer's removal");
        owner.disk_job_done(joined).await;
    }
    .with_subscriber(dispatch)
    .await;

    started.writer.close().unwrap();
    let logs = logs_in(&path);
    let reclaimed = row(&logs, LogEvent::DiskReclaimed);
    assert_eq!(reclaimed.level(), LogEvent::DiskReclaimed.level(), "{reclaimed:?}");
    assert!(
        reclaimed.fields()["freed_bytes"]
            .as_u64()
            .is_some_and(|bytes| bytes > 0)
    );
    assert_eq!(reclaimed.fields()["build_dirs"].as_i64(), Some(1));
    assert_eq!(reclaimed.fields()["teams"].as_i64(), Some(0));
    observed.insert(LogEvent::DiskReclaimed);
}

/// The rows of `daemon_logs` in the history file `path`.
fn logs_in(path: &Path) -> Vec<LogEntry> {
    Reader::open(path).unwrap().daemon_logs().unwrap()
}

/// The first row of `event` in `logs`; the test fails with every row when there is none.
fn row(logs: &[LogEntry], event: LogEvent) -> &LogEntry {
    logs.iter()
        .find(|entry| entry.event() == event)
        .unwrap_or_else(|| panic!("no {event} row in {logs:#?}"))
}

/// Two reviewers that build: each leaves a `target/` directory in its worktree before it approves.
async fn building_rig() -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "target-done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "target-done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig
}

/// The reviewer of the item that its run has approved, with its worktree.
async fn approved_reviewer(rig: &mut Rig) -> (agent_core::ids::TaskId, PathBuf) {
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let state = rig
        .item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    let reviewer = state.team(&team).unwrap().reviewers()[0].task().clone();
    let tree = rig.worktree(&reviewer);
    (reviewer, tree)
}

#[tokio::test]
async fn reviewer_target_is_removed_when_the_space_is_below_the_low_limit() {
    let mut rig = building_rig().await;
    rig.free_space.set(50 * 1024 * 1024 * 1024);
    rig.start().await;

    let (_reviewer, tree) = approved_reviewer(&mut rig).await;
    let target = tree.join("target");
    rig.wait_for("the reviewer target to be removed", || !target.exists())
        .await;

    assert!(tree.exists(), "the checkout stays");
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn low_disk_notice_is_sent_once_while_the_space_stays_low() {
    let mut rig = rig().await;
    rig.free_space.set(50 * 1024 * 1024 * 1024);
    rig.start().await;

    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    rig.item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    wait_for_notification(&rig, "Low free disk space").await;

    let notices = rig
        .notifications()
        .into_iter()
        .filter(|text| text.contains("Low free disk space"))
        .count();
    assert_eq!(notices, 1, "one notice per crossing, team {team}");
    rig.stop().await.unwrap();
}

/// A round whose reviewers are one that approves at once and one that is held: the round stays open until the held one
/// reports, so no round close removes what the quick reviewer built.
async fn round_held_by_one_reviewer(free_bytes: u64) -> Rig {
    let rig = Rig::new(
        &[
            normal("claude-1", "work"),
            investigator("inv-r1", "target-done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "held-review"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig.free_space.set(free_bytes);
    rig
}

/// The two reviewers of the team: the held one (its ready marker is there) and the quick one; waits for the held one.
async fn reviewers_of(rig: &Rig, team: &agent_core::ids::TeamId) -> (TaskId, TaskId) {
    let state = rig
        .state_where("the held reviewer to be ready", |state| {
            state.team(team).is_some_and(|team| {
                team.reviewers()
                    .iter()
                    .any(|member| rig.worktree(member.task()).join(".fake-review-ready-1").is_file())
            })
        })
        .await;
    let reviewers: Vec<TaskId> = state
        .team(team)
        .unwrap()
        .reviewers()
        .iter()
        .map(|member| member.task().clone())
        .collect();
    let held = reviewers
        .iter()
        .find(|task| rig.worktree(task).join(".fake-review-ready-1").is_file())
        .unwrap()
        .clone();
    let quick = reviewers.iter().find(|task| **task != held).unwrap().clone();
    (held, quick)
}

#[tokio::test]
async fn reviewer_target_is_removed_at_the_end_of_its_run_below_the_low_limit() {
    let mut rig = round_held_by_one_reviewer(50 * 1024 * 1024 * 1024).await;
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let (held, quick) = reviewers_of(&rig, &team).await;
    let target = rig.worktree(&quick).join("target");

    // The quick reviewer builds before it reports: only once its build is there can its removal be awaited.
    rig.wait_for("the quick reviewer's build to be there", || {
        target.join("output.bin").is_file()
    })
    .await;
    rig.wait_for("the quick reviewer's target to be removed", || !target.exists())
        .await;

    let state = rig.state();
    assert!(
        matches!(
            state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap().phase(),
            ItemPhase::InReview { .. }
        ),
        "the round must still be open"
    );
    release_review(&rig, &held, "VERDICT: APPROVE\nSUMMARY: fine");
    rig.item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn reviewer_target_is_kept_at_the_end_of_its_run_above_the_low_limit() {
    let mut rig = round_held_by_one_reviewer(150 * 1024 * 1024 * 1024).await;
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let (held, quick) = reviewers_of(&rig, &team).await;
    let target = rig.worktree(&quick).join("target");
    rig.state_where("the quick reviewer's verdict to be recorded", |state| {
        matches!(
            state.team(&team).unwrap().item("1.1".parse().unwrap()).unwrap().phase(),
            ItemPhase::InReview { reviews, .. }
                if reviews.iter().any(|review| matches!(review.outcome, ReviewOutcome::Submitted { .. }))
        )
    })
    .await;

    assert!(target.join("output.bin").exists(), "the build stays above the limit");
    release_review(&rig, &held, "VERDICT: APPROVE\nSUMMARY: fine");
    rig.item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_run_that_works_is_not_stopped_when_the_space_falls_below_the_minimum() {
    let mut rig = round_held_by_one_reviewer(50 * 1024 * 1024 * 1024).await;
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let (held, _quick) = reviewers_of(&rig, &team).await;

    rig.free_space.set(10 * 1024 * 1024 * 1024);
    release_review(&rig, &held, "VERDICT: APPROVE\nSUMMARY: fine");

    rig.item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    rig.stop().await.unwrap();
}

/// Sends the report of the held reviewer `task` in its first pass.
fn release_review(rig: &Rig, task: &TaskId, report: &str) {
    std::fs::write(rig.worktree(task).join(".fake-review-result-1"), format!("{report}\n")).unwrap();
}

#[tokio::test]
async fn the_build_directory_of_a_lead_is_removed_when_its_round_closes() {
    let mut rig = Rig::new(
        &[
            normal("claude-1", "target-work"),
            investigator("inv-r1", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
            investigator("inv-r2", "done:VERDICT: APPROVE\\nSUMMARY: fine"),
        ],
        5,
        false,
    )
    .await;
    std::fs::write(rig.repo.join(".git/info/exclude"), ".fake-*\n").unwrap();
    rig.free_space.set(150 * 1024 * 1024 * 1024);
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    let state = rig
        .item_where("1.1", "approved", |phase| matches!(phase, ItemPhase::Approved { .. }))
        .await;
    let lead = state.team(&team).unwrap().crew().roster()[0].1.task().clone();

    rig.wait_for("the lead's build directory to be removed", || {
        !rig.worktree(&lead).join("target").exists()
    })
    .await;
    rig.stop().await.unwrap();
}

#[tokio::test]
async fn a_state_that_cannot_be_saved_runs_the_emergency_command_with_the_reason() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let emergency = daemon.home.root().join("emergency.txt");
    let script = format!("printf '%s' \"$1\" > '{}'", emergency.display());
    let text = format!(
        "[agents.claude-1]\ncli = \"claude\"\n\n[plan]\nbounces = 0\n[tiers]\nnormal = [\"claude-1\"]\n\n[notifications]\ncommand = [\"sh\", \"-c\", {script:?}, \"sh\"]\n"
    );
    let config = agent_core::config::Config::from_toml_str(&text).unwrap();
    owner.parts.notifier = agent_runtime::notify::Notifier::from_config(
        config.notifications(),
        &daemon.home,
        &agent_core::config::Secrets::default(),
    );
    // A directory where state.json is written makes the save fail: the rename onto it cannot succeed.
    std::fs::remove_file(daemon.home.state_file()).unwrap();
    std::fs::create_dir(daemon.home.state_file()).unwrap();

    let result = owner.save().await;

    assert!(
        matches!(result, Err(crate::daemon::owner::OwnerError::Store(_))),
        "{result:?}"
    );
    let reason = std::fs::read_to_string(&emergency).expect("the emergency command ran");
    assert!(reason.contains("state.json"), "{reason}");
}

#[tokio::test]
async fn agent_status_running_names_the_free_space_below_the_limit() {
    let mut rig = round_held_by_one_reviewer(50 * 1024 * 1024 * 1024).await;
    rig.start().await;
    let (team, _) = rig.run(&["claude-1"], ONE, MergeMode::NoMerge, None).await;
    reviewers_of(&rig, &team).await;

    let mut connection = crate::client::Connection::connect(&rig.home.socket_file())
        .await
        .unwrap();
    let activity = crate::commands::status::Activity::new(
        rig.home.clone(),
        agent_core::local_time::Zone::Fixed(time::UtcOffset::UTC),
    );
    let mut out = Vec::new();
    crate::commands::status::status_running(&mut connection, &activity, &mut out)
        .await
        .unwrap();

    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("disk: 50 GB free, limit 100 GB"), "{text}");
    rig.stop().await.unwrap();
}

/// Free space readings in the order the owner asks for them: each call takes the next reading, the last one stays.
#[derive(Debug)]
struct Readings(Mutex<VecDeque<u64>>);

impl FreeSpace for Readings {
    fn free_space_bytes(&self, _path: &Path) -> Result<u64, FreeSpaceError> {
        let mut values = self.0.lock().unwrap();
        if values.len() > 1 {
            Ok(values.pop_front().unwrap())
        } else {
            Ok(*values.front().unwrap())
        }
    }
}

/// A bare owner whose free space is read from `gibibytes`, and whose notifications are written to its home.
async fn owner_reading(gibibytes: &[u64]) -> (Daemon, Owner) {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let readings = Readings(Mutex::new(gibibytes.iter().map(|gb| gb * GIBIBYTE).collect()));
    owner.parts.free_space = SharedFreeSpace::new(readings);
    (daemon, owner)
}

/// Waits for every disk job to end and handles its outcome, as the owner's loop does.
async fn finish_disk_jobs(owner: &mut Owner) {
    while let Some(joined) = owner.disk_jobs.join_next_with_id().await {
        owner.disk_job_done(joined).await;
    }
}

/// How many notifications of the low-space notice the home holds.
fn low_space_notices(daemon: &Daemon) -> usize {
    let Ok(entries) = std::fs::read_dir(daemon.home.notifications_dir()) else {
        return 0;
    };
    entries
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .filter(|text| text.contains("Low free disk space"))
        .count()
}

#[tokio::test]
async fn low_space_is_notified_once_per_crossing_and_again_after_recovery() {
    // Below the low limit, still below it, above it again, and below it once more.
    let (daemon, mut owner) = owner_reading(&[50, 50, 150, 50]).await;

    owner.check_free_space();
    finish_disk_jobs(&mut owner).await;
    assert_eq!(low_space_notices(&daemon), 1, "the first crossing is notified");

    owner.check_free_space();
    finish_disk_jobs(&mut owner).await;
    assert_eq!(
        low_space_notices(&daemon),
        1,
        "staying below the limit is not notified again"
    );

    owner.check_free_space();
    finish_disk_jobs(&mut owner).await;
    assert_eq!(
        low_space_notices(&daemon),
        1,
        "recovering above the limit is not notified"
    );

    owner.check_free_space();
    finish_disk_jobs(&mut owner).await;
    assert_eq!(
        low_space_notices(&daemon),
        2,
        "a new crossing after recovery is notified"
    );
}

#[tokio::test]
async fn a_run_is_refused_when_the_space_falls_below_the_minimum_between_two_launches() {
    // The first reading (200 GB) lets the queued task start; the reading before its launch (10 GB) refuses it.
    let (_daemon, mut owner) = owner_reading(&[200, 10]).await;

    owner.start_queued().await.unwrap();

    assert_eq!(owner.runs.len(), 0, "no run started below the minimum");
    let member = &owner.parts.state.teams()[0].crew().roster()[0].1;
    assert_eq!(member.status(), agent_core::status::TaskStatus::Queued);
}

#[tokio::test]
async fn a_queued_task_is_not_started_while_its_build_directory_is_being_removed() {
    let (_daemon, mut owner) = owner_reading(&[200]).await;
    let member = owner.parts.state.teams()[0].crew().roster()[0].1.task().clone();
    // A removal of the task's directory that does not end until the test releases it.
    let (release, held) = std::sync::mpsc::channel::<()>();
    let removed = member.clone();
    let removal = owner.disk_jobs.spawn_blocking(move || {
        held.recv().expect("the test releases the removal");
        crate::daemon::owner::disk::DiskJob::Target {
            task: removed,
            outcome: crate::daemon::owner::disk::BuildDirOutcome::Released { bytes: 0 },
        }
    });
    owner.pending_removals.start(removal.id(), &member);

    owner.start_queued().await.unwrap();

    assert_eq!(owner.runs.len(), 0, "the task waits for its removal");
    let status = owner.parts.state.teams()[0].crew().roster()[0].1.status();
    assert_eq!(
        status,
        agent_core::status::TaskStatus::Queued,
        "a launch would have failed the task"
    );
    release.send(()).unwrap();
    finish_disk_jobs(&mut owner).await;
    assert!(!owner.pending_removals.contains(&member));
}

/// Polls `start_queued` until the join set hands over the finished removal for `task` (bounded to 5s).
async fn start_queued_reaping_removal(owner: &mut Owner, task: &TaskId) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        owner.start_queued().await.unwrap();
        if !owner.pending_removals.contains(task) || std::time::Instant::now() >= deadline {
            return;
        }
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn a_finished_build_directory_removal_does_not_hold_back_a_queued_task() {
    let (_daemon, mut owner) = owner_reading(&[200]).await;
    let member = owner.parts.state.teams()[0].crew().roster()[0].1.task().clone();
    // A removal that has ended on the blocking pool but that the loop has not reaped yet.
    let (ran, has_run) = std::sync::mpsc::channel::<()>();
    let removed = member.clone();
    let removal = owner.disk_jobs.spawn_blocking(move || {
        ran.send(()).expect("the test waits for the removal");
        crate::daemon::owner::disk::DiskJob::Target {
            task: removed,
            outcome: crate::daemon::owner::disk::BuildDirOutcome::Released { bytes: 0 },
        }
    });
    owner.pending_removals.start(removal.id(), &member);
    has_run.recv().expect("the removal ran");
    while !removal.is_finished() {
        tokio::task::yield_now().await;
    }

    start_queued_reaping_removal(&mut owner, &member).await;

    assert!(
        !owner.pending_removals.contains(&member),
        "a removal that has ended no longer holds the task back"
    );
}

/// How many notifications of the disk wait notice the home holds.
fn disk_wait_notices(daemon: &Daemon) -> usize {
    let Ok(entries) = std::fs::read_dir(daemon.home.notifications_dir()) else {
        return 0;
    };
    entries
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .filter(|text| text.contains("Rounds waiting for free disk space"))
        .count()
}

// Rule: a task whose removal has ended is handed to the start of this very pass. The start asks for the free space
// first, and below the minimum it notifies the human once; a task still held back by its removal never gets that far.
#[tokio::test]
async fn a_task_with_a_finished_removal_reaches_the_start_check_of_the_same_pass() {
    // 10 GB is below the minimum of 20 GB: the start refuses, and says so.
    let (daemon, mut owner) = owner_reading(&[10]).await;
    let member = owner.parts.state.teams()[0].crew().roster()[0].1.task().clone();
    let (ran, has_run) = std::sync::mpsc::channel::<()>();
    let removed = member.clone();
    let removal = owner.disk_jobs.spawn_blocking(move || {
        ran.send(()).expect("the test waits for the removal");
        crate::daemon::owner::disk::DiskJob::Target {
            task: removed,
            outcome: crate::daemon::owner::disk::BuildDirOutcome::Released { bytes: 0 },
        }
    });
    owner.pending_removals.start(removal.id(), &member);
    has_run.recv().expect("the removal ran");
    while !removal.is_finished() {
        tokio::task::yield_now().await;
    }

    start_queued_reaping_removal(&mut owner, &member).await;

    assert_eq!(
        disk_wait_notices(&daemon),
        1,
        "the task was handed to the start, which found the space below the minimum"
    );
    assert_eq!(owner.runs.len(), 0, "no run starts below the minimum");
}

#[tokio::test]
async fn repository_rules_build_dirs_choose_the_directories_removed_from_a_worktree() {
    let daemon = Daemon::new(&solo_state(), None);
    let rules_dir = daemon.home.rules_dir();
    std::fs::create_dir_all(&rules_dir).unwrap();
    std::fs::write(
        rules_dir.join("team-agents.toml"),
        "[repo]\nbuild_dirs = [\"dist\", \"node_modules\"]\n",
    )
    .unwrap();
    let worktree_dir = daemon.home.worktree_dir(&repo(), &task(1));
    for name in ["target", "dist", "node_modules"] {
        let dir = worktree_dir.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("output.bin"), b"build output").unwrap();
    }

    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.remove_target(&task(1), &worktree_dir);
    let joined = owner
        .disk_jobs
        .join_next_with_id()
        .await
        .expect("the removal was started");
    owner.disk_job_done(joined).await;

    assert!(
        worktree_dir.join("target").join("output.bin").is_file(),
        "the unconfigured default target stays"
    );
    assert!(!worktree_dir.join("dist").exists(), "the configured dist is removed");
    assert!(
        !worktree_dir.join("node_modules").exists(),
        "the configured node_modules is removed"
    );
}

// ---- the reclaim work of the low-space crossing -------------------------------------------------------------------------------------

/// An owner with a reviewer task whose worktree can hold a build directory, whose free-space readings are taken one
/// after another (the last one stays), and the home of its notifications.
/// The first reading is asked for by `check_free_space` alone: the test calls it, never a launch.
async fn reviewer_owner_reading(gibibytes: &[u64]) -> (Daemon, Owner) {
    let daemon = Daemon::new(&team_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let readings = Readings(Mutex::new(gibibytes.iter().map(|gb| gb * GIBIBYTE).collect()));
    owner.parts.free_space = SharedFreeSpace::new(readings);
    (daemon, owner)
}

/// The build directory of the reviewer task of `team_state()`, with `gibibytes` GiB inside (a sparse file).
fn reviewer_target(daemon: &Daemon, gibibytes: u64) -> std::path::PathBuf {
    let worktree_dir = daemon.home.worktree_dir(&repo(), &task(4));
    let target = worktree_dir.join("target");
    std::fs::create_dir_all(&target).unwrap();
    let file = std::fs::File::create(target.join("output.bin")).unwrap();
    file.set_len(gibibytes * GIBIBYTE).unwrap();
    target
}

/// The text of the first notification of `daemon`'s home that contains `needle`.
fn notice_text(daemon: &Daemon, needle: &str) -> String {
    std::fs::read_dir(daemon.home.notifications_dir())
        .unwrap()
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .find(|text| text.contains(needle))
        .unwrap()
}
#[tokio::test]
async fn an_ended_reviewers_build_dir_is_removed_at_the_crossing() {
    let (daemon, mut owner) = reviewer_owner_reading(&[150, 50]).await;
    let target = reviewer_target(&daemon, 2);

    owner.check_free_space();
    finish_disk_jobs(&mut owner).await;
    assert!(target.is_dir(), "the build stays while the space is fine");

    owner.check_free_space();
    finish_disk_jobs(&mut owner).await;
    assert!(
        !target.exists(),
        "the crossing releases the ended reviewer's build directory"
    );
    assert!(
        daemon.home.worktree_dir(&repo(), &task(4)).is_dir(),
        "the checkout of the reviewer stays"
    );
}

#[tokio::test]
async fn a_running_reviewers_build_dir_is_kept_at_the_crossing() {
    let mut state = team_state();
    let team = team_id(0);
    let reviewer = state.team(&team).unwrap().reviewers()[0].task().clone();
    assert_eq!(reviewer, task(4), "the reviewer of the fixture team");
    state.team_mut(&team).unwrap().reviewers_mut()[0]
        .begin_run(run(9), at(0), None)
        .unwrap();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let readings = Readings(Mutex::new([150, 50].iter().map(|gb| gb * GIBIBYTE).collect()));
    owner.parts.free_space = SharedFreeSpace::new(readings);
    let target = reviewer_target(&daemon, 2);

    owner.check_free_space();
    finish_disk_jobs(&mut owner).await;
    owner.check_free_space();
    finish_disk_jobs(&mut owner).await;

    assert!(
        target.is_dir(),
        "the build directory of a reviewer whose run is in progress is kept at the crossing"
    );
}

#[tokio::test]
async fn the_reclaim_runs_once_per_crossing() {
    let (daemon, mut owner) = reviewer_owner_reading(&[50, 50, 150, 50]).await;
    let target = reviewer_target(&daemon, 2);

    owner.check_free_space();
    finish_disk_jobs(&mut owner).await;
    assert_eq!(low_space_notices(&daemon), 1, "the first crossing is notified");
    assert!(!target.exists(), "the first crossing removed the build directory");

    owner.check_free_space();
    finish_disk_jobs(&mut owner).await;
    assert_eq!(
        low_space_notices(&daemon),
        1,
        "measures that stay below start no removals again"
    );

    owner.check_free_space();
    finish_disk_jobs(&mut owner).await;
    assert_eq!(
        low_space_notices(&daemon),
        1,
        "recovering above the limit is not notified"
    );

    owner.check_free_space();
    finish_disk_jobs(&mut owner).await;
    assert_eq!(low_space_notices(&daemon), 2, "a rise and a new fall is a new crossing");
}

#[tokio::test]
async fn the_low_space_notice_says_what_was_reclaimed() {
    let (daemon, mut owner) = reviewer_owner_reading(&[50]).await;
    let _target = reviewer_target(&daemon, 2);

    owner.check_free_space();
    finish_disk_jobs(&mut owner).await;

    let notice = notice_text(&daemon, "Low free disk space");
    assert!(
        notice.contains("Reclaimed: 2 GB from 1 build directories, 0 teams removed"),
        "{notice}"
    );
}

#[tokio::test]
async fn reclaim_off_keeps_the_old_notice() {
    // This test pins today's behaviour: it stays the same without the crossing's reclaim work.
    let daemon = Daemon::new(&team_state(), None);
    daemon.append_config("\n[disk]\nreclaim = false\n");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let readings = Readings(Mutex::new([150, 50].iter().map(|gb| gb * GIBIBYTE).collect()));
    owner.parts.free_space = SharedFreeSpace::new(readings);
    let target = reviewer_target(&daemon, 2);

    owner.check_free_space();
    finish_disk_jobs(&mut owner).await;
    owner.check_free_space();
    finish_disk_jobs(&mut owner).await;

    let notice = notice_text(&daemon, "Low free disk space");
    assert!(!notice.contains("Reclaimed:"), "{notice}");
    assert!(target.is_dir(), "the build directory stays at the crossing");
}

#[tokio::test]
async fn the_reclaimed_work_is_logged_once_per_crossing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let daemon = Daemon::new(&team_state(), None);
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        agent_core::config::Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();

    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.parts.free_space = SharedFreeSpace::new(agent_runtime::disk::FakeFreeSpace::new(50 * GIBIBYTE));
    let target = reviewer_target(&daemon, 2);
    let mut owner = owner.with_history(started.history.clone());

    async {
        owner.check_free_space();
        finish_disk_jobs(&mut owner).await;
    }
    .with_subscriber(dispatch)
    .await;

    started.writer.close().unwrap();
    let logs = logs_in(&path);
    let reclaimed: Vec<&LogEntry> = logs
        .iter()
        .filter(|entry| entry.event() == LogEvent::DiskReclaimed)
        .collect();
    assert_eq!(reclaimed.len(), 1, "one `disk_reclaimed` row per crossing: {logs:#?}");
    let entry = reclaimed[0];
    assert_eq!(entry.level(), LogLevel::Info, "{entry:?}");
    assert_eq!(
        entry.fields().get("freed_bytes"),
        Some(&serde_json::json!(2 * GIBIBYTE)),
        "{entry:?}"
    );
    assert_eq!(
        entry.fields().get("build_dirs"),
        Some(&serde_json::json!(1)),
        "{entry:?}"
    );
    assert_eq!(entry.fields().get("teams"), Some(&serde_json::json!(0)), "{entry:?}");
    drop(target);
}

/// A build directory of `task_id` holding one sparse file of `bytes` bytes.
fn build_dir_with(daemon: &Daemon, task_id: &TaskId, bytes: u64) -> PathBuf {
    let worktree_dir = daemon.home.worktree_dir(&repo(), task_id);
    let target = worktree_dir.join("target");
    std::fs::create_dir_all(&target).unwrap();
    let file = std::fs::File::create(target.join("output.bin")).unwrap();
    file.set_len(bytes).unwrap();
    target
}

#[tokio::test]
async fn a_security_checkers_build_dir_is_kept_at_the_crossing() {
    let mut state = team_state();
    let checker = crate::fixtures::member(5, crate::fixtures::investigator("inv-sec"))
        .with_role(agent_core::kinds::Role::Security);
    state.add_reviewer(&team_id(0), checker).unwrap();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.parts.free_space = SharedFreeSpace::new(agent_runtime::disk::FakeFreeSpace::new(50 * GIBIBYTE));
    let reviewer = build_dir_with(&daemon, &task(4), 2 * GIBIBYTE);
    let security = build_dir_with(&daemon, &task(5), 2 * GIBIBYTE);

    owner.check_free_space();
    finish_disk_jobs(&mut owner).await;

    assert!(!reviewer.exists(), "the reviewer's build directory is removed");
    assert!(security.is_dir(), "the security checker's build directory stays");
}

#[tokio::test]
async fn a_crossing_that_frees_nothing_says_reclaimed_nothing() {
    let (daemon, mut owner) = reviewer_owner_reading(&[50]).await;

    owner.check_free_space();
    finish_disk_jobs(&mut owner).await;

    let notice = notice_text(&daemon, "Low free disk space");
    assert!(notice.contains("Reclaimed: nothing"), "{notice}");
}

#[tokio::test]
async fn a_partial_gibibyte_of_reclaimed_space_rounds_up_in_the_notice() {
    let (daemon, mut owner) = reviewer_owner_reading(&[50]).await;
    let _target = build_dir_with(&daemon, &task(4), GIBIBYTE + GIBIBYTE / 2);

    owner.check_free_space();
    finish_disk_jobs(&mut owner).await;

    let notice = notice_text(&daemon, "Low free disk space");
    assert!(
        notice.contains("Reclaimed: 2 GB from 1 build directories, 0 teams removed"),
        "{notice}"
    );
}

#[tokio::test]
async fn two_build_directories_are_both_counted_at_the_crossing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let daemon = Daemon::new(&team_state(), None);
    let rules_dir = daemon.home.rules_dir();
    std::fs::create_dir_all(&rules_dir).unwrap();
    std::fs::write(
        rules_dir.join("team-agents.toml"),
        "[repo]\nbuild_dirs = [\"target\", \"dist\"]\n",
    )
    .unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        agent_core::config::Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.parts.free_space = SharedFreeSpace::new(agent_runtime::disk::FakeFreeSpace::new(50 * GIBIBYTE));
    let worktree_dir = daemon.home.worktree_dir(&repo(), &task(4));
    for name in ["target", "dist"] {
        let build_dir = worktree_dir.join(name);
        std::fs::create_dir_all(&build_dir).unwrap();
        let file = std::fs::File::create(build_dir.join("output.bin")).unwrap();
        file.set_len(GIBIBYTE).unwrap();
    }
    let mut owner = owner.with_history(started.history.clone());

    async {
        owner.check_free_space();
        finish_disk_jobs(&mut owner).await;
    }
    .with_subscriber(dispatch)
    .await;

    started.writer.close().unwrap();
    let logs = logs_in(&path);
    let reclaimed = row(&logs, LogEvent::DiskReclaimed);
    assert_eq!(reclaimed.fields()["build_dirs"].as_i64(), Some(2));
    let notice = notice_text(&daemon, "Low free disk space");
    assert!(
        notice.contains("Reclaimed: 2 GB from 2 build directories, 0 teams removed"),
        "{notice}"
    );
}

#[tokio::test]
async fn overlapping_crossings_report_their_own_totals() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let daemon = Daemon::new(&team_state(), None);
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        agent_core::config::Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let readings = Readings(Mutex::new([50, 150, 50].iter().map(|gb| gb * GIBIBYTE).collect()));
    owner.parts.free_space = SharedFreeSpace::new(readings);
    let _target = reviewer_target(&daemon, 2);
    let mut owner = owner.with_history(started.history.clone());

    async {
        owner.check_free_space();
        owner.check_free_space();
        owner.check_free_space();
        finish_disk_jobs(&mut owner).await;
    }
    .with_subscriber(dispatch)
    .await;

    started.writer.close().unwrap();
    let logs = logs_in(&path);
    let mut totals: Vec<(u64, i64, i64)> = logs
        .iter()
        .filter(|entry| entry.event() == LogEvent::DiskReclaimed)
        .map(|entry| {
            (
                entry.fields()["freed_bytes"].as_u64().unwrap(),
                entry.fields()["build_dirs"].as_i64().unwrap(),
                entry.fields()["teams"].as_i64().unwrap(),
            )
        })
        .collect();
    totals.sort_unstable();
    assert_eq!(
        totals,
        vec![(0, 0, 0), (2 * GIBIBYTE, 1, 0)],
        "each crossing logs its own totals"
    );
    let notices: Vec<String> = std::fs::read_dir(daemon.home.notifications_dir())
        .unwrap()
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .filter(|text| text.contains("Low free disk space"))
        .collect();
    assert_eq!(notices.len(), 2, "one notice per crossing: {notices:?}");
    assert!(
        notices
            .iter()
            .any(|text| text.contains("Reclaimed: 2 GB from 1 build directories, 0 teams removed")),
        "{notices:?}"
    );
    assert!(
        notices.iter().any(|text| text.contains("Reclaimed: nothing")),
        "{notices:?}"
    );
}

#[tokio::test]
async fn a_team_removed_at_low_disk_space_counts_for_the_crossing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let crew = agent_core::state::Crew::solo(crate::fixtures::member(1, crate::fixtures::normal("claude-1"))).unwrap();
    let team = agent_core::state::Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Build the thing.\n\n1. First\n[x] 1.1 One\n    Done already.\n".to_owned()).unwrap(),
        crew,
    );
    let mut state = agent_core::state::State::new();
    state.insert_team(team).unwrap();
    if let Some((_, mut member)) = state.find_task_mut(&task(1)) {
        member.transition(agent_core::status::TaskStatus::Running).unwrap();
        member.transition(agent_core::status::TaskStatus::Waiting).unwrap();
    }
    let daemon = Daemon::new(&state, None);
    let worktree = daemon.home.worktree_dir(&repo(), &task(1));
    std::fs::create_dir_all(&worktree).unwrap();
    let file = std::fs::File::create(worktree.join("output.bin")).unwrap();
    file.set_len(2 * GIBIBYTE).unwrap();
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        agent_core::config::Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.parts.free_space = SharedFreeSpace::new(agent_runtime::disk::FakeFreeSpace::new(50 * GIBIBYTE));
    let mut owner = owner.with_history(started.history.clone());

    async {
        owner.check_idle_teams().await.unwrap();
        finish_disk_jobs(&mut owner).await;
    }
    .with_subscriber(dispatch)
    .await;

    started.writer.close().unwrap();
    let logs = logs_in(&path);
    let reclaimed = row(&logs, LogEvent::DiskReclaimed);
    assert_eq!(reclaimed.fields()["teams"].as_i64(), Some(1));
    assert!(
        reclaimed.fields()["freed_bytes"]
            .as_u64()
            .is_some_and(|bytes| bytes >= 2 * GIBIBYTE)
    );
    let notice = notice_text(&daemon, "Low free disk space");
    assert!(
        notice.contains("Reclaimed: 2 GB from 0 build directories, 1 teams removed"),
        "{notice}"
    );
}

#[tokio::test]
async fn a_reviewer_stays_queued_while_the_crossing_removes_its_build_dir() {
    let mut state = team_state();
    for number in [1, 2, 3] {
        if let Some((_, mut member)) = state.find_task_mut(&task(number)) {
            member.transition(agent_core::status::TaskStatus::Running).unwrap();
            member.transition(agent_core::status::TaskStatus::Waiting).unwrap();
        }
    }
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.parts.free_space = SharedFreeSpace::new(agent_runtime::disk::FakeFreeSpace::new(50 * GIBIBYTE));
    let _target = reviewer_target(&daemon, 2);

    owner.start_queued().await.unwrap();

    assert!(
        owner.pending_removals.contains(&task(4)),
        "the crossing started the removal of the queued reviewer's build directory"
    );
    assert_eq!(owner.runs.len(), 0, "the reviewer waits for its removal");
    let status = owner.parts.state.find_task(&task(4)).unwrap().member.status();
    assert_eq!(status, agent_core::status::TaskStatus::Queued);
}

#[tokio::test]
async fn a_run_end_cleanup_schedules_one_removal_for_a_reviewer_at_the_crossing() {
    let (daemon, mut owner) = reviewer_owner_reading(&[50]).await;
    let _target = reviewer_target(&daemon, 2);

    owner.release_run_worktree_targets(&task(4));
    let mut targets = 0;
    while let Some(joined) = owner.disk_jobs.join_next_with_id().await {
        if matches!(&joined, Ok((_, crate::daemon::owner::disk::DiskJob::Target { .. }))) {
            targets += 1;
        }
        owner.disk_job_done(joined).await;
    }

    assert_eq!(targets, 1, "one build-directory removal job per reviewer");
}

#[tokio::test]
async fn a_team_removed_after_an_off_scan_crossing_counts_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let db = HistoryDb::open(&path, MaxTextBytes::default()).unwrap();
    let started = History::start(
        db,
        Setup {
            reporter: Arc::new(SilentReporter),
            capacity: DEFAULT_QUEUE,
        },
    )
    .unwrap();
    let mut state = agent_core::state::State::new();
    for (index, agent) in ["claude-1", "claude-2", "claude-3", "claude-4"].into_iter().enumerate() {
        let number = u32::try_from(index).unwrap();
        let crew =
            agent_core::state::Crew::solo(crate::fixtures::member(number + 1, crate::fixtures::normal(agent))).unwrap();
        let team = agent_core::state::Team::new(
            team_id(number),
            repo(),
            at(0),
            MergeMode::Autopilot,
            TaskListText::new("Build the thing.\n\n1. First\n[x] 1.1 One\n    Done already.\n".to_owned()).unwrap(),
            crew,
        );
        state.insert_team(team).unwrap();
        if let Some((_, mut member)) = state.find_task_mut(&task(number + 1)) {
            member.transition(agent_core::status::TaskStatus::Running).unwrap();
            member.transition(agent_core::status::TaskStatus::Waiting).unwrap();
        }
    }
    let daemon = Daemon::new(&state, None);
    for number in 1..=4 {
        let worktree = daemon.home.worktree_dir(&repo(), &task(number));
        std::fs::create_dir_all(&worktree).unwrap();
        let file = std::fs::File::create(worktree.join("output.bin")).unwrap();
        file.set_len(2 * GIBIBYTE).unwrap();
    }
    let layer = HistoryLayer::new(
        LogLevel::Debug,
        SharedClock::new(daemon.clock.clone()),
        agent_core::config::Secrets::default(),
        Some(started.history.clone()),
    );
    let dispatch: tracing::Dispatch = tracing_subscriber::registry().with(layer).into();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.parts.free_space = SharedFreeSpace::new(agent_runtime::disk::FakeFreeSpace::new(50 * GIBIBYTE));
    let mut owner = owner.with_history(started.history.clone());

    async {
        owner.check_free_space();
        finish_disk_jobs(&mut owner).await;
        owner.check_idle_teams().await.unwrap();
        finish_disk_jobs(&mut owner).await;
        owner.check_idle_teams().await.unwrap();
        finish_disk_jobs(&mut owner).await;
    }
    .with_subscriber(dispatch)
    .await;

    started.writer.close().unwrap();
    let logs = logs_in(&path);
    let reclaimed_rows: Vec<_> = logs
        .iter()
        .filter(|entry| entry.event() == LogEvent::DiskReclaimed)
        .collect();
    assert_eq!(
        reclaimed_rows.len(),
        1,
        "one completion record for the crossing: {logs:#?}"
    );
    let reclaimed = reclaimed_rows[0];
    assert_eq!(reclaimed.fields()["teams"].as_i64(), Some(4));
    assert!(
        reclaimed.fields()["freed_bytes"]
            .as_u64()
            .is_some_and(|bytes| bytes >= 8 * GIBIBYTE)
    );
    let notice = notice_text(&daemon, "Low free disk space");
    assert!(
        notice.contains("Reclaimed: 8 GB from 0 build directories, 4 teams removed"),
        "{notice}"
    );
}
