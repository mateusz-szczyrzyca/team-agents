//! Idle removal with a temporary home and the daemon's fake dependencies.
use super::super::fixture::{Daemon, pair_state};
use crate::fixtures::{at, member, normal, repo, task, team_id};
use agent_core::ids::{BranchName, ItemId, RoundId};
use agent_core::protocol::{Client, RemoveRequest};
use agent_core::state::{
    Crew, ItemPhase, Member, MergeMode, PrNumber, PullRequest, RoundEnd, State, TaskListText, TaskRef, Team,
    TeamMembers,
};
use agent_core::status::TaskStatus;

/// Idle fixtures have no run queued for the scheduler.
fn idle_pair_state() -> agent_core::state::State {
    sleeping(pair_state())
}

/// End the initial queued work without changing shared fixtures.
fn sleeping(mut state: agent_core::state::State) -> agent_core::state::State {
    for n in [1, 2, 3] {
        if let Some((_, mut member)) = state.find_task_mut(&task(n)) {
            member.transition(TaskStatus::Running).unwrap();
            member.transition(TaskStatus::Waiting).unwrap();
        }
    }
    state
}

/// Plain worktrees exercise document/art teams without requiring a Git repository.
fn files(daemon: &Daemon) {
    for n in [1, 2] {
        let path = daemon.home.worktree_dir(&repo(), &task(n));
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("draft.txt"), "work").unwrap();
    }
}

/// A state with one finished solo team: its item is listed done and its task waits.
fn finished_state() -> State {
    let crew = Crew::solo(member(1, normal("claude-1"))).unwrap();
    let team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Build the thing.\n\n1. First\n[x] 1.1 One\n    Done already.\n".to_owned()).unwrap(),
        crew,
    );
    let mut state = State::new();
    state.insert_team(team).unwrap();
    sleeping(state)
}

/// Below the default `disk.low_free_gb` of 100 GB and above `disk.min_free_gb` of 20 GB.
const LOW_FREE_BYTES: u64 = 50 * agent_runtime::disk::GIBIBYTE;

/// Gives `owner` a fake disk measuring `LOW_FREE_BYTES` of free space.
fn measure_low_free_space(owner: &mut super::super::Owner) {
    owner.parts.free_space =
        agent_runtime::disk::SharedFreeSpace::new(agent_runtime::disk::FakeFreeSpace::new(LOW_FREE_BYTES));
}

/// Takes every pending disk job back through the owner, as its loop does when a job is ready. The sizes and the
/// deletion of an idle removal run in a background job, so a test that looks at the files of a removed team or at
/// its notice waits for that job here instead of sleeping.
async fn finish_disk_jobs(owner: &mut super::super::Owner) {
    while let Some(joined) = owner.disk_jobs.join_next_with_id().await {
        owner.disk_job_done(joined).await;
    }
}

/// Starts an isolated history writer for one idle test: the writer, the tracing dispatch that feeds it, and the file
/// its records land in.
fn history_capture(
    daemon: &Daemon,
    name: &str,
) -> (agent_runtime::history::Started, tracing::Dispatch, std::path::PathBuf) {
    use std::sync::Arc;

    use agent_core::config::Secrets;
    use agent_core::history::MaxTextBytes;
    use agent_core::log::LogLevel;
    use agent_runtime::clock::SharedClock;
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, HistoryLayer, Problem, Reporter, Setup};
    use tracing_subscriber::layer::SubscriberExt;

    /// A reporter for this isolated history writer, whose failure must fail the test.
    #[derive(Debug)]
    struct TestReporter;
    impl Reporter for TestReporter {
        fn report(&self, problem: &Problem) {
            panic!("history failure: {problem:?}");
        }
    }

    let path = daemon.home.root().join(name);
    let started = History::start(
        HistoryDb::open(&path, MaxTextBytes::default()).unwrap(),
        Setup {
            reporter: Arc::new(TestReporter),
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
    (started, dispatch, path)
}

/// Replaces the plain worktree directory of task 1 with a real Git worktree on the branch the team names. The commits
/// carry the fixture's activity time, so the team still counts as idle. Returns the checkout and that branch.
fn team_git_worktree(daemon: &Daemon) -> (tempfile::TempDir, agent_core::ids::BranchName) {
    use agent_core::state::TaskRef;

    use super::super::start::work_branch;

    let repository = tempfile::tempdir().unwrap();
    git(repository.path(), 0, &["init", "-q", "-b", "main"]);
    git(repository.path(), 0, &["commit", "--allow-empty", "-qm", "Base work"]);
    let path = daemon.home.worktree_dir(&repo(), &task(1));
    std::fs::remove_dir_all(&path).unwrap();
    let branch = {
        let state = daemon.state();
        let TaskRef { team, member, .. } = state.find_task(&task(1)).unwrap();
        work_branch(team, member).unwrap()
    };
    git(
        repository.path(),
        0,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            branch.as_str(),
            path.to_str().unwrap(),
            "main",
        ],
    );
    agent_runtime::git::identity::capture(&daemon.home, &path).unwrap();
    (repository, branch)
}

#[tokio::test]
async fn team_is_removed_at_the_bound_when_activity_and_startup_coincide() {
    let daemon = Daemon::new(&idle_pair_state(), None);
    daemon.configure("[limits]\nidle_team_restarts = 0\n");
    files(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7199));
    owner.check_idle_teams().await.unwrap();
    assert_eq!(owner.parts.state.teams().len(), 1);
    assert_eq!(
        owner
            .parts
            .state
            .team(&team_id(0))
            .unwrap()
            .idle_watch()
            .map(|watch| watch.last_activity),
        Some(at(0))
    );
    daemon.clock.advance(time::Duration::seconds(1));
    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;
    assert_eq!(owner.parts.state.teams().len(), 0);
    assert_eq!(daemon.state().teams().len(), 0);
    for n in [1, 2] {
        assert!(!daemon.home.worktree_dir(&repo(), &task(n)).exists());
    }
    let notices = daemon.notifications();
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains("idle"));
    assert!(notices[0].contains("2026-11-11"));
    owner.check_idle_teams().await.unwrap();
    assert_eq!(daemon.notifications(), notices);
}

#[tokio::test]
async fn disabled_running_human_and_provider_holds_preserve_files() {
    for hold in ["disabled", "running", "paused", "stopped", "provider"] {
        let mut state = idle_pair_state();
        if hold == "paused" || hold == "stopped" {
            state
                .find_task_mut(&task(1))
                .unwrap()
                .1
                .transition(if hold == "paused" {
                    TaskStatus::Paused
                } else {
                    TaskStatus::Stopped
                })
                .unwrap();
        }
        let daemon = Daemon::new(&state, None);
        if hold == "disabled" {
            daemon.configure("[limits]\nidle_team_minutes = 0\n");
        }
        files(&daemon);
        let (mut owner, _sinks) = daemon.bare_owner().await;
        if hold == "running" {
            owner.in_flight.insert(task(1));
        }
        if hold == "provider" {
            owner.wakes.insert(task(1), at(8000));
        }
        daemon.clock.advance(time::Duration::seconds(7200));
        owner.check_idle_teams().await.unwrap();
        assert_eq!(owner.parts.state.teams().len(), 1, "{hold}");
        assert!(daemon.home.worktree_dir(&repo(), &task(1)).exists(), "{hold}");
        assert_eq!(daemon.notifications(), Vec::<String>::new(), "{hold}");
    }
}

#[tokio::test]
async fn refusal_retains_team_and_notifies_once_across_restart() {
    let daemon = Daemon::new(&idle_pair_state(), None);
    let (mut owner, sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7200));
    owner.check_idle_teams().await.unwrap();
    assert_eq!(owner.parts.state.teams().len(), 1);
    assert!(
        owner
            .parts
            .state
            .team(&team_id(0))
            .unwrap()
            .idle_watch()
            .is_some_and(|watch| watch.refusal.is_some())
    );
    let notices = daemon.notifications();
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains("branch"));
    owner.check_idle_teams().await.unwrap();
    drop(owner);
    drop(sinks);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.check_idle_teams().await.unwrap();
    assert_eq!(owner.parts.state.teams().len(), 1);
    assert_eq!(daemon.notifications(), notices);
}

