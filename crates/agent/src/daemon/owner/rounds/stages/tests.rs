//! Tests of the stage checks that hold a merge: the log of a hold, once for each stage and tip.

use agent_core::config::StageName;

use crate::daemon::owner::rounds::stages_question_tests::{
    shared_approved_pr as approved_pr, shared_stage_owner as stage_owner,
};
use crate::fixtures::team_id;

/// A hold of each stage at one tip is logged once for each stage, under the stage that holds.
#[tokio::test]
async fn a_hold_of_each_stage_at_one_tip_is_logged_once_under_its_own_stage() {
    use crate::daemon::owner::fixture::LogEvents;
    use tracing_subscriber::layer::SubscriberExt;

    let (_daemon, mut owner, _sinks, tip) = stage_owner(0, false).await;
    let team = team_id(0);
    let lead = owner.lead_of(&team).unwrap();
    let pr = approved_pr(&owner);
    let logs = LogEvents::default();
    let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));

    for stage in [
        StageName::BeforePrMerged,
        StageName::BeforePrMerged,
        StageName::AfterPrPublished,
        StageName::AfterPrPublished,
    ] {
        owner.note_stage_limit_held(&team, &lead, &pr, &tip, stage, &[]);
    }

    let stages: Vec<String> = logs
        .named("checks_decided")
        .into_iter()
        .filter(|row| row.get("outcome").map(String::as_str) == Some("stage_limit_held"))
        .filter_map(|row| row.get("stage").cloned())
        .collect();
    assert_eq!(stages, vec!["before_pr_merged", "after_pr_published"]);
}
