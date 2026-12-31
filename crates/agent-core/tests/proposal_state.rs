//! The persisted proposals of the room: their identifier and the state that carries them.
use agent_core::protocol::{Command, RoomRequest};
use agent_core::state::{InvalidProposalId, Proposal, ProposalId, RoomAuthor, State};

#[test]
fn a_state_without_proposals_loads_and_saves_byte_for_byte() {
    let before = include_str!("fixtures/state-before-proposals.json");
    let mut state = State::from_json(before).unwrap();
    assert_eq!(state.proposals(), &[]);
    state.set_proposals(Vec::new());
    assert_eq!(state.to_json().unwrap(), before);
    let mut empty = State::new();
    let original = empty.to_json().unwrap();
    empty.set_proposals(Vec::new());
    assert_eq!(empty.to_json().unwrap(), original);
}

/// The proposal as the daemon writes it: a supervisor passes, and a supervisor and the human vote on it.
const PROPOSAL: &str = r#"{
  "id": "P-1",
  "by": "zeta",
  "command": { "command": "room", "action": "pass", "reason": "the part is done" },
  "reason": "the human asked for it",
  "at": "2026-12-28T12:02:00Z",
  "votes": [
    { "by": "supervisor:zeta", "yes": true, "reason": "ja, ich bin einverstanden ☕", "at": "2026-12-28T12:03:00Z" },
    { "by": "human", "yes": false, "reason": "nä, ünïcode é", "at": "2026-12-28T12:04:00Z" }
  ]
}"#;

#[test]
fn a_state_with_a_proposal_round_trips() {
    let before = include_str!("fixtures/state-before-proposals.json");
    let proposal: Proposal = serde_json::from_str(PROPOSAL).unwrap();
    assert_eq!(proposal.by, "zeta".parse().unwrap());
    assert_eq!(
        proposal.command,
        Command::Room(RoomRequest::Pass {
            reason: "the part is done".to_owned().try_into().unwrap(),
        })
    );
    assert_eq!(proposal.reason.as_str(), "the human asked for it");
    assert_eq!(proposal.votes.len(), 2);
    assert_eq!(proposal.votes[0].by, RoomAuthor::Supervisor("zeta".parse().unwrap()));
    assert!(proposal.votes[0].yes);
    assert_eq!(proposal.votes[0].reason.as_str(), "ja, ich bin einverstanden ☕");
    assert_eq!(proposal.votes[1].by, RoomAuthor::Human { login: None });
    assert!(!proposal.votes[1].yes);
    assert_eq!(proposal.votes[1].reason.as_str(), "nä, ünïcode é");
    let mut state = State::from_json(before).unwrap();
    state.set_proposals(vec![proposal.clone()]);
    assert_eq!(state.proposals(), [proposal.clone()].as_slice());
    let encoded = state.to_json().unwrap();
    let mut loaded = State::from_json(&encoded).unwrap();
    assert_eq!(loaded, state);
    assert_eq!(loaded.proposals(), state.proposals());
    loaded.set_proposals(Vec::new());
    assert_eq!(loaded.to_json().unwrap(), before);
}

#[test]
fn the_first_proposal_identifier_is_p1() {
    let first = ProposalId::next(None).unwrap();
    assert_eq!(first.to_string(), "P-1");
}

#[test]
fn a_proposal_identifier_counts_up() {
    let first = ProposalId::next(None).unwrap();
    let second = ProposalId::next(Some(&first)).unwrap();
    assert_eq!(second.to_string(), "P-2");
}

#[test]
fn the_last_proposal_identifier_has_no_successor() {
    let last: ProposalId = "P-18446744073709551615".parse().unwrap();
    assert_eq!(ProposalId::next(Some(&last)), Err(InvalidProposalId));
}

#[test]
fn a_non_canonical_proposal_identifier_is_refused() {
    for value in [
        "",
        "P-0",
        "P--1",
        "P-01",
        "P-",
        "P",
        "p-1",
        "M-1",
        "1",
        "P-18446744073709551616",
        "P-１",
        "P-1é",
    ] {
        assert_eq!(value.parse::<ProposalId>(), Err(InvalidProposalId), "{value}");
    }
}

#[test]
fn serde_refuses_a_non_canonical_proposal_identifier() {
    for value in ["P-0", "P-01", "P-", "p-1", "M-1", "1", "P-18446744073709551616"] {
        assert_eq!(
            serde_json::from_value::<ProposalId>(serde_json::json!(value))
                .unwrap_err()
                .classify(),
            serde_json::error::Category::Data
        );
    }
}

#[test]
fn a_canonical_proposal_identifier_parses_and_round_trips() {
    for value in ["P-1", "P-18446744073709551615"] {
        let id: ProposalId = value.parse().unwrap();
        assert_eq!(id.to_string(), value);
        assert_eq!(
            serde_json::from_value::<ProposalId>(serde_json::json!(value)).unwrap(),
            id
        );
    }
}
