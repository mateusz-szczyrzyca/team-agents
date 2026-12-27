//! Delivery and final-failure regressions for repaired CLI settings.

use std::collections::BTreeMap;

use agent_core::cli::RunMode;
use agent_core::config::CliArgs;
use agent_core::kinds::CliKind;
use agent_core::status::TaskStatus;
use agent_runtime::git::{CommitIdentity, Revision};
use agent_runtime::run::{RunError, RunJob};
use tokio::sync::mpsc;

use super::Reporter;
use crate::daemon::owner::fixture::Daemon;
use crate::fixtures::{at, repo, solo_state, task, team_id};

/// A reportable run with no external process or network dependencies.
fn job(daemon: &Daemon, number: u32) -> RunJob {
    RunJob {
        sandbox_profile: agent_runtime::run::SandboxProfile::Standard,
        task: task(number),
        run: "run-20261215-100000-cs02".parse().unwrap(),
        cli: CliKind::Claude,
        model: None,
        extra_args: CliArgs::default(),
        mode: RunMode::New {
            session_id: "settings-report".parse().unwrap(),
        },
        prompt: "Report repaired settings".to_owned(),
        working_dir: daemon.home.absolute_root().clone(),
        identity: CommitIdentity::new("claude-1".to_owned(), "claude-1@example.com".to_owned(), None),
        mcp_servers: BTreeMap::new(),
        context: None,
        output: None,
    }
}

#[tokio::test]
async fn unavailable_settings_queue_delivers_exactly_one_notification_file() {
    for route in ["closed", "full", "no-team"] {
        let daemon = Daemon::new(&solo_state(), None);
        let (mut owner, _sinks) = daemon.bare_owner().await;
        let (sender, mut receiver) = mpsc::channel(1);
        owner.parts.notices = sender;
        let job = job(&daemon, 1);
        let files = vec![daemon.home.root().join("hooks")];
        let mut reporter = Reporter::new(&owner, &job.task, "claude-1");
        match route {
            "closed" => receiver.close(),
            "full" => {
                reporter.notify(&job, &files).await.unwrap();
            }
            "no-team" => reporter.team = None,
            other => panic!("unknown route {other}"),
        }

        reporter.notify(&job, &files).await.unwrap();

        let entries = std::fs::read_dir(daemon.home.notifications_dir())
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(entries.len(), 1, "{route}");
        let text = std::fs::read_to_string(entries[0].path()).unwrap();
        assert!(text.contains("claude-1"), "{route}: {text}");
        assert!(text.contains(files[0].to_str().unwrap()), "{route}: {text}");
    }
}

#[tokio::test]
async fn pooled_settings_notice_retains_requesting_team_after_dispatch_state_disappears() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let (sender, mut receiver) = mpsc::channel(1);
    owner.parts.notices = sender;
    let job = job(&daemon, 9);
    assert!(owner.parts.state.find_task(&job.task).is_none());
    owner.pool_dispatch.run_teams.insert(job.task.clone(), team_id(0));
    let reporter = Reporter::new(&owner, &job.task, "worker-1");
    owner.pool_dispatch.run_teams.clear();
    owner.parts.state.remove_team(&team_id(0)).unwrap();
    let files = vec![daemon.home.root().join("config.toml")];

    reporter.notify(&job, &files).await.unwrap();

    let delivered = receiver.try_recv().unwrap();
    assert_eq!(delivered.subject.team(), Some(&team_id(0)));
    assert_eq!(delivered.subject.task(), Some(&job.task));
    assert!(delivered.notification.body().contains("worker-1"));
    assert!(delivered.notification.body().contains(files[0].to_str().unwrap()));
    assert!(matches!(receiver.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
}

#[tokio::test]
async fn settings_notice_keeps_failed_layout_task_title_and_resume_instruction() {
    let state = solo_state();
    let title = state.teams()[0].task_list().list().display_short_desc();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let (sender, mut receiver) = mpsc::channel(1);
    owner.parts.notices = sender;
    let job = job(&daemon, 1);
    let reporter = Reporter::new(&owner, &job.task, "claude-1");

    reporter
        .notify(&job, &[daemon.home.root().join("hooks")])
        .await
        .unwrap();

    let delivered = receiver.try_recv().unwrap();
    assert_eq!(delivered.notification.title(), "❌ team-agents");
    let body = delivered.notification.body();
    for expected in [
        "Repo: team-agents".to_owned(),
        "Time: ".to_owned(),
        format!("Task: {title}"),
        "Status: ❌ failed".to_owned(),
        format!("agent resume {}", job.task),
    ] {
        assert!(body.contains(&expected), "missing {expected:?}: {body}");
    }
}

#[tokio::test]
async fn git_refusal_replacing_settings_failure_sends_its_own_failure_notice() {
    let daemon = Daemon::new(&solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let (sender, mut receiver) = mpsc::channel(4);
    owner.parts.notices = sender;
    let job = job(&daemon, 1);
    let worktree = daemon.home.worktree_dir(&repo(), &job.task);
    crate::recorded_worktree::create_on_branch(
        &daemon.home,
        &worktree,
        crate::recorded_worktree::FIXTURE_WORK_BRANCH,
        Some(crate::recorded_worktree::FIXTURE_COMMIT_DATE),
        "fixture\n",
    );
    std::fs::remove_file(agent_runtime::git::identity::record_path(&daemon.home, &worktree).unwrap()).unwrap();
    let worktree = worktree.to_str().unwrap().parse().unwrap();
    let git = owner.task_git_for(&job.task, &worktree, &"claude-1".parse().unwrap());
    assert!(matches!(
        git.rev_parse(&Revision::Head).await,
        Err(agent_runtime::git::GitError::Boundary(_))
    ));
    {
        let (_, mut member) = owner.member_mut(&job.task).unwrap();
        member.transition(TaskStatus::Running).unwrap();
        member.begin_run(job.run.clone(), at(0), None).unwrap();
    }
    let files = vec![daemon.home.root().join("hooks")];
    let handle = owner
        .runs
        .spawn(async move { Err(RunError::CliSettingsChanged { files }) });
    owner.running.insert(handle.id(), job.task.clone());
    let joined = owner.runs.join_next_with_id().await.unwrap();

    owner.settle_joined(joined).await.unwrap();

    assert_eq!(
        owner.parts.state.find_task(&job.task).unwrap().member.status(),
        TaskStatus::Failed
    );
    let delivery = receiver.try_recv().expect("git refusal must have its own notice");
    assert_eq!(delivery.subject.task(), Some(&job.task));
    assert!(
        delivery
            .notification
            .body()
            .contains("its .git or its git admin directory was changed")
    );
    assert!(matches!(receiver.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
}