/// Executes Git only in a disposable fixture, with deterministic commit dates.
fn git(path: &std::path::Path, seconds: u32, args: &[&str]) {
    let result = std::process::Command::new("git")
        .current_dir(path)
        .env("GIT_AUTHOR_DATE", at(seconds).to_string())
        .env("GIT_COMMITTER_DATE", at(seconds).to_string())
        .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.com"])
        .args(args)
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8(result.stderr).unwrap());
}

#[tokio::test]
async fn git_dates_survive_startup_and_changed_tips_reset_activity() {
    let daemon = Daemon::new(&idle_pair_state(), None);
    daemon.configure("[limits]\nidle_team_restarts = 0\n");
    files(&daemon);
    let path = daemon.home.worktree_dir(&repo(), &task(1));
    let repository = tempfile::tempdir().unwrap();
    git(repository.path(), 7000, &["init", "-q", "-b", "main"]);
    git(
        repository.path(),
        7000,
        &["commit", "--allow-empty", "-qm", "Recent work"],
    );
    std::fs::remove_dir_all(&path).unwrap();
    let initial = format!("agents/current/{}", task(1));
    git(
        repository.path(),
        7000,
        &["worktree", "add", "-qb", &initial, path.to_str().unwrap()],
    );
    agent_runtime::git::identity::capture(&daemon.home, &path).unwrap();
    let (mut owner, sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7200));
    owner.check_idle_teams().await.unwrap();
    assert_eq!(owner.parts.state.teams().len(), 1);
    assert_eq!(
        owner
            .parts
            .state
            .team(&team_id(0))
            .unwrap()
            .idle_watch()
            .unwrap()
            .last_activity,
        at(7000)
    );
    // A new branch containing an old-dated commit still counts when first observed.
    let branch = format!("agents/old/{}", task(2));
    git(&path, 0, &["checkout", "-qb", &branch]);
    git(&path, 0, &["commit", "--allow-empty", "-qm", "Imported work"]);
    git(&path, 0, &["checkout", "-q", &initial]);
    daemon.clock.advance(time::Duration::seconds(7000));
    owner.check_idle_teams().await.unwrap();
    assert_eq!(owner.parts.state.teams().len(), 1);
    assert_eq!(
        owner
            .parts
            .state
            .team(&team_id(0))
            .unwrap()
            .idle_watch()
            .unwrap()
            .last_activity,
        at(14200)
    );
    drop(owner);
    drop(sinks);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7199));
    owner.check_idle_teams().await.unwrap();
    assert_eq!(owner.parts.state.teams().len(), 1);
    daemon.clock.advance(time::Duration::seconds(1));
    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;
    assert_eq!(owner.parts.state.teams().len(), 0);
    assert!(!path.exists());
}

#[tokio::test]
async fn damaged_git_metadata_refuses_removal_and_reports_once() {
    let daemon = Daemon::new(&idle_pair_state(), None);
    files(&daemon);
    let path = daemon.home.worktree_dir(&repo(), &task(1));
    std::fs::write(path.join(".git"), "gitdir: /does-not-exist-fixture\n").unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7200));
    owner.check_idle_teams().await.unwrap();
    assert_eq!(owner.parts.state.teams().len(), 1);
    assert!(path.exists());
    assert_eq!(daemon.notifications().len(), 1);
    assert!(
        owner
            .parts
            .state
            .team(&team_id(0))
            .unwrap()
            .idle_watch()
            .unwrap()
            .heads
            .is_empty()
    );
    owner.check_idle_teams().await.unwrap();
    assert_eq!(daemon.notifications().len(), 1);
}

#[tokio::test]
async fn persisted_quota_hold_is_honored_until_its_recorded_reset() {
    let mut state = idle_pair_state();
    {
        let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Queued).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.begin_run(crate::fixtures::run(1), at(0), None).unwrap();
        member
            .end_run(
                at(1),
                agent_core::state::RunEnd::QuotaExhausted {
                    resets_at: Some(at(8000)),
                },
            )
            .unwrap();
        member.transition(TaskStatus::Waiting).unwrap();
    }
    let daemon = Daemon::new(&state, None);
    daemon.configure("[limits]\nidle_team_restarts = 0\n");
    files(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(8059));
    owner.check_idle_teams().await.unwrap();
    assert_eq!(owner.parts.state.teams().len(), 1);
    daemon.clock.advance(time::Duration::seconds(1));
    owner.check_idle_teams().await.unwrap();
    assert_eq!(owner.parts.state.teams().len(), 0);
}

#[tokio::test]
async fn accepted_external_delivery_preserves_an_idle_team() {
    use agent_core::ids::RoundId;
    use agent_core::state::ItemPhase;
    let mut state = sleeping(crate::fixtures::solo_state());
    let id = team_id(0);
    let round = RoundId::derive(&id, 1);
    let item = "1.1".parse().unwrap();
    {
        let mut team = state.team_mut(&id).unwrap();
        team.open_round(round.clone(), Some(item), at(1)).unwrap();
        team.advance_item(
            item,
            ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch: "agents/claude-1/task".parse().unwrap(),
            },
        )
        .unwrap();
        team.activate_split(
            agent_core::state::split::SplitPlan::new(
                item,
                ["First", "Second"]
                    .into_iter()
                    .map(|title| agent_core::state::split::PartDefinition {
                        title: title.into(),
                        delivers: "A useful document".into(),
                        checks: "Read it".into(),
                        depends_on: Vec::new(),
                    })
                    .collect(),
            )
            .unwrap(),
        )
        .unwrap();
        team.deliver_round_with_pr(&round, crate::fixtures::pr(99)).unwrap();
    }
    let daemon = Daemon::new(&state, None);
    files(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7200));
    owner.check_idle_teams().await.unwrap();
    assert_eq!(owner.parts.state.teams().len(), 1);
    assert!(daemon.home.worktree_dir(&repo(), &task(1)).exists());
    assert_eq!(daemon.notifications(), Vec::<String>::new());
}

#[tokio::test]
async fn idle_history_records_activity_and_refusal_once() {
    use agent_runtime::history::{DEFAULT_QUEUE, History, HistoryDb, Reader, Setup, TracingReporter};
    use std::sync::Arc;
    for removable in [true, false] {
        let daemon = Daemon::new(&idle_pair_state(), None);
        daemon.configure("[limits]\nidle_team_restarts = 0\n");
        if removable {
            files(&daemon);
        }
        let started = History::start(
            HistoryDb::open(
                &daemon.home.history_file(),
                agent_core::history::MaxTextBytes::default(),
            )
            .unwrap(),
            Setup {
                capacity: DEFAULT_QUEUE,
                reporter: Arc::new(TracingReporter),
            },
        )
        .unwrap();
        let (mut owner, _sinks) = daemon.bare_owner().await;
        owner.history = started.history.clone();
        daemon.clock.advance(time::Duration::seconds(7200));
        owner.check_idle_teams().await.unwrap();
        owner.check_idle_teams().await.unwrap();
        let records = Reader::open(&daemon.home.history_file())
            .unwrap()
            .daemon_logs()
            .unwrap();
        let decisions: Vec<_> = records
            .iter()
            .filter(|entry| {
                entry
                    .fields()
                    .get("decision")
                    .is_some_and(|value| value == "idle_removal")
            })
            .collect();
        assert_eq!(decisions.len(), if removable { 1 } else { 2 });
        assert_eq!(decisions[0].fields()["last_activity"], at(0).to_string());
        assert_eq!(decisions[0].fields()["outcome"], "attempt");
        assert_eq!(decisions[0].fields()["items"], serde_json::json!([]));
        assert_eq!(decisions[0].fields()["rounds"], serde_json::json!([]));
        assert!(decisions[0].fields()["branches"].is_array());
        if !removable {
            assert_eq!(decisions[1].fields()["outcome"], "refused");
            assert_eq!(daemon.notifications().len(), 1);
        }
        started.writer.close().unwrap();
    }
}

