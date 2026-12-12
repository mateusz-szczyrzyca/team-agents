//! Regression tests for owner-level daemon Git boundary refusals (PR #800 findings 1, 3, 4, 6).

use std::num::NonZeroU32;
use std::os::unix::fs::PermissionsExt;
use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_core::ids::AgentName;
use agent_core::kinds::Role;
use agent_core::protocol::EventKind;
use agent_core::state::{Crew, InvestigationRecord, Member, MergeMode, State, TaskListText, Team, TeamMembers};
use agent_core::status::TaskStatus;
use agent_runtime::agentbus::{DelegationStatus, RequestId};
use agent_runtime::git::Revision;
use agent_runtime::git::identity::record_path;
use tokio::sync::{broadcast, mpsc};

use super::fixture::{Daemon, pair_state};
use super::teams::Served;
use crate::daemon::team::BusJob;
use crate::fixtures::{at, investigator, member, normal, repo, task, team_id, worker};

fn abs(path: &std::path::Path) -> AbsolutePath {
    AbsolutePath::from_str(path.to_str().expect("utf8 path")).expect("absolute path")
}

#[tokio::test]
async fn drain_git_refusals_fails_idle_task_with_status_event_and_run_failed_notice() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let (notices_tx, mut deliveries) = mpsc::channel(16);
    let (events_tx, mut events) = broadcast::channel(16);
    owner.parts.notices = notices_tx;
    owner.parts.events = events_tx;

    // Task 2 is Queued (no active run); create a recorded worktree, then remove its identity record.
    let target = task(2);
    let worktree = owner.parts.store.home().worktree_dir(&repo(), &target);
    crate::recorded_worktree::create_on_branch(
        owner.parts.store.home(),
        &worktree,
        crate::recorded_worktree::FIXTURE_WORK_BRANCH,
        Some(crate::recorded_worktree::FIXTURE_COMMIT_DATE),
        "fixture\n",
    );
    let rec = record_path(owner.parts.store.home(), &worktree).expect("record path");
    std::fs::remove_file(&rec).expect("remove identity record");

    let agent = AgentName::from_str("claude-2").expect("agent");
    let git = owner.task_git_for(&target, &abs(&worktree), &agent);
    let err = git
        .rev_parse(&Revision::Head)
        .await
        .expect_err("missing record must be refused");
    assert!(matches!(err, agent_runtime::git::GitError::Boundary(_)));

    owner.drain_git_refusals().await.expect("drain git refusals");

    assert_eq!(
        owner.parts.state.find_task(&target).expect("task 2").member.status(),
        TaskStatus::Failed
    );
    let event = events.try_recv().expect("TaskStatus event");
    assert!(
        matches!(
            event.event,
            EventKind::TaskStatus {
                ref task,
                status: TaskStatus::Failed,
                ..
            } if *task == target
        ),
        "expected TaskStatus::Failed event, got {event:?}"
    );
    let delivery = deliveries.try_recv().expect("RunFailed notice");
    assert_eq!(delivery.task, target);
    let body = delivery.notification.body();
    assert!(
        body.contains(worktree.to_str().expect("utf8")),
        "notice must name worktree: {body}"
    );
    assert!(
        body.contains("its .git or its git admin directory was changed"),
        "notice must state metadata change: {body}"
    );
}

