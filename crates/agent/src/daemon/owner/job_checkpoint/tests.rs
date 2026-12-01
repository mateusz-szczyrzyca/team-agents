//! The jobs a start of the daemon finds going, read from the checkpoints they left.

use std::str::FromStr;

use agent_core::config::AbsolutePath;
use agent_core::history::{CheckpointCause, CheckpointContent, CheckpointJob};
use agent_core::ids::{RoundId, TaskId, TeamId};
use agent_core::kinds::Tier;
use agent_core::state::CommitId;
use agent_runtime::history::LastCheckpoint;
use agent_runtime::store::Home;

use super::{JobsOf, OnlyAStart, going_jobs, pick_newest};

/// A checkpoint of the task `task` of the job `job`, of `cause`, with the head `head` and the content `done` says.
fn checkpoint(task: &str, job: CheckpointJob, cause: CheckpointCause, head: &str, done: &str) -> LastCheckpoint {
    LastCheckpoint {
        at: agent_core::state::Timestamp::from_str("2026-11-27T10:00:00Z").unwrap(),
        task: task.parse().unwrap(),
        job,
        tier: Tier::Worker,
        pull_request: None,
        review_pass: None,
        cause,
        head: Some(CommitId::from_str(head).unwrap()),
        snapshot: Some(format!("refs/agents/snapshots/{task}/1")),
        content: Some(CheckpointContent {
            meant: "R1. Write the guide\nK1. exists docs/guide.md".to_owned(),
            done: done.to_owned(),
            left: "next: make the check pass and commit".to_owned(),
        }),
    }
}

/// The going jobs of the checkpoints `kept` of one round of a team whose repository is `example`.
fn going(kept: &[LastCheckpoint]) -> Vec<super::JobFacts> {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(&AbsolutePath::from_str(dir.path().to_str().unwrap()).unwrap());
    let team: TeamId = "team-20261127-090000-aaaa".parse().unwrap();
    let round: RoundId = "round-20261127-090000-aaaa".parse().unwrap();
    let repo = "example".parse().unwrap();
    let whose = JobsOf {
        team: &team,
        round: &round,
        repo: &repo,
    };
    going_jobs(&home, &whose, kept)
        .into_iter()
        .map(|(facts, _)| facts)
        .collect()
}

const FIRST: &str = "1111111111111111111111111111111111111111";
const SECOND: &str = "2222222222222222222222222222222222222222";
const WORKER: &str = "task-20261127-090000-aaaa";

#[test]
fn a_worker_whose_check_failed_before_the_restart_goes_on_with_that_result() {
    let kept = [
        checkpoint(
            WORKER,
            CheckpointJob::WorkerRequest,
            CheckpointCause::RequestStarted,
            FIRST,
            "Commits: 0\nChanged files: none\nCheck: not run yet",
        ),
        checkpoint(
            WORKER,
            CheckpointJob::WorkerRequest,
            CheckpointCause::RequestChecked,
            SECOND,
            "Commits: 1\nChanged files: docs/a.md\nCheck: failed — guide missing",
        ),
    ];

    let jobs = going(&kept);

    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].last_check, Some((false, "guide missing".to_owned())));
    assert_eq!(jobs[0].start.as_str(), FIRST);
}

#[test]
fn a_job_taken_over_starts_where_its_own_worktree_started_not_where_the_holder_before_left_off() {
    let kept = [
        checkpoint(
            WORKER,
            CheckpointJob::WorkerRequest,
            CheckpointCause::HolderChanged,
            FIRST,
            "Commits: 3\nCheck: not run yet",
        ),
        checkpoint(
            WORKER,
            CheckpointJob::WorkerRequest,
            CheckpointCause::RequestStarted,
            SECOND,
            "Commits: 0\nCheck: not run yet",
        ),
        checkpoint(
            WORKER,
            CheckpointJob::WorkerRequest,
            CheckpointCause::Commit,
            SECOND,
            "Commits: 1\nCheck: not run yet",
        ),
    ];

    let jobs = going(&kept);

    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].start.as_str(), SECOND);
}