#[tokio::test]
async fn unavailable_history_refuses_idle_deletion_without_losing_files() {
    let daemon = Daemon::new(&idle_pair_state(), None);
    files(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.history = agent_runtime::history::History::unavailable(
        &std::io::Error::other("fixture history unavailable"),
        std::sync::Arc::new(agent_runtime::history::TracingReporter),
    );
    daemon.clock.advance(time::Duration::seconds(7200));
    owner.check_idle_teams().await.unwrap();
    assert_eq!(owner.parts.state.teams().len(), 1);
    assert!(daemon.home.worktree_dir(&repo(), &task(1)).exists());
    assert_eq!(daemon.notifications().len(), 1);
    assert!(daemon.notifications()[0].contains("history"));
    owner.check_idle_teams().await.unwrap();
    assert_eq!(daemon.notifications().len(), 1);
}

#[tokio::test]
async fn reviewer_worktree_commits_keep_the_team_alive() {
    let daemon = Daemon::new(&sleeping(super::super::fixture::reviewed_pair_state()), None);
    files(&daemon);
    let path = daemon.home.worktree_dir(&repo(), &task(3));
    crate::recorded_worktree::create_on_branch(
        &daemon.home,
        &path,
        "main",
        Some(crate::recorded_worktree::FIXTURE_COMMIT_DATE),
        "fixture\n",
    );
    git(&path, 7100, &["commit", "--allow-empty", "-qm", "Review work"]);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7200));
    owner.check_idle_teams().await.unwrap();
    assert_eq!(
        owner
            .parts
            .state
            .team(&team_id(0))
            .and_then(agent_core::state::Team::idle_watch)
            .map(|watch| watch.last_activity),
        Some(at(7100))
    );
    assert_eq!(daemon.notifications(), Vec::<String>::new());
}

#[path = "integration_tests.rs"]
mod integration;

