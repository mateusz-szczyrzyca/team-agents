//! Recorded settlements of proposals: an optional field that leaves states written before it byte for byte.
use agent_core::state::{ProposalId, ProposalSettlement, Settlement, State};

#[test]
fn a_state_with_proposals_before_settlements_loads_and_saves_byte_for_byte() {
    let before = include_str!("fixtures/state-with-proposal-before-settlements.json");
    let mut state = State::from_json(before).unwrap();
    let id: ProposalId = "P-1".parse().unwrap();
    assert_eq!(state.proposals().len(), 1);
    assert_eq!(state.proposal_settlement(&id), None);
    assert_eq!(state.proposal_settlements(), &[]);
    state.set_proposal_settlements(Vec::new());
    assert_eq!(state.to_json().unwrap(), before);
}

#[test]
fn a_settlement_round_trips_and_clears_without_changing_the_proposals() {
    let before = include_str!("fixtures/state-with-proposal-before-settlements.json");
    let mut state = State::from_json(before).unwrap();
    let proposals = state.proposals().to_vec();
    let id: ProposalId = "P-1".parse().unwrap();
    for settlement in [Settlement::Agreed, Settlement::Dropped] {
        state.set_proposal_settlements(vec![ProposalSettlement {
            id: id.clone(),
            settlement,
        }]);
        assert_eq!(state.proposal_settlement(&id), Some(settlement));
        let encoded = state.to_json().unwrap();
        let mut loaded = State::from_json(&encoded).unwrap();
        assert_eq!(loaded, state);
        assert_eq!(loaded.proposal_settlement(&id), Some(settlement));
        assert_eq!(loaded.proposals(), proposals.as_slice());
        loaded.set_proposal_settlements(Vec::new());
        assert_eq!(loaded.to_json().unwrap(), before);
    }
}

#[test]
fn a_settlement_is_written_as_snake_case_words() {
    let mut state = State::from_json(include_str!("fixtures/state-with-proposal-before-settlements.json")).unwrap();
    state.set_proposal_settlements(vec![ProposalSettlement {
        id: "P-1".parse().unwrap(),
        settlement: Settlement::Dropped,
    }]);
    let encoded = state.to_json().unwrap();
    assert!(encoded.contains("\"settlement\": \"dropped\""), "{encoded}");
}
