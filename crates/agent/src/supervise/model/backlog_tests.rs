//! Proposal backlog wake text names its inclusive identifier range.
use super::*;

#[test]
fn a_proposal_backlog_wake_names_the_range_and_its_uncertainty() {
    assert_eq!(
        render_event_lines(&[WakeEvent::ProposalBacklog {
            first: "P-17".parse().expect("test first proposal id is valid"),
            last: "P-40".parse().expect("test last proposal id is valid"),
        }]),
        "- proposals P-17 through P-40: additional saved proposals; this range may include your own or settled proposals\n"
    );
}
