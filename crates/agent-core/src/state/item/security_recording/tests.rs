//! The security check records the fix-pass count of the item it is set on, through the checked mutator.

use serde_json::json;

use crate::state::fixtures::{agent, at, branch, item, pr, review, team};
use crate::state::{ItemPhase, ReviewOutcome, SecurityCheckState};
use crate::status::ReviewVerdict;

#[test]
fn set_security_check_records_the_items_current_fix_passes() {
    let mut team = team(1);
    let id = item("1.2");
    {
        let mut handle = team.item_mut(id).expect("the item exists");
        handle
            .advance(ItemPhase::InProgress {
                assignee: agent("codex-1"),
                branch: branch("agents/codex-1/item-1-2"),
            })
            .expect("a pending item starts");
        handle
            .advance(ItemPhase::InReview {
                pr: pr(7),
                reviews: vec![review(
                    "inv-codex",
                    21,
                    ReviewOutcome::Submitted {
                        verdict: ReviewVerdict::Approve,
                        at: at(40),
                    },
                )],
            })
            .expect("the work opens the pull request with its approval");
        let ItemPhase::InReview { pr, reviews } = handle.phase().clone() else {
            panic!("the item is in review")
        };
        handle
            .advance(ItemPhase::Approved { pr, reviews })
            .expect("the approvals take the item to approved");
        // A baseline check as it is on disk today: without the fix_passes the mutator stamps.
        let check = serde_json::from_value::<SecurityCheckState>(json!({
            "tip": "1111111111111111111111111111111111111111",
            "task": null,
            "agent": null,
            "state": {"state": "passed"}
        }))
        .expect("the baseline check deserializes");
        handle.set_security_check(check);
    }
    let stored = team
        .item(id)
        .and_then(|progress| progress.security.as_ref())
        .expect("the item keeps its check");
    let wire = serde_json::to_value(stored).expect("the stored check serializes");
    assert_eq!(wire.get("fix_passes"), Some(&json!(0)));
    let stale = stored.clone();

    {
        let mut handle = team.item_mut(id).expect("the item exists");
        handle
            .send_back_for_security(
                review(
                    "inv-security",
                    22,
                    ReviewOutcome::Submitted {
                        verdict: ReviewVerdict::RequestChanges,
                        at: at(50),
                    },
                ),
                agent("codex-1"),
                branch("agents/codex-1/item-1-2"),
            )
            .expect("the approved item goes back for a fix pass");
        assert_eq!(handle.fix_passes().len(), 1);
        handle.set_security_check(stale);
    }
    let restamped = team
        .item(id)
        .and_then(|progress| progress.security.as_ref())
        .expect("the item keeps its check");
    let wire = serde_json::to_value(restamped).expect("the stored check serializes");
    assert_eq!(wire.get("fix_passes"), Some(&json!(1)));
}