#[tokio::test]
async fn provider_retry_queued_after_reset_survives_idle_scan_and_restart() {
    for end in [
        agent_core::state::RunEnd::QuotaExhausted {
            resets_at: Some(at(8000)),
        },
        agent_core::state::RunEnd::RateLimited,
    ] {
        let mut state = idle_pair_state();
        {
            let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
            member.transition(TaskStatus::Queued).unwrap();
            member.transition(TaskStatus::Running).unwrap();
            member.begin_run(crate::fixtures::run(1), at(0), None).unwrap();
            member.end_run(at(1), end).unwrap();
            member.transition(TaskStatus::Paused).unwrap();
        }
        let daemon = Daemon::new(&state, None);
        files(&daemon);
        let (mut owner, sinks) = daemon.bare_owner().await;
        owner.wakes.insert(task(1), at(8060));
        daemon.clock.advance(time::Duration::seconds(14400));
        owner.wake_due().await.unwrap();
        assert_eq!(
            owner.parts.state.find_task(&task(1)).unwrap().member.status(),
            TaskStatus::Queued
        );
        owner.check_idle_teams().await.unwrap();
        assert_eq!(owner.parts.state.teams().len(), 1);
        drop(owner);
        drop(sinks);
        let (mut owner, _sinks) = daemon.bare_owner().await;
        owner.check_idle_teams().await.unwrap();
        assert_eq!(owner.parts.state.teams().len(), 1);
        assert!(daemon.home.worktree_dir(&repo(), &task(1)).exists());
        assert_eq!(daemon.notifications(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn old_team_is_kept_until_the_current_daemon_has_run_for_the_idle_bound() {
    let daemon = Daemon::new(&idle_pair_state(), None);
    daemon.configure("[limits]\nidle_team_restarts = 0\n");
    files(&daemon);
    daemon.clock.advance(time::Duration::seconds(86400));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.check_idle_teams().await.unwrap();
    assert_eq!(owner.parts.state.teams().len(), 1, "downtime is not idleness");
    assert_eq!(
        owner
            .parts
            .state
            .team(&team_id(0))
            .unwrap()
            .idle_watch()
            .unwrap()
            .last_activity,
        at(0),
        "startup does not rewrite recorded activity"
    );
    daemon.clock.advance(time::Duration::seconds(7199));
    owner.check_idle_teams().await.unwrap();
    assert_eq!(owner.parts.state.teams().len(), 1);
    daemon.clock.advance(time::Duration::seconds(1));
    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;
    assert_eq!(owner.parts.state.teams().len(), 0);
    for n in [1, 2] {
        assert!(!daemon.home.worktree_dir(&repo(), &task(n)).exists());
    }
    assert_eq!(daemon.notifications().len(), 1);
}

#[tokio::test]
async fn queued_crew_and_reviewers_keep_the_team_alive_until_scheduled() {
    for queued in [1, 2, 3] {
        let mut state = sleeping(super::super::fixture::reviewed_pair_state());
        state
            .find_task_mut(&task(queued))
            .unwrap()
            .1
            .transition(TaskStatus::Queued)
            .unwrap();
        let daemon = Daemon::new(&state, None);
        files(&daemon);
        let (mut owner, _sinks) = daemon.bare_owner().await;
        daemon.clock.advance(time::Duration::days(1));

        owner.check_idle_teams().await.unwrap();

        assert_eq!(owner.parts.state.teams().len(), 1, "queued task {queued}");
        assert_eq!(
            owner.parts.state.find_task(&task(queued)).unwrap().member.status(),
            TaskStatus::Queued
        );
        assert!(daemon.home.worktree_dir(&repo(), &task(1)).exists());
        assert_eq!(daemon.notifications(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn refused_idle_removal_recovers_without_new_activity_on_a_later_scan() {
    for unavailable_history in [false, true] {
        let daemon = Daemon::new(&idle_pair_state(), None);
        daemon.configure("[limits]\nidle_team_restarts = 0\n");
        let (mut owner, _sinks) = daemon.bare_owner().await;
        let history = owner.history.clone();
        if unavailable_history {
            files(&daemon);
            owner.history = agent_runtime::history::History::unavailable(
                &std::io::Error::other("fixture history unavailable"),
                std::sync::Arc::new(agent_runtime::history::TracingReporter),
            );
        }
        daemon.clock.advance(time::Duration::seconds(7200));
        owner.check_idle_teams().await.unwrap();
        let refused = daemon.state();
        assert!(
            refused
                .team(&team_id(0))
                .unwrap()
                .idle_watch()
                .unwrap()
                .refusal
                .is_some()
        );
        let notices = daemon.notifications();
        assert_eq!(notices.len(), 1);
        // Repeated failures remain safe and do not send another notification.
        daemon.clock.advance(time::Duration::seconds(60));
        owner.check_idle_teams().await.unwrap();
        assert_eq!(owner.parts.state.teams().len(), 1);
        assert_eq!(daemon.notifications(), notices);
        if unavailable_history {
            owner.history = history;
        } else {
            files(&daemon);
        }
        // Retry attempts are bounded by the ordinary one-minute scan interval.
        daemon.clock.advance(time::Duration::seconds(59));
        owner.check_idle_teams().await.unwrap();
        assert_eq!(owner.parts.state.teams().len(), 1);
        daemon.clock.advance(time::Duration::seconds(1));
        owner.check_idle_teams().await.unwrap();
        finish_disk_jobs(&mut owner).await;
        assert_eq!(
            owner.parts.state.teams().len(),
            0,
            "history unavailable: {unavailable_history}"
        );
        assert_eq!(daemon.state().teams().len(), 0);
        assert_eq!(daemon.notifications().len(), 2);
        assert_eq!(daemon.notifications()[0], notices[0]);
        for n in [1, 2] {
            assert!(!daemon.home.worktree_dir(&repo(), &task(n)).exists());
        }
    }
}

#[tokio::test]
async fn persisted_idle_refusal_does_not_prevent_removal_after_restart() {
    let daemon = Daemon::new(&idle_pair_state(), None);
    daemon.configure("[limits]\nidle_team_restarts = 0\n");
    let (mut owner, sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7200));
    owner.check_idle_teams().await.unwrap();
    let notices = daemon.notifications();
    assert_eq!(notices.len(), 1);
    drop(owner);
    drop(sinks);
    files(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    assert!(
        owner
            .parts
            .state
            .team(&team_id(0))
            .unwrap()
            .idle_watch()
            .unwrap()
            .refusal
            .is_some()
    );
    owner.check_idle_teams().await.unwrap();
    assert_eq!(owner.parts.state.teams().len(), 1);
    assert_eq!(daemon.notifications(), notices);
    daemon.clock.advance(time::Duration::seconds(7200));
    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;
    assert_eq!(owner.parts.state.teams().len(), 0);
    assert_eq!(daemon.state().teams().len(), 0);
    assert_eq!(daemon.notifications().len(), 2);
    assert_eq!(daemon.notifications()[0], notices[0]);
}

/// A state of `count` solo idle teams of one member each: team `n` was created `count - 1 - n` seconds after the
/// daemon's start, so the highest-numbered team is the idlest and the state's insertion order is not the idle order.
fn idle_solo_teams(count: u32) -> agent_core::state::State {
    use agent_core::state::{Crew, Member, MergeMode, State, TaskListText, Team};
    let mut state = State::new();
    for n in 0..count {
        let crew = Crew::solo(Member::new(task(n + 1), crate::fixtures::normal("claude-1"))).unwrap();
        let team = Team::new(
            team_id(n),
            repo(),
            at(count - 1 - n),
            MergeMode::Autopilot,
            TaskListText::new(crate::fixtures::LIST.to_owned()).unwrap(),
            crew,
        );
        state.insert_team(team).unwrap();
    }
    // A queued member holds its team; end the initial work so the teams are idle rather than waiting to start.
    for n in 1..=count {
        if let Some((_, mut member)) = state.find_task_mut(&task(n)) {
            member.transition(TaskStatus::Running).unwrap();
            member.transition(TaskStatus::Waiting).unwrap();
        }
    }
    state
}

/// A plain worktree directory for task `n` of [`idle_solo_teams`], without a Git repository.
fn idle_worktree(daemon: &Daemon, n: u32) {
    let path = daemon.home.worktree_dir(&repo(), &task(n));
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("draft.txt"), "work").unwrap();
}

#[tokio::test]
async fn one_scan_removes_at_most_three_teams_idlest_first() {
    let daemon = Daemon::new(&idle_solo_teams(8), None);
    for n in 1..=8 {
        idle_worktree(&daemon, n);
    }
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7300));

    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;
    let remaining: Vec<_> = owner.parts.state.teams().iter().map(|team| team.id().clone()).collect();
    assert_eq!(
        remaining,
        [0u32, 1, 2, 3, 4].into_iter().map(team_id).collect::<Vec<_>>()
    );
    for removed in [7u32, 6, 5] {
        assert!(
            !daemon.home.worktree_dir(&repo(), &task(removed + 1)).exists(),
            "team {removed} is gone"
        );
    }
    assert_eq!(daemon.notifications().len(), 3);

    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;
    let remaining: Vec<_> = owner.parts.state.teams().iter().map(|team| team.id().clone()).collect();
    assert_eq!(remaining, [0u32, 1].into_iter().map(team_id).collect::<Vec<_>>());
    for removed in [4u32, 3, 2] {
        assert!(
            !daemon.home.worktree_dir(&repo(), &task(removed + 1)).exists(),
            "team {removed} is gone"
        );
    }
    assert_eq!(daemon.notifications().len(), 6);

    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;
    assert_eq!(owner.parts.state.teams().len(), 0);
    for removed in [1u32, 0] {
        assert!(
            !daemon.home.worktree_dir(&repo(), &task(removed + 1)).exists(),
            "team {removed} is gone"
        );
    }
    assert_eq!(daemon.state().teams().len(), 0);
    assert_eq!(daemon.notifications().len(), 8);
}

#[tokio::test]
async fn two_due_teams_are_both_removed_in_one_scan() {
    let daemon = Daemon::new(&idle_solo_teams(2), None);
    for n in 1..=2 {
        idle_worktree(&daemon, n);
    }
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7300));

    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;

    assert_eq!(owner.parts.state.teams().len(), 0);
    assert_eq!(daemon.notifications().len(), 2);
}

#[tokio::test]
async fn a_refused_removal_counts_against_the_scan_cap() {
    // The idlest team (team 3, task 4) has no worktree on disk, so its removal is refused. The refusal still counts
    // as one of the three attempts, so the newest of the four due teams waits for the next scan.
    let daemon = Daemon::new(&idle_solo_teams(4), None);
    for n in 1..=3 {
        idle_worktree(&daemon, n);
    }
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7300));

    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;
    let remaining: Vec<_> = owner.parts.state.teams().iter().map(|team| team.id().clone()).collect();
    assert_eq!(remaining, [0u32, 3].into_iter().map(team_id).collect::<Vec<_>>());
    assert!(daemon.home.worktree_dir(&repo(), &task(1)).exists());
    assert!(!daemon.home.worktree_dir(&repo(), &task(2)).exists());
    assert!(!daemon.home.worktree_dir(&repo(), &task(3)).exists());
    assert_eq!(daemon.notifications().len(), 3);

    // The refused idlest team is not retried within the minute, so the next scan reaches the team the cap left.
    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;
    assert_eq!(owner.parts.state.teams().len(), 1);
    assert!(owner.parts.state.team(&team_id(3)).is_some());
    assert!(!daemon.home.worktree_dir(&repo(), &task(1)).exists());
    assert_eq!(daemon.notifications().len(), 4);
}

#[tokio::test]
async fn every_team_is_observed_even_when_the_cap_defers_its_removal() {
    let daemon = Daemon::new(&idle_solo_teams(8), None);
    for n in 1..=8 {
        idle_worktree(&daemon, n);
    }
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7300));

    // The teams start unobserved; the scan observes all eight although it removes only the three idlest.
    assert!(owner.parts.state.teams().iter().all(|team| team.idle_watch().is_none()));
    owner.check_idle_teams().await.unwrap();

    for n in 0..5u32 {
        let watched = owner
            .parts
            .state
            .team(&team_id(n))
            .and_then(agent_core::state::Team::idle_watch);
        assert!(watched.is_some(), "team {n} was observed in this scan");
    }
    // The observation of a deferred team is persisted, not only held in memory.
    let saved = daemon.state();
    let persisted = saved.team(&team_id(0)).and_then(agent_core::state::Team::idle_watch);
    assert!(persisted.is_some(), "team 0's observation was saved");
}

#[tokio::test]
async fn each_removed_team_gets_exactly_one_notice_naming_it() {
    let daemon = Daemon::new(&idle_solo_teams(8), None);
    for n in 1..=8 {
        idle_worktree(&daemon, n);
    }
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7300));

    // Each scan removes the three idlest due teams then the rest; every removal writes one notice naming its team.
    let mut removed: Vec<u32> = Vec::new();
    for batch in [vec![7u32, 6, 5], vec![4, 3, 2], vec![1, 0]] {
        owner.check_idle_teams().await.unwrap();
        finish_disk_jobs(&mut owner).await;
        removed.extend(batch);
        let notices = daemon.notifications();
        assert_eq!(notices.len(), removed.len());
        for n in 0..8u32 {
            let id = team_id(n).to_string();
            let named = notices.iter().filter(|text| text.contains(&id)).count();
            if removed.contains(&n) {
                assert_eq!(named, 1, "team {n} has exactly one notice");
            } else {
                assert_eq!(named, 0, "team {n} has no notice before its removal");
            }
        }
    }
    assert_eq!(owner.parts.state.teams().len(), 0);
    assert_eq!(daemon.notifications().len(), 8);
}

