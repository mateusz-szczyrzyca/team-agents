//! Proposal wake text contains only its identity and command name.
use super::*;

#[test]
fn a_proposal_wake_names_the_proposal_and_command() {
    assert_eq!(
        render_event_lines(&[WakeEvent::Proposal {
            id: "P-1".parse().unwrap(),
            command: "answer".into(),
        }]),
        "- proposal P-1: answer\n"
    );
}