#[test]
fn a_job_whose_last_checkpoint_ended_it_is_not_going_and_a_job_handed_over_but_not_started_is_not_either() {
    let kept = [
        checkpoint(
            WORKER,
            CheckpointJob::WorkerRequest,
            CheckpointCause::RequestStarted,
            FIRST,
            "Check: not run yet",
        ),
        checkpoint(
            WORKER,
            CheckpointJob::WorkerRequest,
            CheckpointCause::RunEnded,
            SECOND,
            "Check: passed — ok",
        ),
        checkpoint(
            "task-20261127-090000-bbbb",
            CheckpointJob::Review,
            CheckpointCause::HolderChanged,
            FIRST,
            "Findings written so far: 0",
        ),
    ];

    assert!(going(&kept).is_empty());
}

#[test]
fn the_tasks_of_a_round_are_read_in_the_order_of_their_first_checkpoint() {
    let other = "task-20261127-090000-bbbb";
    let kept = [
        checkpoint(
            other,
            CheckpointJob::Investigation,
            CheckpointCause::InvestigationStarted,
            FIRST,
            "Commits: 0",
        ),
        checkpoint(
            WORKER,
            CheckpointJob::WorkerRequest,
            CheckpointCause::RequestStarted,
            FIRST,
            "Check: not run yet",
        ),
        checkpoint(
            other,
            CheckpointJob::Investigation,
            CheckpointCause::Commit,
            SECOND,
            "Commits: 1",
        ),
    ];

    let jobs = going(&kept);

    assert_eq!(
        jobs.iter().map(|facts| facts.task.clone()).collect::<Vec<TaskId>>(),
        vec![other.parse().unwrap(), WORKER.parse().unwrap()]
    );
}

/// The checkpoints `kept` as one round `round-20261127-090000-aaaa` kept them.
fn of_one_round(kept: Vec<LastCheckpoint>) -> Vec<(RoundId, LastCheckpoint)> {
    let round: RoundId = "round-20261127-090000-aaaa".parse().unwrap();
    kept.into_iter().map(|kept| (round.clone(), kept)).collect()
}

#[test]
fn a_job_that_left_only_its_start_hands_its_start_over_but_is_briefed_from_nothing() {
    let kept = of_one_round(vec![checkpoint(
        WORKER,
        CheckpointJob::Review,
        CheckpointCause::ReviewStarted,
        FIRST,
        "no findings",
    )]);
    let task: TaskId = WORKER.parse().unwrap();

    let handed = pick_newest(kept.clone(), &task, OnlyAStart::TheStart).expect("the start is handed over");
    let briefed = pick_newest(kept, &task, OnlyAStart::Nothing);

    assert_eq!(handed.1.cause, CheckpointCause::ReviewStarted);
    assert_eq!(briefed, None);
}

#[test]
fn a_job_that_told_some_work_hands_over_the_work_not_its_start() {
    let kept = of_one_round(vec![
        checkpoint(
            WORKER,
            CheckpointJob::Review,
            CheckpointCause::ReviewStarted,
            FIRST,
            "none",
        ),
        checkpoint(
            WORKER,
            CheckpointJob::Review,
            CheckpointCause::RunEnded,
            SECOND,
            "one finding",
        ),
        checkpoint(
            WORKER,
            CheckpointJob::Review,
            CheckpointCause::ReviewStarted,
            FIRST,
            "none",
        ),
    ]);
    let task: TaskId = WORKER.parse().unwrap();

    for only_a_start in [OnlyAStart::TheStart, OnlyAStart::Nothing] {
        let picked = pick_newest(kept.clone(), &task, only_a_start).expect("the work is picked");
        assert_eq!(picked.1.cause, CheckpointCause::RunEnded);
    }
}