#[tokio::test]
async fn minute_scans_reach_untried_teams_despite_three_older_refusals() {
    let daemon = Daemon::new(&idle_solo_teams(4), None);
    idle_worktree(&daemon, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7300));

    for _ in 0..5 {
        owner.check_idle_teams().await.unwrap();
        finish_disk_jobs(&mut owner).await;
        daemon.clock.advance(time::Duration::seconds(60));
    }

    let remaining: Vec<_> = owner.parts.state.teams().iter().map(|team| team.id().clone()).collect();
    assert_eq!(remaining, [1u32, 2, 3].into_iter().map(team_id).collect::<Vec<_>>());
    assert!(!daemon.home.worktree_dir(&repo(), &task(1)).exists());
    assert_eq!(daemon.notifications().len(), 4);
}

#[tokio::test]
async fn persisted_refusals_leave_a_slot_for_an_untried_team() {
    let mut state = idle_solo_teams(4);
    for n in 1..=3 {
        let mut team = state.team_mut(&team_id(n)).unwrap();
        let mut watch =
            agent_core::state::IdleWatch::observe(None, team.created_at(), at(0), std::collections::BTreeMap::new());
        watch.refusal = Some("no worktree survives to reach its local branches".to_owned());
        team.record_idle_watch(watch);
    }
    let daemon = Daemon::new(&state, None);
    idle_worktree(&daemon, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7300));
    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;

    let remaining: Vec<_> = owner.parts.state.teams().iter().map(|team| team.id().clone()).collect();
    assert_eq!(remaining, [1u32, 2, 3].into_iter().map(team_id).collect::<Vec<_>>());
    assert!(!daemon.home.worktree_dir(&repo(), &task(1)).exists());
    assert_eq!(daemon.notifications().len(), 1);
}

#[tokio::test]
async fn minute_scans_retry_every_team_when_four_removals_keep_being_refused() {
    let daemon = Daemon::new(&idle_solo_teams(4), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7300));

    for _ in 0..2 {
        owner.check_idle_teams().await.unwrap();
        daemon.clock.advance(time::Duration::seconds(60));
    }
    let first_attempts = owner.idle_attempts.clone();
    assert_eq!(first_attempts.len(), 4);

    for _ in 0..2 {
        owner.check_idle_teams().await.unwrap();
        daemon.clock.advance(time::Duration::seconds(60));
    }

    for (team, first_attempt) in first_attempts {
        assert!(
            owner.idle_attempts.get(&team).unwrap() > &first_attempt,
            "{team} must be retried after every team has had its first attempt"
        );
    }
    assert_eq!(owner.parts.state.teams().len(), 4);
    assert_eq!(daemon.notifications().len(), 4);
}

/// Waits until `path` is gone; the removal of a task's warm build runs in the background.
async fn wait_until_gone(path: &std::path::Path) {
    for _ in 0..500 {
        if !path.exists() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("{} still exists", path.display());
}

#[tokio::test]
async fn a_task_that_ends_loses_its_warm_check_build() {
    for status in [TaskStatus::Done, TaskStatus::Stopped, TaskStatus::Failed] {
        let state = idle_pair_state();
        let daemon = Daemon::new(&state, None);
        let warm = daemon.home.check_build_dir(&task(1));
        let locked = warm.join("target/locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("file"), "built").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        let (mut owner, _sinks) = daemon.bare_owner().await;
        let mut events = Vec::new();
        if status == TaskStatus::Failed {
            // A waiting task fails only from a run: it is queued, then running.
            let (_, mut member) = owner.member_mut(&task(1)).unwrap();
            member.transition(TaskStatus::Queued).unwrap();
            member.transition(TaskStatus::Running).unwrap();
        }

        owner.move_to(&task(1), &team_id(0), status, &mut events).unwrap();

        wait_until_gone(&warm).await;
    }
}

#[tokio::test]
async fn a_paused_task_keeps_its_warm_check_build() {
    let state = idle_pair_state();
    let daemon = Daemon::new(&state, None);
    let warm = daemon.home.check_build_dir(&task(1));
    std::fs::create_dir_all(warm.join("target")).unwrap();
    std::fs::write(warm.join("target/kept"), "built").unwrap();
    // The other task ends, and its build is removed in the background: waiting for that removal shows that the
    // removal ran, so the paused task's build must survive it.
    let ended = daemon.home.check_build_dir(&task(2));
    std::fs::create_dir_all(ended.join("target")).unwrap();
    std::fs::write(ended.join("target/gone"), "built").unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut events = Vec::new();

    owner
        .move_to(&task(1), &team_id(0), TaskStatus::Paused, &mut events)
        .unwrap();
    owner
        .move_to(&task(2), &team_id(0), TaskStatus::Stopped, &mut events)
        .unwrap();
    for _ in 0..500 {
        if !ended.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!ended.exists());

    assert!(warm.join("target/kept").is_file());
}

use std::os::unix::fs::PermissionsExt as _;

#[tokio::test]
async fn a_task_that_fails_at_a_git_boundary_loses_its_warm_check_build() {
    let state = idle_pair_state();
    let daemon = Daemon::new(&state, None);
    let warm = daemon.home.check_build_dir(&task(1));
    std::fs::create_dir_all(warm.join("target")).unwrap();
    std::fs::write(warm.join("target/built"), "built").unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let refusal = agent_runtime::git::task::TaskGitRefusal {
        task: task(1),
        worktree: agent_core::config::AbsolutePath::from_str(
            daemon.home.worktree_dir(&repo(), &task(1)).to_str().unwrap(),
        )
        .unwrap(),
        issue: agent_runtime::git::task::TaskGitIssue::Inspect,
        detail: "the protected record cannot be read".to_owned(),
    };

    owner.fail_task_git_boundary(&refusal).await.unwrap();

    wait_until_gone(&warm).await;
}

use std::str::FromStr as _;

/// The ended marker that goes with the warm build directory `warm`, as the runtime writes it.
fn ended_marker_of(warm: &std::path::Path) -> std::path::PathBuf {
    let name = warm.file_name().unwrap().to_str().unwrap();
    warm.with_file_name(format!("{name}.ended"))
}

#[tokio::test]
async fn a_resume_right_after_an_end_leaves_no_ended_marker() {
    let state = idle_pair_state();
    let daemon = Daemon::new(&state, None);
    let warm = daemon.home.check_build_dir(&task(1));
    std::fs::create_dir_all(warm.join("target")).unwrap();
    std::fs::write(warm.join("target/built"), "built").unwrap();
    let marker = ended_marker_of(&warm);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut events = Vec::new();

    // The task is resumed before the end has finished: the resume must not overtake the end, or the marker that the
    // end writes stays behind for a task that runs again.
    owner
        .move_to(&task(1), &team_id(0), TaskStatus::Stopped, &mut events)
        .unwrap();
    owner
        .move_to(&task(1), &team_id(0), TaskStatus::Queued, &mut events)
        .unwrap();

    // The operations of the task run one after another: the last one is the handle that finishes last.
    if let Some(operations) = owner.check_build_ops.remove(&task(1)) {
        operations.await.unwrap();
    }
    assert!(!marker.exists(), "the resumed task keeps an ended marker");
}

#[tokio::test]
async fn a_resumed_task_clears_its_ended_marker() {
    let state = idle_pair_state();
    let daemon = Daemon::new(&state, None);
    let warm = daemon.home.check_build_dir(&task(1));
    std::fs::create_dir_all(warm.join("target")).unwrap();
    std::fs::write(warm.join("target/built"), "built").unwrap();
    let marker = ended_marker_of(&warm);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let mut events = Vec::new();

    owner
        .move_to(&task(1), &team_id(0), TaskStatus::Stopped, &mut events)
        .unwrap();
    // The end removes the build and leaves its marker, which a check still holding the build would act on.
    wait_until_gone(&warm).await;
    assert!(marker.is_file(), "the ended task keeps its marker");

    owner
        .move_to(&task(1), &team_id(0), TaskStatus::Queued, &mut events)
        .unwrap();

    // The operations of the task run one after another: the last one is the handle that finishes last.
    if let Some(operations) = owner.check_build_ops.remove(&task(1)) {
        operations.await.unwrap();
    }
    assert!(!marker.exists(), "the resumed task keeps its ended marker");
}

#[tokio::test]
async fn a_held_team_is_not_observed_through_git() {
    let mut state = idle_pair_state();
    state
        .find_task_mut(&task(2))
        .unwrap()
        .1
        .transition(TaskStatus::Paused)
        .unwrap();
    let daemon = Daemon::new(&state, None);
    files(&daemon);
    let path = daemon.home.worktree_dir(&repo(), &task(1));
    std::fs::write(path.join(".git"), "gitdir: /does-not-exist-fixture\n").unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7200));
    owner.check_idle_teams().await.unwrap();
    assert_eq!(owner.parts.state.teams().len(), 1);
    assert_eq!(daemon.notifications().len(), 0);
    assert!(owner.parts.state.team(&team_id(0)).unwrap().idle_watch().is_none());
}

