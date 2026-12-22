//! Tests of how a refusal of a stage question is judged against the approved tips of its items.

use agent_core::ids::ItemId;

use crate::daemon::owner::rounds::stages_question_tests::{
    approve_at, before_merge_question, checkout_of, commit_on, shared_approved_pr as approved_pr,
    shared_stage_owner as stage_owner,
};
use crate::fixtures::team_id;

/// A refusal of a `before_pr_merged` question applies to the item whose approved tip is in the merge it judges: the
/// approved tip is the parent of the gated merge result, not the merge itself.
#[tokio::test]
async fn a_refusal_applies_to_the_items_whose_approved_tip_is_in_the_merge_it_judges() {
    let (daemon, owner, _sinks, tip) = stage_owner(0, false).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let merge = commit_on(&checkout_of(&daemon), &tip, "merge of the base");
    let question = before_merge_question(&merge, approved_pr(&owner).number);

    let pending = owner.pending_refusal(&team, &question, &lead).await.unwrap();

    assert_eq!(
        pending.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        vec!["1.1".parse::<ItemId>().unwrap()],
        "the item approved at the tip of the merge is refused"
    );
}

/// A review of a newer tip after the merge makes the refused findings stale: the item is not sent back by them.
#[tokio::test]
async fn a_refusal_is_not_applied_to_an_item_approved_at_a_newer_tip_than_its_merge() {
    let (daemon, mut owner, _sinks, tip) = stage_owner(0, false).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let merge = commit_on(&checkout_of(&daemon), &tip, "merge of the base");
    let newer = commit_on(&checkout_of(&daemon), &tip, "a fix after the merge");
    approve_at(&mut owner, &newer);
    let question = before_merge_question(&merge, approved_pr(&owner).number);

    let pending = owner.pending_refusal(&team, &question, &lead).await.unwrap();

    assert!(
        pending.is_empty(),
        "a newer approved tip is not refused by the old findings"
    );
}
