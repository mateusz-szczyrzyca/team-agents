//! Pure request selection preserves membership, ordering and active status.
use super::*;
use crate::agentbus::DelegationStatus;

/// A request taken by a worker for a valid member task.
fn record(number: u64) -> HelperRecord {
    serde_json::from_value(serde_json::json!({
        "id": number, "from": "member", "from_task": "task-20261111-153002-k3x9",
        "repo": "example", "branch": "agents/member/test", "status": "done", "worker": "pool-qwen"
    }))
    .unwrap()
}

#[test]
fn served_requests_require_a_member_and_worker_and_sort_by_number() {
    let mut unassigned = record(1);
    unassigned.entry.worker = None;
    let mut foreign = record(2);
    foreign.entry.from_task = "task-20261111-153002-xxxx".parse().unwrap();
    let records = [record(4), unassigned, foreign, record(3)];
    let members = [records[0].entry.from_task.clone()];
    assert_eq!(served_of_team(&members, &records), vec![&records[3], &records[0]]);
    assert_eq!(served_of_team(&[], &records), Vec::<&HelperRecord>::new());
}

#[test]
fn serving_selects_only_the_named_workers_starting_or_running_request() {
    for status in [DelegationStatus::Starting, DelegationStatus::Running] {
        let mut active = record(2);
        active.entry.status = status;
        let records = [record(1), active];
        assert_eq!(serving(&"pool-qwen".parse().unwrap(), &records), Some(&records[1]));
        assert_eq!(serving(&"free-worker".parse().unwrap(), &records), None);
    }
    for status in [
        DelegationStatus::Queued,
        DelegationStatus::Done,
        DelegationStatus::Failed,
        DelegationStatus::Unclear,
    ] {
        let mut inactive = record(1);
        inactive.entry.status = status;
        assert_eq!(serving(&"pool-qwen".parse().unwrap(), &[inactive]), None);
    }
}