#[tokio::test]
async fn a_held_team_keeps_its_previous_heads() {
    let daemon = Daemon::new(&idle_pair_state(), None);
    daemon.configure("[limits]\nidle_team_restarts = 0\n");
    files(&daemon);
    let path = daemon.home.worktree_dir(&repo(), &task(1));
    let repository = tempfile::tempdir().unwrap();
    git(repository.path(), 7000, &["init", "-q", "-b", "main"]);
    git(
        repository.path(),
        7000,
        &["commit", "--allow-empty", "-qm", "Recent work"],
    );
    std::fs::remove_dir_all(&path).unwrap();
    let initial = format!("agents/current/{}", task(1));
    git(
        repository.path(),
        7000,
        &["worktree", "add", "-qb", &initial, path.to_str().unwrap()],
    );
    agent_runtime::git::identity::capture(&daemon.home, &path).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7200));
    owner.check_idle_teams().await.unwrap();
    let (observed_heads, observed_activity) = {
        let watch = owner.parts.state.team(&team_id(0)).unwrap().idle_watch().unwrap();
        assert!(!watch.heads.is_empty());
        (watch.heads.clone(), watch.last_activity)
    };

    owner
        .parts
        .state
        .find_task_mut(&task(1))
        .unwrap()
        .1
        .transition(TaskStatus::Paused)
        .unwrap();
    git(&path, 7100, &["commit", "--allow-empty", "-qm", "Work while paused"]);
    daemon.clock.advance(time::Duration::seconds(100));
    owner.check_idle_teams().await.unwrap();
    {
        let watch = owner.parts.state.team(&team_id(0)).unwrap().idle_watch().unwrap();
        assert_eq!(watch.heads, observed_heads);
        assert_eq!(watch.last_activity, observed_activity);
    }

    {
        let (_, mut member) = owner.parts.state.find_task_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Queued).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.transition(TaskStatus::Waiting).unwrap();
    }
    daemon.clock.advance(time::Duration::seconds(100));
    owner.check_idle_teams().await.unwrap();
    let watch = owner.parts.state.team(&team_id(0)).unwrap().idle_watch().unwrap();
    assert_ne!(watch.heads, observed_heads);
    assert_eq!(watch.last_activity, at(7400));
}

#[tokio::test]
async fn a_team_whose_member_the_harness_stopped_is_removed_when_idle() {
    use agent_core::state::{IdleCause, StopCause};
    let mut state = idle_pair_state();
    {
        let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Stopped).unwrap();
        member.set_idle(Some(IdleCause::Stopped(StopCause::OutsideRound)));
    }
    let daemon = Daemon::new(&state, None);
    files(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7200));

    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;

    assert_eq!(owner.parts.state.teams().len(), 0);
    for n in [1, 2] {
        assert!(!daemon.home.worktree_dir(&repo(), &task(n)).exists());
    }
    assert_eq!(daemon.notifications().len(), 1);
}

#[tokio::test]
async fn a_member_the_human_stopped_still_keeps_the_team() {
    use agent_core::state::{IdleCause, StopCause};
    let mut state = idle_pair_state();
    {
        let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Stopped).unwrap();
        member.set_idle(Some(IdleCause::Stopped(StopCause::Human)));
    }
    let daemon = Daemon::new(&state, None);
    files(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7200));

    owner.check_idle_teams().await.unwrap();

    assert_eq!(owner.parts.state.teams().len(), 1);
    assert!(daemon.home.worktree_dir(&repo(), &task(1)).exists());
    assert_eq!(daemon.notifications(), Vec::<String>::new());
}

#[tokio::test]
async fn a_member_the_harness_stopped_keeps_a_team_with_an_open_round() {
    use agent_core::ids::RoundId;
    use agent_core::state::{IdleCause, StopCause};
    let mut state = idle_pair_state();
    {
        let mut team = state.team_mut(&team_id(0)).unwrap();
        team.open_round(RoundId::derive(&team_id(0), 1), None, at(0)).unwrap();
    }
    {
        let (_, mut member) = state.find_task_mut(&task(1)).unwrap();
        member.transition(TaskStatus::Stopped).unwrap();
        member.set_idle(Some(IdleCause::Stopped(StopCause::OutsideRound)));
    }
    let daemon = Daemon::new(&state, None);
    files(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7200));

    owner.check_idle_teams().await.unwrap();

    assert_eq!(owner.parts.state.teams().len(), 1);
    assert!(daemon.home.worktree_dir(&repo(), &task(1)).exists());
    assert_eq!(daemon.notifications(), Vec::<String>::new());
}

#[tokio::test]
async fn an_idle_removal_returns_before_its_files_are_deleted() {
    use tracing::instrument::WithSubscriber;

    let daemon = Daemon::new(&idle_pair_state(), None);
    daemon.configure("[limits]\nidle_team_restarts = 0\n");
    files(&daemon);
    let build = daemon.home.check_build_dir(&task(1));
    std::fs::create_dir_all(&build).unwrap();
    std::fs::write(build.join("artifact.bin"), "built\n").unwrap();
    let (started, dispatch, history_path) = history_capture(&daemon, "idle-removal-history.db");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7200));

    owner.check_idle_teams().with_subscriber(dispatch).await.unwrap();
    started.writer.close().unwrap();
    let rows = agent_runtime::history::Reader::open(&history_path)
        .unwrap()
        .daemon_logs()
        .unwrap();
    let removed: Vec<_> = rows
        .iter()
        .filter(|row| row.event().as_str() == "team_removed")
        .collect();
    assert!(
        removed.is_empty(),
        "no team_removed record before the deletion: {removed:?}"
    );

    // The team is out of the state, but the scan hands the sizes and the deletion to a background job, so the owner
    // is free to answer before the files go.
    assert_eq!(owner.parts.state.teams().len(), 0);
    assert_eq!(daemon.state().teams().len(), 0);
    assert!(!owner.disk_jobs.is_empty(), "the scan leaves the removal job pending");
    for n in [1, 2] {
        assert!(
            owner.pending_removals.contains(&task(n)),
            "task {n} counts as pending while its files are deleted"
        );
        assert!(
            daemon.home.worktree_dir(&repo(), &task(n)).exists(),
            "worktree of task {n} waits for the removal job"
        );
    }
    assert!(build.exists(), "the check build directory waits for the removal job");
    assert_eq!(
        daemon.notifications(),
        Vec::<String>::new(),
        "the removal notice waits for the files to go"
    );
}

