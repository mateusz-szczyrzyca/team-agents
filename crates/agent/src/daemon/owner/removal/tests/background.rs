//! Completion and responsiveness of removal requests handled by the owner.

use agent_core::decide::control::Authority;
use agent_core::protocol::StatusRequest;
use tokio::sync::oneshot;

use super::super::super::Message;
use super::*;

#[tokio::test]
async fn a_removal_answers_after_its_files_are_deleted() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let checkout = checkout();
    make_team_files(&daemon, checkout.path(), &state, 1);
    let locked = daemon.home.worktree_dir(&repo(), &task(2));
    git(checkout.path(), &["worktree", "lock", locked.to_str().unwrap()]);
    let sized = |path: &Path| agent_runtime::disk::directory_size(path).unwrap();
    let expected = sized(&daemon.home.worktree_dir(&repo(), &task(1)))
        + sized(&daemon.home.task_dir(&task(1)))
        + sized(&daemon.home.task_dir(&task(2)));
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let (reply, mut answer) = oneshot::channel();

    owner
        .handle(Message::Request {
            client: Client::Cli,
            command: Command::Remove(RemoveRequest {
                team: team_id(0),
                force: false,
            }),
            authority: Authority::Owner,
            reply,
        })
        .await
        .unwrap();

    assert!(
        matches!(answer.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
        "removal must wait for the disk job's outcome"
    );
    assert!(daemon.state().team(&team_id(0)).is_none());
    assert_eq!(owner.disk_jobs.len(), 1);
    assert!(owner.pending_removals.contains(&task(1)));
    assert!(daemon.home.task_dir(&task(1)).exists());
    let joined = owner.disk_jobs.join_next_with_id().await.unwrap();
    owner.disk_job_done(joined).await;

    let Reply::Removed { removal } = answer.await.unwrap().unwrap() else {
        panic!("expected removal");
    };
    assert_eq!(removal.freed_bytes, expected);
    assert_eq!(removal.tasks, vec![task(1), task(2)]);
    assert!(removal.left_behind.iter().any(|left| left.contains(task(2).as_str())));
    assert!(!daemon.home.task_dir(&task(1)).exists());
    assert!(!daemon.home.task_dir(&task(2)).exists());
    assert!(!daemon.home.worktree_dir(&repo(), &task(1)).exists());
    assert!(locked.exists());
    assert!(!owner.pending_removals.contains(&task(1)));
    assert!(
        daemon
            .notifications()
            .iter()
            .any(|notice| notice.contains(team_id(0).as_str()))
    );
}

#[tokio::test]
async fn status_is_answered_while_a_removal_deletes() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let checkout = checkout();
    make_team_files(&daemon, checkout.path(), &state, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let (reply, mut removal_answer) = oneshot::channel();
    owner
        .handle(Message::Request {
            client: Client::Cli,
            command: Command::Remove(RemoveRequest {
                team: team_id(0),
                force: false,
            }),
            authority: Authority::Owner,
            reply,
        })
        .await
        .unwrap();
    assert!(
        matches!(removal_answer.try_recv(), Err(oneshot::error::TryRecvError::Empty)),
        "the removal request must leave its disk job pending"
    );

    let (reply, answer) = oneshot::channel();
    owner
        .handle(Message::Request {
            client: Client::Cli,
            command: Command::Status(StatusRequest { target: None }),
            authority: Authority::Owner,
            reply,
        })
        .await
        .unwrap();

    assert_eq!(answer.await.unwrap(), Ok(Reply::Teams { teams: vec![] }));
    assert!(matches!(
        removal_answer.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    assert_eq!(owner.disk_jobs.len(), 1);
    let joined = owner.disk_jobs.join_next_with_id().await.unwrap();
    owner.disk_job_done(joined).await;
    assert!(matches!(removal_answer.await.unwrap(), Ok(Reply::Removed { .. })));
}

#[tokio::test]
async fn a_refused_removal_is_answered_at_once() {
    let daemon = Daemon::new(&pair_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let (reply, mut answer) = oneshot::channel();

    owner
        .handle(Message::Request {
            client: Client::Cli,
            command: Command::Remove(RemoveRequest {
                team: team_id(7),
                force: false,
            }),
            authority: Authority::Owner,
            reply,
        })
        .await
        .unwrap();

    let refusal = answer.try_recv().unwrap().unwrap_err();
    assert_eq!(refusal.kind, FailureKind::NotFound);
    assert!(owner.disk_jobs.is_empty());
    assert!(daemon.state().team(&team_id(0)).is_some());
}

#[tokio::test]
async fn a_removal_job_that_panics_answers_with_a_failure() {
    let daemon = Daemon::new(&pair_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let job = owner.disk_jobs.spawn(async { panic!("disk job panicked") });
    owner.pending_removals.start_all(job.id(), &[task(1)]);
    let (reply, mut answer) = oneshot::channel();
    owner.removal_waiters.insert(job.id(), reply);

    let joined = owner.disk_jobs.join_next_with_id().await.unwrap();
    assert!(matches!(&joined, Err(error) if error.is_panic()));
    owner.disk_job_done(joined).await;

    let failure = answer
        .try_recv()
        .expect("panic must answer the waiting client")
        .unwrap_err();
    assert_eq!(failure.kind, FailureKind::Internal);
    assert!(failure.message.contains("team left the state"));
    assert!(failure.message.contains("files may remain"));
    assert!(owner.removal_waiters.is_empty());
    assert!(!owner.pending_removals.contains(&task(1)));
}

#[tokio::test]
async fn shutdown_answers_a_removal_after_its_job_ends() {
    let state = pair_state();
    let daemon = Daemon::new(&state, None);
    let checkout = checkout();
    make_team_files(&daemon, checkout.path(), &state, 1);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let (reply, mut answer) = oneshot::channel();
    owner
        .handle(Message::Request {
            client: Client::Cli,
            command: Command::Remove(RemoveRequest {
                team: team_id(0),
                force: false,
            }),
            authority: Authority::Owner,
            reply,
        })
        .await
        .unwrap();
    assert!(matches!(answer.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
    assert_eq!(owner.disk_jobs.len(), 1);

    owner.shutdown.cancel();
    let (_sender, inbox) = tokio::sync::mpsc::channel(1);
    Box::pin(owner.run(inbox)).await.unwrap();

    assert!(matches!(answer.await.unwrap(), Ok(Reply::Removed { .. })));
    assert!(!daemon.home.task_dir(&task(1)).exists());
    assert!(!daemon.home.task_dir(&task(2)).exists());
}
