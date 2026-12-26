//! The lookups of the worker requests that end without an answer: their task's waiters are freed and answered, and
//! the task can be asked again after the owner loop has taken the lookup in.

use agent_core::protocol::{Failure, FailureKind, Reply};
use tokio::sync::oneshot;

use crate::daemon::owner::fixture::{self, Daemon};

/// Gives the daemon a bus binary that answers nothing: spawning it fails, and the lookup carries that back as a
/// refusal.
fn bus_that_is_not_a_binary(daemon: &Daemon) {
    let path = daemon.home.config_file();
    let text = std::fs::read_to_string(&path).expect("the config file of the home");
    let missing = daemon.home.root().join("not-a-bus");
    let mutable = text.replace(
        "[binaries]\n",
        &format!("[binaries]\nagentbus = \"{}\"\n", missing.display()),
    );
    assert_ne!(text, mutable, "the config file names its binaries");
    std::fs::write(&path, mutable).unwrap();
}

/// Gives the daemon a bus binary whose `helper-dump` records its own pid and then parks until a release file exists
/// (it is never made): the shutdown test holds a lookup on it and finds that pid gone where the sweep cancels.
fn bus_that_parks(daemon: &Daemon) {
    use std::os::unix::fs::PermissionsExt as _;
    let root = daemon.home.root();
    let parked = root.join("parked-bus");
    let script = format!(
        "#!/bin/sh\nmkdir -p \"{}\"\necho \"$$\" >> \"{}/pids\"\nuntil [ -f \"{}/release\" ]; do sleep 0.05; done\necho []\n",
        parked.display(),
        parked.display(),
        parked.display()
    );
    let bus = root.join("parking-bus");
    std::fs::write(&bus, script).unwrap();
    std::fs::set_permissions(&bus, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = daemon.home.config_file();
    let text = std::fs::read_to_string(&path).unwrap();
    let mutable = text.replace(
        "[binaries]\n",
        &format!("[binaries]\nagentbus = \"{}\"\n", bus.display()),
    );
    assert_ne!(text, mutable, "the config file names its binaries");
    std::fs::write(&path, mutable).unwrap();
}

/// Whether the pid `pid` names a process that is still running, asked as `kill -0` would.
fn process_is_running(pid: &str) -> bool {
    let run = std::process::Command::new("kill").args(["-0", pid]).status();
    run.is_ok_and(|ended| ended.success())
}

#[tokio::test]
async fn waiters_of_one_task_stay_within_their_limit_and_then_the_excess_is_refused() {
    let daemon = Daemon::new(&fixture::pair_state(), None);
    bus_that_parks(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let task = crate::fixtures::task(1);
    let (first, first_answer) = oneshot::channel::<Result<Reply, Failure>>();

    owner.worker_requests_request(&task, first);

    // The lookup went out to the bus and the bus parked it: the askers that coalesce onto it fill the waiters, one
    // for each ask.
    let parked = daemon.home.root().join("parked-bus/pids");
    let deadline = std::time::Instant::now() + fixture::PATIENCE;
    loop {
        if let Ok(recorded) = std::fs::read_to_string(&parked)
            && !recorded.trim().is_empty()
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for the lookup's bus to park"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // The coalesced waiters of the pending lookup fill up to their limit.
    let mut held = vec![first_answer];
    while owner
        .worker_request_waiters
        .get(&task)
        .is_some_and(|waiters| waiters.len() < super::WORKER_REQUEST_WAITERS_LIMIT)
    {
        let (send, recv) = oneshot::channel::<Result<Reply, Failure>>();
        owner.worker_requests_request(&task, send);
        held.push(recv);
    }
    assert_eq!(
        owner.worker_request_waiters.get(&task).map(|waiters| waiters.len()),
        Some(super::WORKER_REQUEST_WAITERS_LIMIT),
        "the asks below the limit are all queued"
    );

    // The first ask above the limit is refused at once, and takes no slot: the queue stays at its limit.
    let (excess, excess_answer) = oneshot::channel::<Result<Reply, Failure>>();
    owner.worker_requests_request(&task, excess);
    let refused = tokio::time::timeout(fixture::PATIENCE, excess_answer)
        .await
        .expect("the asker above the limit is answered at once, not left with the lookup")
        .expect("the asking channel of the excess asker is open");
    assert!(
        matches!(&refused, Err(failure) if failure.kind == FailureKind::Conflict),
        "the asker above the limit is refused the way a full queue refuses: {refused:?}"
    );
    assert_eq!(
        owner.worker_request_waiters.get(&task).map(|waiters| waiters.len()),
        Some(super::WORKER_REQUEST_WAITERS_LIMIT),
        "the refused ask took no slot"
    );

    // Askers that went away leave nothing behind: their slots are freed for the next askers, and the kept state
    // of the task stays proportional to the callers still asking.
    held.clear();
    let mut refill = Vec::new();
    for _ in 0..super::WORKER_REQUEST_WAITERS_LIMIT {
        let (send, recv) = oneshot::channel::<Result<Reply, Failure>>();
        owner.worker_requests_request(&task, send);
        refill.push(recv);
    }
    assert_eq!(
        owner.worker_request_waiters.get(&task).map(|waiters| waiters.len()),
        Some(super::WORKER_REQUEST_WAITERS_LIMIT),
        "the disconnects freed their slots instead of keeping them: the live askers are queued"
    );

    // When those askers go away too, the kept state of the task goes down with them: the next live ask finds the
    // task with the slots of none of the callers that are gone.
    refill.clear();
    let (last, last_answer) = oneshot::channel::<Result<Reply, Failure>>();
    owner.worker_requests_request(&task, last);
    assert_eq!(
        owner.worker_request_waiters.get(&task).map(|waiters| waiters.len()),
        Some(1),
        "the kept state of the task follows its live callers: one asker, one kept ask"
    );
    let _still_live = last_answer;
}

#[tokio::test]
async fn a_lookup_still_running_is_cancelled_and_joined_by_the_daemons_end() {
    let daemon = Daemon::new(&fixture::pair_state(), None);
    bus_that_parks(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let task = crate::fixtures::task(1);
    let (first, first_answer) = oneshot::channel::<Result<Reply, Failure>>();

    owner.worker_requests_request(&task, first);

    // The lookup went out to the bus and the bus parked it: the lookup is running, and the daemon ends now.
    let parked = daemon.home.root().join("parked-bus/pids");
    let deadline = std::time::Instant::now() + fixture::PATIENCE;
    let pid = loop {
        let recorded = std::fs::read_to_string(&parked);
        if let Ok(recorded) = recorded
            && let Some(line) = recorded.lines().next()
        {
            break line.trim().to_owned();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for the lookup's bus to park"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };

    // The sweep of the daemon's end, the way the owner's shutdown takes it (crates/agent/src/daemon/owner.rs).
    owner.worker_requests_lookups.abort_all();
    while let Some(joined) = owner.worker_requests_lookups.join_next().await {
        if let Err(joined) = joined {
            assert!(
                joined.is_cancelled(),
                "the sweep joins the lookup it cancelled: {joined}"
            );
        }
    }
    owner.shutdown_worker_requests();

    // The lookup was cancelled, not left to run past the sweep: its bus process is gone (it is parked and has no
    // way to end on its own, so the process ends only where the cancellation killed it).
    let deadline = std::time::Instant::now() + fixture::PATIENCE;
    loop {
        if !process_is_running(&pid) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the parked bus of a lookup the sweep cancelled is still running (pid {pid})"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // The sweep's answer to the ask of the cancelled lookup, and its task free again.
    assert!(
        !owner.worker_request_waiters.contains_key(&task),
        "the sweep took the cancelled lookup's task out of the waiters"
    );
    let insisted = tokio::time::timeout(fixture::PATIENCE, first_answer)
        .await
        .expect("the asker of the cancelled lookup is answered, not left to its request timeout")
        .expect("the asking channel is open");
    assert!(
        matches!(&insisted, Err(failure) if failure.kind == FailureKind::Internal),
        "the asker is refused the way the sweep refuses a lookup it dropped: {insisted:?}"
    );
}

#[tokio::test]
async fn a_lookup_that_panics_frees_the_task_and_answers_its_asker() {
    let daemon = Daemon::new(&fixture::pair_state(), None);
    bus_that_is_not_a_binary(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let task = crate::fixtures::task(1);
    let (first, first_answer) = oneshot::channel::<Result<Reply, Failure>>();
    owner.worker_request_waiters.insert(task.clone(), vec![first]);

    owner.track_lookup(
        task.clone(),
        // A job that breaks the way a broken lookup does: it panics instead of bringing its task's answer, and
        // this is the type the owner's job set collects.
        async { panic!("the lookup of the job is broken") },
    );

    // Joined the way the owner loop takes its jobs in, then given back to the owner.
    let joined = tokio::time::timeout(fixture::PATIENCE, owner.worker_requests_lookups.join_next_with_id())
        .await
        .expect("the lookup ends")
        .expect("the lookup of the owner is a job");
    owner.worker_request_lookup_done(joined);

    assert!(
        !owner.worker_request_waiters.contains_key(&task),
        "the panicked lookup leaves its task free to be asked again"
    );
    let insisted = tokio::time::timeout(fixture::PATIENCE, first_answer)
        .await
        .expect("the asker of the panicked lookup is answered, not left to its request timeout")
        .expect("the asking channel is open");
    assert!(
        matches!(&insisted, Err(failure) if failure.kind == FailureKind::Internal),
        "the asker is refused the way a failed lookup of the owner refuses: {insisted:?}"
    );

    // The task is askable again: the ask starts a lookup of its own, whose answer the owner loop takes in and
    // serves; the not-a-bus binary makes the answer the refusal of a failed lookup, on its own.
    let (second, second_answer) = oneshot::channel::<Result<Reply, Failure>>();
    owner.worker_requests_request(&task, second);
    let joined = tokio::time::timeout(fixture::PATIENCE, owner.worker_requests_lookups.join_next_with_id())
        .await
        .expect("the fresh lookup ends")
        .expect("the fresh lookup of the owner is a job");
    owner.worker_request_lookup_done(joined);
    let again = tokio::time::timeout(fixture::PATIENCE, second_answer)
        .await
        .expect("the ask after the panic is answered by its lookup of its own")
        .expect("the second asking channel is open");
    assert!(
        matches!(&again, Err(failure) if failure.kind == FailureKind::Internal),
        "the fresh lookup of the task answers on its own: {again:?}"
    );
}
