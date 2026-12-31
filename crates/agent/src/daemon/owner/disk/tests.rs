//! The removals that have not ended, per task: a task is held back while one of its removals runs.
use tokio::task::JoinSet;

use super::*;

fn task(number: u8) -> TaskId {
    format!("task-20261119-13142{number}-ab{number}c").parse().unwrap()
}

#[tokio::test]
async fn a_task_is_pending_from_its_removal_until_the_removal_ends() {
    let mut jobs: JoinSet<()> = JoinSet::new();
    let job = jobs.spawn_blocking(|| ()).id();
    let mut pending = PendingRemovals::default();

    pending.start(job, &task(1));
    assert!(pending.contains(&task(1)));

    pending.finish(job);
    assert!(!pending.contains(&task(1)));
}

#[tokio::test]
async fn a_task_stays_pending_until_all_its_removals_end() {
    let mut jobs: JoinSet<()> = JoinSet::new();
    let first = jobs.spawn_blocking(|| ()).id();
    let second = jobs.spawn_blocking(|| ()).id();
    let mut pending = PendingRemovals::default();
    pending.start(first, &task(1));
    pending.start(second, &task(1));

    pending.finish(first);
    assert!(pending.contains(&task(1)));

    pending.finish(second);
    assert!(!pending.contains(&task(1)));
}

#[tokio::test]
async fn finishing_an_unknown_job_changes_nothing() {
    let mut jobs: JoinSet<()> = JoinSet::new();
    let known = jobs.spawn_blocking(|| ()).id();
    let unknown = jobs.spawn_blocking(|| ()).id();
    let mut pending = PendingRemovals::default();
    pending.start(known, &task(2));

    pending.finish(unknown);

    assert!(pending.contains(&task(2)));
}

#[tokio::test]
async fn every_task_of_one_removal_job_is_pending_until_the_job_ends() {
    let mut jobs: JoinSet<()> = JoinSet::new();
    let job = jobs.spawn_blocking(|| ()).id();
    let mut pending = PendingRemovals::default();

    pending.start_all(job, &[task(1), task(2)]);
    assert!(pending.contains(&task(1)), "the first task of the job is pending");
    assert!(pending.contains(&task(2)), "the second task of the job is pending");

    pending.finish(job);
    assert!(!pending.contains(&task(1)), "the ended job frees its first task");
    assert!(!pending.contains(&task(2)), "the ended job frees its second task");
}

#[tokio::test]
async fn a_failed_job_retires_from_its_crossing_and_reports_it() {
    let mut jobs: JoinSet<()> = JoinSet::new();
    let job = jobs.spawn_blocking(|| panic!("boom")).id();
    let mut reclaim = Reclaim::default();
    let crossing = reclaim.crossing_begins(50, 100);
    reclaim.target_started(crossing, job, 1);
    let error = jobs.join_next_with_id().await.expect("the job ended").unwrap_err();

    let ready = reclaim.job_failed(error.id());

    assert_eq!(ready.len(), 1, "the crossing's work ended with its last job");
    assert_eq!(
        ready[0].report,
        ReclaimReport {
            freed_bytes: 0,
            build_dirs: 0,
            teams: 0
        }
    );
}

#[tokio::test]
async fn a_failed_crossing_job_lets_the_held_notice_go_out() {
    let daemon = crate::daemon::owner::fixture::Daemon::new(&crate::fixtures::solo_state(), None);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.parts.free_space =
        agent_runtime::disk::SharedFreeSpace::new(agent_runtime::disk::FakeFreeSpace::new(50 * GIBIBYTE));
    owner.reclaim_idle_scan_begin();
    owner.check_free_space();
    let mut jobs: JoinSet<()> = JoinSet::new();
    let job = jobs.spawn_blocking(|| panic!("boom")).id();
    let crossing = owner.reclaim.current.expect("a crossing began");
    owner.reclaim.target_started(crossing, job, 1);
    let error = jobs.join_next_with_id().await.expect("the job ended").unwrap_err();

    owner.disk_job_done(Err(error)).await;
    owner.reclaim_idle_scan_end();
    while let Some(joined) = owner.disk_jobs.join_next_with_id().await {
        owner.disk_job_done(joined).await;
    }

    let notices: Vec<String> = std::fs::read_dir(daemon.home.notifications_dir())
        .unwrap()
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    assert!(
        notices
            .iter()
            .any(|text| text.contains("Low free disk space") && text.contains("Reclaimed: nothing")),
        "{notices:?}"
    );
}

#[test]
fn body_of_returns_the_body_and_refuses_a_text_without_title() {
    assert_eq!(body_of("Title\nbody\n").unwrap(), "body");
    assert!(matches!(body_of("no title line"), Err(ReclaimedLineError::NoTitleLine)));
}
