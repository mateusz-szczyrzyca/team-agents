//! Stable names of stop causes in daemon logs.

use super::StopCause;

#[test]
fn stop_causes_have_stable_snake_case_names_and_display() {
    for (cause, name) in [
        (StopCause::Human, "human"),
        (StopCause::CommitCut, "commit_cut"),
        (StopCause::RoundOverdue, "round_overdue"),
        (StopCause::LeadShift, "lead_shift"),
        (StopCause::Swap, "swap"),
        (StopCause::OutsideRound, "outside_round"),
        (StopCause::SilentOpinion, "silent_opinion"),
        (StopCause::Investigation, "investigation"),
    ] {
        assert_eq!(cause.as_str(), name);
        assert_eq!(cause.to_string(), name);
    }
}