/// A look at a job whose worktree is gone: what is dropped and what is logged.
mod worktree_gone {
    use std::sync::{Arc, Mutex};

    use agent_core::history::{CheckpointCause, CheckpointJob};
    use agent_core::kinds::Tier;
    use agent_core::state::CommitId;
    use tracing_subscriber::layer::SubscriberExt;

    use super::super::JobFacts;
    use super::{FIRST, WORKER};
    use crate::daemon::owner::fixture::{Daemon, pair_state};

    /// The `event` and `cause` fields of every event logged while the layer is installed.
    #[derive(Clone, Default)]
    struct Logged(Arc<Mutex<Vec<(String, String)>>>);

    /// Collects the two fields of one event.
    #[derive(Default)]
    struct Fields {
        /// The text of the field `event`.
        event: String,
        /// The text of the field `cause`.
        cause: String,
    }

    impl tracing::field::Visit for Fields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            match field.name() {
                "event" => self.event = format!("{value:?}"),
                "cause" => self.cause = format!("{value:?}"),
                _ => {}
            }
        }

        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            match field.name() {
                "event" => self.event = value.to_owned(),
                "cause" => self.cause = value.to_owned(),
                _ => {}
            }
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Logged {
        fn on_event(&self, event: &tracing::Event<'_>, _context: tracing_subscriber::layer::Context<'_, S>) {
            let mut fields = Fields::default();
            event.record(&mut fields);
            self.0.lock().unwrap().push((fields.event, fields.cause));
        }
    }

    // Rule: a job whose worktree no longer exists is not looked at again: the first look that finds it gone forgets the
    // job, tells it once as a failed checkpoint and does not call git.
    #[tokio::test]
    async fn a_job_whose_worktree_is_gone_is_dropped_at_the_first_look_and_told_once() {
        let logged = Logged::default();
        let _installed = tracing::subscriber::set_default(tracing_subscriber::registry().with(logged.clone()));
        let daemon = Daemon::new(&pair_state(), None);
        let (mut owner, _sinks) = daemon.bare_owner().await;
        let dir = tempfile::tempdir().unwrap();
        let task = WORKER.parse().unwrap();
        owner.checkpoints.jobs.insert(
            task_of(),
            JobFacts {
                team: "team-20261127-090000-aaaa".parse().unwrap(),
                round: "round-20261127-090000-aaaa".parse().unwrap(),
                job: CheckpointJob::WorkerRequest,
                tier: Tier::Worker,
                task: task_of(),
                worktree: dir.path().canonicalize().unwrap().join("gone"),
                meant: "R1. Write the guide".to_owned(),
                start: FIRST.parse::<CommitId>().unwrap(),
                pull_request: None,
                review_pass: None,
                findings_file: None,
                findings_seen: String::new(),
                last_check: None,
            },
        );

        // The first sighting only starts the minute; the next look, a minute later, is the one that finds the worktree gone.
        owner.look_at_job(&task).await;
        daemon.clock.advance(time::Duration::seconds(61));
        owner.look_at_job(&task).await;
        daemon.clock.advance(time::Duration::seconds(61));
        owner.look_at_job(&task).await;

        assert!(owner.checkpoints.jobs.is_empty());
        assert!(owner.checkpoints.looked_at.is_empty());
        let told: Vec<_> = logged.0.lock().unwrap().clone();
        let events: Vec<&str> = told.iter().map(|(event, _)| event.as_str()).collect();
        assert_eq!(
            events.iter().filter(|event| **event == "checkpoint_failed").count(),
            1,
            "{told:?}"
        );
        assert!(!events.contains(&"git_call_failed"), "{told:?}");
        assert!(
            told.iter()
                .any(|(event, cause)| event == "checkpoint_failed" && cause == &CheckpointCause::Commit.to_string()),
            "{told:?}"
        );
    }

    /// The task of the job.
    fn task_of() -> agent_core::ids::TaskId {
        WORKER.parse().unwrap()
    }
}