#[tokio::test]
async fn the_removal_job_deletes_the_files_and_then_reports_the_team_removed() {
    use tracing::instrument::WithSubscriber;

    let daemon = Daemon::new(&idle_pair_state(), None);
    daemon.configure("[limits]\nidle_team_restarts = 0\n");
    files(&daemon);
    // Task 1 has a real Git worktree on the branch the team names; task 2 keeps the plain directory of `files`.
    let (repository, branch) = team_git_worktree(&daemon);
    let path = daemon.home.worktree_dir(&repo(), &task(1));
    std::fs::write(path.join("kept.txt"), "work\n").unwrap();
    // The task directory, the records directory and the check build directory of task 1.
    let task_dir = daemon.home.task_dir(&task(1));
    std::fs::create_dir_all(&task_dir).unwrap();
    std::fs::write(task_dir.join("run.log"), "a run\n").unwrap();
    let records = daemon.home.records_dir(&task(1));
    std::fs::create_dir_all(&records).unwrap();
    std::fs::write(records.join("records.json"), "{}\n").unwrap();
    let build = daemon.home.check_build_dir(&task(1));
    std::fs::create_dir_all(&build).unwrap();
    std::fs::write(build.join("artifact.bin"), "built\n").unwrap();
    let (started, dispatch, history_path) = history_capture(&daemon, "idle-job-history.db");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7200));

    owner
        .check_idle_teams()
        .with_subscriber(dispatch.clone())
        .await
        .unwrap();
    assert!(path.exists(), "the scan hands the deletion to the job");
    assert_eq!(daemon.notifications(), Vec::<String>::new());

    // The owner's loop takes the job back when it ends; this is that step.
    finish_disk_jobs(&mut owner).with_subscriber(dispatch).await;
    started.writer.close().unwrap();

    for n in [1, 2] {
        assert!(
            !daemon.home.worktree_dir(&repo(), &task(n)).exists(),
            "the removal job deleted worktree {n}"
        );
        assert!(
            !owner.pending_removals.contains(&task(n)),
            "the ended removal frees task {n} again"
        );
    }
    assert!(!task_dir.exists(), "the removal job deleted the task directory");
    assert!(!records.exists(), "the removal job deleted the records directory");
    assert!(!build.exists(), "the removal job deleted the check build directory");
    let listed = std::process::Command::new("git")
        .current_dir(repository.path())
        .args(["branch", "--list", branch.as_str()])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(listed.stdout).unwrap().trim(),
        "",
        "the removal job deleted the team branch"
    );
    let rows = agent_runtime::history::Reader::open(&history_path)
        .unwrap()
        .daemon_logs()
        .unwrap();
    let removed: Vec<_> = rows
        .iter()
        .filter(|row| row.event().as_str() == "team_removed")
        .collect();
    assert_eq!(removed.len(), 1, "the removal is logged once: {rows:?}");
    assert!(
        removed[0]
            .fields()
            .get("freed_bytes")
            .and_then(serde_json::Value::as_u64)
            .is_some_and(|bytes| bytes > 0),
        "the removal counts the bytes it deleted: {:?}",
        removed[0].fields()
    );
    let notices = daemon.notifications();
    assert_eq!(notices.len(), 1);
    assert!(
        notices[0].contains(&team_id(0).to_string()),
        "the notice names the team"
    );
    assert!(notices[0].contains("idle"), "the notice names the reason");
}

#[tokio::test]
async fn a_failed_bundle_still_refuses_the_idle_removal_inline() {
    let daemon = Daemon::new(&idle_pair_state(), None);
    daemon.configure("[limits]\nidle_team_restarts = 0\n");
    files(&daemon);
    let path = daemon.home.worktree_dir(&repo(), &task(1));
    let repository = tempfile::tempdir().unwrap();
    git(repository.path(), 7000, &["init", "-q", "-b", "main"]);
    git(
        repository.path(),
        7000,
        &["commit", "--allow-empty", "-qm", "Base work"],
    );
    std::fs::remove_dir_all(&path).unwrap();
    let branch = format!("agents/current/{}", task(1));
    git(
        repository.path(),
        7000,
        &["worktree", "add", "-qb", &branch, path.to_str().unwrap(), "main"],
    );
    agent_runtime::git::identity::capture(&daemon.home, &path).unwrap();
    // A commit the base branch does not have makes the removal write a bundle; it is dated at the daemon's start so
    // the team stays idle.
    git(&path, 0, &["commit", "--allow-empty", "-qm", "Unmerged work"]);
    // A file where the directory of the bundles must be makes the bundle impossible to write.
    std::fs::write(daemon.home.root().join("removed"), "not a directory\n").unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7200));

    owner.check_idle_teams().await.unwrap();

    assert_eq!(owner.parts.state.teams().len(), 1, "the refusal keeps the team");
    assert!(path.exists(), "the refusal touches no file");
    assert!(!owner.pending_removals.contains(&task(1)), "the refusal starts no job");
    assert!(owner.disk_jobs.is_empty(), "the refusal leaves no disk job pending");
    let persisted = daemon.state();
    assert!(
        persisted
            .team(&team_id(0))
            .unwrap()
            .idle_watch()
            .unwrap()
            .refusal
            .is_some(),
        "the refusal is recorded in the persisted state"
    );
    let notices = daemon.notifications();
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains("bundle"), "the notice names the bundle failure");
}

#[tokio::test]
async fn the_human_remove_still_replies_with_the_freed_bytes() {
    let daemon = Daemon::new(&idle_pair_state(), None);
    files(&daemon);
    let mut expected = 0;
    for n in [1, 2] {
        expected += agent_runtime::disk::directory_size(&daemon.home.worktree_dir(&repo(), &task(n))).unwrap();
    }
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let removal = owner
        .remove_request(
            &Client::Cli,
            RemoveRequest {
                team: team_id(0),
                force: false,
            },
        )
        .await
        .unwrap()
        .unwrap();

    assert_eq!(
        removal.freed_bytes, expected,
        "the human reply counts the bytes it deleted"
    );
    for n in [1, 2] {
        assert!(!daemon.home.worktree_dir(&repo(), &task(n)).exists());
    }
    assert_eq!(daemon.notifications().len(), 1);
}

#[tokio::test]
async fn pending_acceptance_on_an_unfinished_team_still_removes_it_as_idle() {
    let mut state = idle_pair_state();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .record_acceptance(agent_core::state::Acceptance::Pending);
    let daemon = Daemon::new(&state, None);
    daemon.configure("[limits]\nidle_team_restarts = 0\n");
    files(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7200));
    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;
    assert_eq!(owner.parts.state.teams().len(), 0);
    assert_eq!(daemon.state().teams().len(), 0);
    assert!(!daemon.home.worktree_dir(&repo(), &task(1)).exists());
}

/// The standard output of git, trimmed, with the fixture date.
fn git_output(path: &std::path::Path, seconds: u32, args: &[&str]) -> String {
    let result = std::process::Command::new("git")
        .current_dir(path)
        .env("GIT_AUTHOR_DATE", at(seconds).to_string())
        .env("GIT_COMMITTER_DATE", at(seconds).to_string())
        .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.com"])
        .args(args)
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8(result.stderr).unwrap());
    String::from_utf8(result.stdout).unwrap().trim().to_owned()
}

/// A one-item team whose item and completed round carry the squash receipt.
fn squash_merged_state(head: &str, commit: &str) -> State {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("claude-1")),
        members: vec![Member::new(task(2), normal("claude-2"))],
        workers: vec![],
    })
    .unwrap();
    let mut team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("1. Squash work\n[ ] 1.1 The item\n    Do it.\n".to_owned()).unwrap(),
        crew,
    );
    let item: ItemId = "1.1".parse().unwrap();
    let round: RoundId = "round-20261111-153001-q1w2".parse().unwrap();
    let branch: BranchName = "agents/claude-1/item-1-1".parse().unwrap();
    let pr = PullRequest {
        number: PrNumber::new(std::num::NonZeroU32::new(1).unwrap()),
        branch: branch.clone(),
        opened_at: at(10),
    };
    team.open_round(round.clone(), Some(item), at(1)).unwrap();
    {
        let mut handle = team.item_mut(item).unwrap();
        handle
            .advance(ItemPhase::InProgress {
                assignee: "claude-1".parse().unwrap(),
                branch,
            })
            .unwrap();
        handle
            .advance(ItemPhase::InReview {
                pr: pr.clone(),
                reviews: Vec::new(),
            })
            .unwrap();
        handle.complete_merged_by_human(&pr, at(20)).unwrap();
        handle
            .record_merge(&head.parse().unwrap(), Some(&commit.parse().unwrap()))
            .unwrap();
    }
    team.close_round(&round, at(21), RoundEnd::Merged).unwrap();
    let mut state = State::new();
    state.insert_team(team).unwrap();
    state
}

