use super::*;

fn at(minute: u32) -> Timestamp {
    format!("2026-12-17T10:{minute:02}:00Z").parse().unwrap()
}

fn run(role: Role, start: u32, end: Option<u32>) -> RunSpan {
    RunSpan {
        role,
        start: at(start),
        end: end.map(at),
    }
}

#[test]
fn no_runs_gives_no_text() {
    let time = worker_time(&[], at(59));
    assert_eq!(time.text(), None);
}

#[test]
fn only_reviews_give_no_text() {
    let runs = [run(Role::Reviewer, 0, Some(10)), run(Role::Investigator, 10, Some(20))];
    let time = worker_time(&runs, at(59));
    assert_eq!(time.coding_seconds, 0);
    assert_eq!(time.text(), None);
}

#[test]
fn a_member_and_a_worker() {
    let runs = [run(Role::Member, 0, Some(40)), run(Role::Worker, 45, Some(53))];
    let time = worker_time(&runs, at(59));
    assert_eq!(
        time,
        WorkerTime {
            worker_seconds: 480,
            coding_seconds: 2880,
        }
    );
    assert_eq!(time.text().as_deref(), Some("workers 8m of 48m (16%)"));
}

#[test]
fn a_running_run_counts_up_to_now() {
    let runs = [run(Role::Member, 0, None)];
    let time = worker_time(&runs, at(30));
    assert_eq!(time.coding_seconds, 1800);
    assert_eq!(time.worker_seconds, 0);
}

#[test]
fn an_end_before_its_start_counts_zero() {
    let runs = [run(Role::Worker, 10, Some(5))];
    let time = worker_time(&runs, at(59));
    assert_eq!(
        time,
        WorkerTime {
            worker_seconds: 0,
            coding_seconds: 0,
        }
    );
    assert_eq!(time.text(), None);
}

#[test]
fn solo_and_coordinator_runs_are_coding_time_but_not_worker_time() {
    let runs = [run(Role::Solo, 0, Some(10)), run(Role::Coordinator, 0, Some(5))];
    let time = worker_time(&runs, at(59));
    assert_eq!(
        time,
        WorkerTime {
            worker_seconds: 0,
            coding_seconds: 900,
        }
    );
}
