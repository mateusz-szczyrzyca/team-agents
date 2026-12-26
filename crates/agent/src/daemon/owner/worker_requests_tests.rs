//! The lookups of the worker requests that end without an answer: their task's waiters are freed and answered, and
//! the task can be asked again after the owner loop has taken the lookup in.

use agent_core::ids::TaskId;
use agent_core::protocol::{Failure, FailureKind, Reply};
use tokio::sync::oneshot;

use super::fixture::{self, Daemon};

/// A lookup job of the tests that breaks the way a broken lookup does: it panics instead of bringing its task's
/// answer.
async fn break_the_lookup() -> (TaskId, Result<Reply, Failure>) {
    panic!("the lookup of the job is broken");
}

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

#[tokio::test]
async fn a_lookup_that_panics_frees_the_task_and_answers_its_asker() {
    let daemon = Daemon::new(&fixture::pair_state(), None);
    bus_that_is_not_a_binary(&daemon);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let task = crate::fixtures::task(1);
    let (first, first_answer) = oneshot::channel::<Result<Reply, Failure>>();
    owner.worker_request_waiters.insert(task.clone(), vec![first]);

    owner.track_lookup(task.clone(), break_the_lookup());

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