/// The branch of the member of `task_number` in `state`.
fn branch_of(state: &State, task_number: u32) -> BranchName {
    let TaskRef { team, member, .. } = state.find_task(&task(task_number)).unwrap();
    super::super::start::work_branch(team, member).unwrap()
}

#[tokio::test]
async fn removing_a_squash_merged_team_bundles_nothing() {
    let scratch = idle_pair_state();
    let daemon = Daemon::new(&scratch, None);
    daemon.configure("[limits]\nidle_team_restarts = 0\n");
    let repository = tempfile::tempdir().unwrap();
    git(repository.path(), 0, &["init", "-q", "-b", "main"]);
    git(repository.path(), 0, &["commit", "--allow-empty", "-qm", "Base work"]);
    let first_branch = branch_of(&scratch, 1);
    let second_branch = branch_of(&scratch, 2);
    let first_dir = daemon.home.worktree_dir(&repo(), &task(1));
    let second_dir = daemon.home.worktree_dir(&repo(), &task(2));
    std::fs::create_dir_all(first_dir.parent().unwrap()).unwrap();
    git(
        repository.path(),
        0,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            first_branch.as_str(),
            first_dir.to_str().unwrap(),
            "main",
        ],
    );
    git(
        repository.path(),
        0,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            second_branch.as_str(),
            second_dir.to_str().unwrap(),
            "main",
        ],
    );
    agent_runtime::git::identity::capture(&daemon.home, &first_dir).unwrap();
    agent_runtime::git::identity::capture(&daemon.home, &second_dir).unwrap();
    std::fs::write(first_dir.join("work.txt"), "squashed\n").unwrap();
    git(&first_dir, 0, &["add", "work.txt"]);
    git(&first_dir, 0, &["commit", "-q", "-m", "squashed work"]);
    let head = git_output(&first_dir, 0, &["rev-parse", "HEAD"]);
    git(repository.path(), 0, &["merge", "--squash", first_branch.as_str()]);
    git(repository.path(), 0, &["commit", "-q", "-m", "Squashed work (#1)"]);
    let commit = git_output(repository.path(), 0, &["rev-parse", "HEAD"]);
    for number in [1, 2] {
        let dir = daemon.home.task_dir(&task(number));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("run.log"), "a run\n").unwrap();
    }
    let state = sleeping(squash_merged_state(&head, &commit));
    std::fs::write(daemon.home.state_file(), state.to_json().unwrap()).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    daemon.clock.advance(time::Duration::seconds(7200));

    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;

    assert_eq!(owner.parts.state.teams().len(), 0);
    assert!(!daemon.home.removed_bundle(&team_id(0)).exists());
    for number in [1, 2] {
        assert!(!daemon.home.worktree_dir(&repo(), &task(number)).exists());
    }
    let notices = daemon.notifications();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("Bundle: none"), "{notices:?}");
    assert!(
        notices[0].contains("all work is merged into the base branch"),
        "{notices:?}"
    );
}

#[tokio::test]
async fn a_finished_team_is_removed_at_once_below_the_low_limit() {
    for idle_zero in [false, true] {
        let daemon = Daemon::new(&finished_state(), None);
        if idle_zero {
            daemon.configure("[limits]\nidle_team_minutes = 0\n");
        }
        files(&daemon);
        let (mut owner, _sinks) = daemon.bare_owner().await;
        measure_low_free_space(&mut owner);

        owner.check_idle_teams().await.unwrap();
        assert_eq!(
            owner.parts.state.teams().len(),
            0,
            "finished team with idle_team_minutes = 0? {idle_zero}"
        );
        finish_disk_jobs(&mut owner).await;
        assert_eq!(daemon.state().teams().len(), 0);
        assert!(!daemon.home.worktree_dir(&repo(), &task(1)).exists());
        let notices = daemon.notifications();
        assert!(
            notices
                .iter()
                .any(|text| text.contains("Team removed") && text.contains("Reason: low disk space")),
            "expected a removal notice with reason low disk space, got {notices:?}"
        );
    }
}

#[tokio::test]
async fn an_unfinished_team_is_kept_below_the_low_limit() {
    let daemon = Daemon::new(&sleeping(crate::fixtures::solo_state()), None);
    files(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    measure_low_free_space(&mut owner);

    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;

    assert_eq!(
        owner.parts.state.teams().len(),
        1,
        "an unfinished team is never removed by low disk"
    );
    assert_eq!(daemon.state().teams().len(), 1);
    assert!(daemon.home.worktree_dir(&repo(), &task(1)).exists());
    assert!(
        !daemon.notifications().iter().any(|text| text.contains("Team removed")),
        "no removal notice for an unfinished team: {:?}",
        daemon.notifications()
    );
}

#[tokio::test]
async fn a_finished_team_waits_its_idle_minutes_with_reclaim_off() {
    let daemon = Daemon::new(&finished_state(), None);
    daemon.configure("[disk]\nreclaim = false\n");
    files(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    measure_low_free_space(&mut owner);

    owner.check_idle_teams().await.unwrap();
    assert_eq!(
        owner.parts.state.teams().len(),
        1,
        "reclaim off keeps a finished team until its idle limit"
    );
    daemon.clock.advance(time::Duration::seconds(7200));
    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;
    assert_eq!(owner.parts.state.teams().len(), 0);
    let notices = daemon.notifications();
    assert!(
        notices.iter().any(|text| text.contains("Reason: idle since")),
        "expected an idle reason, got {notices:?}"
    );
    assert!(
        !notices.iter().any(|text| text.contains("Reason: low disk space")),
        "unexpected low disk reason, got {notices:?}"
    );
}

#[tokio::test]
async fn a_finished_team_waits_its_idle_minutes_above_the_low_limit() {
    let daemon = Daemon::new(&finished_state(), None);
    files(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.parts.free_space = agent_runtime::disk::SharedFreeSpace::new(agent_runtime::disk::FakeFreeSpace::new(
        200 * agent_runtime::disk::GIBIBYTE,
    ));

    owner.check_idle_teams().await.unwrap();
    assert_eq!(
        owner.parts.state.teams().len(),
        1,
        "above the low limit a finished team waits its idle limit"
    );
    daemon.clock.advance(time::Duration::seconds(7200));
    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;
    assert_eq!(owner.parts.state.teams().len(), 0);
    let notices = daemon.notifications();
    assert!(
        notices.iter().any(|text| text.contains("Reason: idle since")),
        "expected an idle reason, got {notices:?}"
    );
    assert!(
        !notices.iter().any(|text| text.contains("Reason: low disk space")),
        "unexpected low disk reason, got {notices:?}"
    );
}

#[tokio::test]
async fn a_finished_team_waits_its_idle_minutes_at_the_low_limit() {
    let daemon = Daemon::new(&finished_state(), None);
    files(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.parts.free_space = agent_runtime::disk::SharedFreeSpace::new(agent_runtime::disk::FakeFreeSpace::new(
        100 * agent_runtime::disk::GIBIBYTE,
    ));

    owner.check_idle_teams().await.unwrap();
    assert_eq!(
        owner.parts.state.teams().len(),
        1,
        "free space equal to the low limit is not below it"
    );
    daemon.clock.advance(time::Duration::seconds(7200));
    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;
    assert_eq!(owner.parts.state.teams().len(), 0);
    let notices = daemon.notifications();
    assert!(
        notices.iter().any(|text| text.contains("Reason: idle since")),
        "expected an idle reason at the exact low limit, got {notices:?}"
    );
}

#[tokio::test]
async fn a_finished_team_with_a_hold_is_kept_below_the_low_limit() {
    let mut state = finished_state();
    state
        .team_mut(&team_id(0))
        .unwrap()
        .record_acceptance(agent_core::state::Acceptance::Pending);
    let daemon = Daemon::new(&state, None);
    files(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    measure_low_free_space(&mut owner);

    owner.check_idle_teams().await.unwrap();
    finish_disk_jobs(&mut owner).await;

    assert_eq!(owner.parts.state.teams().len(), 1, "a hold keeps the finished team");
    assert!(daemon.home.worktree_dir(&repo(), &task(1)).exists());
}