#[tokio::test]
async fn investigation_prompt_preparation_fails_requester_when_identity_record_removed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bus = dir.path().join("bus");
    let finding = serde_json::json!([{
        "id": 1,
        "ts": "2026-11-01 00:00:00",
        "author": "claude-1",
        "task": task(1),
        "kind": "trap",
        "paths": ["README.md"],
        "text": "watch out"
    }]);
    std::fs::write(
        dir.path().join("findings.json"),
        serde_json::to_vec(&finding).expect("json"),
    )
    .expect("write");
    let answer_file = dir.path().join("answer.md");
    std::fs::write(&answer_file, "# Investigation\n").expect("write answer");
    let request = serde_json::json!({
        "id": 1,
        "from_agent": "claude-2",
        "from_task": task(2),
        "branch": "main",
        "question": "help",
        "status": "running",
        "inv_task": task(3),
        "file": answer_file
    });
    std::fs::write(
        dir.path().join("request.json"),
        serde_json::to_vec(&request).expect("json"),
    )
    .expect("write");
    std::fs::write(
        &bus,
        "#!/bin/sh\nset -eu\nroot=$(dirname \"$0\")\ncase \"$1\" in\nfindings) cat \"$root/findings.json\";;\ninv-get) cat \"$root/request.json\";;\n*) :;;\nesac\n",
    )
    .expect("write fake bus");
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let mut state = pair_state();
    state
        .add_reviewer(
            &team_id(0),
            Member::new(task(3), investigator("inv-1")).with_role(Role::Investigator),
        )
        .expect("add investigator");
    state
        .team_mut(&team_id(0))
        .expect("team")
        .record_investigation(InvestigationRecord {
            id: NonZeroU32::MIN,
            task: task(3),
            started: at(0),
            failed_with: vec![],
        });

    let daemon = Daemon::new(&state, Some(&bus));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let (notices_tx, mut deliveries) = mpsc::channel(16);
    owner.parts.notices = notices_tx;

    // Create recorded worktrees for investigator and requester, then remove requester task 2's identity record.
    let requester = task(2);
    let requester_worktree = owner.parts.store.home().worktree_dir(&repo(), &requester);
    let investigator_worktree = owner.parts.store.home().worktree_dir(&repo(), &task(3));
    for wt in [&requester_worktree, &investigator_worktree] {
        crate::recorded_worktree::create_on_branch(
            owner.parts.store.home(),
            wt,
            crate::recorded_worktree::FIXTURE_WORK_BRANCH,
            Some(crate::recorded_worktree::FIXTURE_COMMIT_DATE),
            "fixture\n",
        );
    }
    let rec = record_path(owner.parts.store.home(), &requester_worktree).expect("record path");
    std::fs::remove_file(&rec).expect("remove requester record");

    let _planned = owner
        .plan_run(&task(3), None, None, None)
        .await
        .expect("investigator prompt preparation completes");
    owner.drain_git_refusals().await.expect("drain git refusals");

    assert!(
        owner.task_git.check(&requester).is_err(),
        "refusal on requester worktree must reach Owner's shared TaskGit registry"
    );
    assert_eq!(
        owner
            .parts
            .state
            .find_task(&requester)
            .expect("requester")
            .member
            .status(),
        TaskStatus::Failed
    );
    let delivery = deliveries.try_recv().expect("RunFailed notice for requester");
    assert_eq!(delivery.task, requester);
    let body = delivery.notification.body();
    assert!(
        body.contains(requester_worktree.to_str().expect("utf8")),
        "notice must name requester worktree: {body}"
    );
}

#[tokio::test]
async fn delegated_worker_boundary_refusal_before_start_fails_worker_and_settles_request() {
    let crew = Crew::team(TeamMembers {
        coordinator: member(1, normal("claude-1")),
        members: vec![Member::new(task(2), normal("claude-2"))],
        workers: vec![Member::new(task(3), worker("worker-1")).with_role(Role::Worker)],
    })
    .expect("crew");
    let team = Team::new(
        team_id(0),
        repo(),
        at(0),
        MergeMode::Autopilot,
        TaskListText::new("Fix the typo.\n".to_owned()).expect("list"),
        crew,
    );
    let mut state = State::new();
    state.insert_team(team).expect("insert team");

    let daemon = Daemon::new(&state, None);
    let (mut owner, _sinks) = daemon.bare_owner().await;

    let worker_task = task(3);
    let worker_name = AgentName::from_str("worker-1").expect("worker name");
    let worker_worktree = owner.parts.store.home().worktree_dir(&repo(), &worker_task);
    crate::recorded_worktree::create_on_branch(
        owner.parts.store.home(),
        &worker_worktree,
        crate::recorded_worktree::FIXTURE_WORK_BRANCH,
        Some(crate::recorded_worktree::FIXTURE_COMMIT_DATE),
        "fixture\n",
    );
    let rec = record_path(owner.parts.store.home(), &worker_worktree).expect("record path");
    std::fs::remove_file(&rec).expect("remove worker identity record");

    // Simulate dispatch: worker_head hits MissingRecord, then the worker is registered in `serving`.
    let base = owner.worker_head(&team_id(0), &worker_task, &worker_name).await;
    assert!(base.is_none());
    let req_id = RequestId::new(std::num::NonZeroU64::MIN);
    owner.serving.insert(
        worker_task.clone(),
        Served {
            request: req_id.clone(),
            requester: AgentName::from_str("claude-1").expect("requester"),
            requester_task: task(1),
            worker: worker_name,
            started: at(0),
            base,
        },
    );

    owner.drain_git_refusals().await.expect("drain git refusals");

    assert_eq!(
        owner
            .parts
            .state
            .find_task(&worker_task)
            .expect("worker task")
            .member
            .status(),
        TaskStatus::Failed
    );
    assert!(
        owner.serving.get(&worker_task).is_none(),
        "serving entry must be cleared when worker fails before start"
    );
    assert!(
        owner.outbox.iter().any(|outbound| matches!(
            &outbound.job,
            BusJob::Answer { request, update }
                if *request == req_id && update.status == Some(DelegationStatus::Failed)
        )),
        "expected DelegationStatus::Failed answer job in outbox, got {:?}",
        owner.outbox
    );
    assert!(
        owner.outbox.iter().any(|outbound| matches!(
            &outbound.job,
            BusJob::Tell { to, .. } if to.as_str() == "claude-1"
        )),
        "expected coordinator notification in outbox, got {:?}",
        owner.outbox
    );
}
