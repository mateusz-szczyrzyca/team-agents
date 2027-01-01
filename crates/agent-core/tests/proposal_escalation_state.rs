//! Escalations of proposals: an optional field that leaves states written before it byte for byte.
use agent_core::state::{ProposalId, ProposalSettlement, Settlement, State};

/// The state of a proposal that was settled as dropped, written before proposals were escalated to the human.
const BEFORE: &str = include_str!("fixtures/state-with-proposal-before-escalations.json");

#[test]
fn a_state_with_settlements_before_escalations_loads_and_saves_byte_for_byte() {
    let mut state = State::from_json(BEFORE).unwrap();
    let id: ProposalId = "P-1".parse().unwrap();
    assert_eq!(state.proposal_settlement(&id), Some(Settlement::Dropped));
    assert_eq!(state.proposal_escalations(), &[]);
    state.set_proposal_escalations(Vec::new());
    assert_eq!(state.to_json().unwrap(), BEFORE);
}

#[test]
fn an_escalation_round_trips_and_clears_without_changing_the_settlements() {
    let mut state = State::from_json(BEFORE).unwrap();
    let id: ProposalId = "P-1".parse().unwrap();
    let settlements: Vec<ProposalSettlement> = state.proposal_settlements().to_vec();
    state.set_proposal_escalations(vec![id.clone()]);
    let encoded = state.to_json().unwrap();
    let mut loaded = State::from_json(&encoded).unwrap();
    assert_eq!(loaded, state);
    assert_eq!(loaded.proposal_escalations(), std::slice::from_ref(&id));
    assert_eq!(loaded.proposal_settlements(), settlements.as_slice());
    loaded.set_proposal_escalations(Vec::new());
    assert_eq!(loaded.to_json().unwrap(), BEFORE);
}

#[test]
fn an_escalation_is_written_as_a_list_of_proposal_ids() {
    let mut state = State::from_json(BEFORE).unwrap();
    state.set_proposal_escalations(vec!["P-1".parse().unwrap()]);
    let encoded = state.to_json().unwrap();
    assert!(encoded.contains("\"escalations\": [\n"), "{encoded}");
    assert!(encoded.contains("\"P-1\""), "{encoded}");
}
