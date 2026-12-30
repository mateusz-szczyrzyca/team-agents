//! Table tests of the agreement rules and lead rotation.

use super::*;

const OPENED: &str = "2026-12-30T10:00:00Z";
const DEADLINE: &str = "2026-12-30T10:15:00Z";

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn supervisor(name: &str) -> SupervisorName {
    name.parse().unwrap()
}

fn order(names: &[&str]) -> Vec<SupervisorName> {
    names.iter().map(|name| supervisor(name)).collect()
}

fn voter(name: &str) -> Voter {
    Voter::Supervisor(supervisor(name))
}

fn ballot(voter: Voter, vote: Vote) -> Ballot {
    Ballot { voter, vote }
}

fn input<'a>(
    supervisors: &'a [SupervisorName],
    proposer: &'a SupervisorName,
    lead: &'a SupervisorName,
    votes: &'a [Ballot],
    now: &str,
) -> Input<'a> {
    Input {
        supervisors,
        proposer,
        lead,
        votes,
        opened_at: at(OPENED),
        objection_minutes: 15,
        now: at(now),
    }
}

#[test]
fn lead_runs_its_own_proposal_after_the_objection_time() {
    let supervisors = order(&["alpha", "beta", "gamma"]);
    let proposer = supervisor("alpha");
    let lead = supervisor("alpha");
    let votes = [ballot(voter("beta"), Vote::Yes)];

    assert_eq!(
        decide(
            Agreement::Lead,
            &input(&supervisors, &proposer, &lead, &votes, "2026-12-30T10:14:59Z")
        ),
        Outcome::Wait
    );
    assert_eq!(
        decide(
            Agreement::Lead,
            &input(&supervisors, &proposer, &lead, &votes, DEADLINE)
        ),
        Outcome::Run
    );
}

#[test]
fn lead_is_stopped_by_a_no() {
    let supervisors = order(&["alpha", "beta", "gamma"]);
    let proposer = supervisor("alpha");
    let lead = supervisor("alpha");
    let votes = [ballot(voter("beta"), Vote::No)];

    assert_eq!(
        decide(
            Agreement::Lead,
            &input(&supervisors, &proposer, &lead, &votes, "2026-12-30T10:14:59Z")
        ),
        Outcome::Wait
    );
    assert_eq!(
        decide(
            Agreement::Lead,
            &input(&supervisors, &proposer, &lead, &votes, DEADLINE)
        ),
        Outcome::Unresolved
    );
}

#[test]
fn another_proposal_runs_when_the_lead_says_yes() {
    let supervisors = order(&["alpha", "beta", "gamma"]);
    let proposer = supervisor("beta");
    let lead = supervisor("alpha");
    let lead_yes = [ballot(voter("alpha"), Vote::Yes)];
    let lead_no = [ballot(voter("alpha"), Vote::No)];

    assert_eq!(
        decide(
            Agreement::Lead,
            &input(&supervisors, &proposer, &lead, &[], "2026-12-30T10:14:59Z")
        ),
        Outcome::Wait
    );
    assert_eq!(
        decide(
            Agreement::Lead,
            &input(&supervisors, &proposer, &lead, &lead_yes, "2026-12-30T10:01:00Z")
        ),
        Outcome::Run
    );
    assert_eq!(
        decide(
            Agreement::Lead,
            &input(&supervisors, &proposer, &lead, &lead_no, DEADLINE)
        ),
        Outcome::Unresolved
    );
}

#[test]
fn consensus_needs_every_yes() {
    let supervisors = order(&["alpha", "beta", "gamma"]);
    let proposer = supervisor("alpha");
    let lead = supervisor("alpha");
    let partial = [ballot(voter("beta"), Vote::Yes)];
    let every_yes = [ballot(voter("beta"), Vote::Yes), ballot(voter("gamma"), Vote::Yes)];

    assert_eq!(
        decide(
            Agreement::ConsensusOrHuman,
            &input(&supervisors, &proposer, &lead, &partial, "2026-12-30T10:14:59Z")
        ),
        Outcome::Wait
    );
    assert_eq!(
        decide(
            Agreement::ConsensusOrHuman,
            &input(&supervisors, &proposer, &lead, &partial, DEADLINE)
        ),
        Outcome::Unresolved
    );
    assert_eq!(
        decide(
            Agreement::ConsensusOrHuman,
            &input(&supervisors, &proposer, &lead, &every_yes, "2026-12-30T10:01:00Z")
        ),
        Outcome::Run
    );
}

#[test]
fn consensus_unresolved_at_the_deadline() {
    let supervisors = order(&["alpha", "beta", "gamma"]);
    let proposer = supervisor("alpha");
    let lead = supervisor("alpha");
    let votes = [ballot(voter("beta"), Vote::Yes), ballot(voter("gamma"), Vote::No)];

    assert_eq!(
        decide(
            Agreement::ConsensusOrHuman,
            &input(&supervisors, &proposer, &lead, &votes, "2026-12-30T10:14:59Z")
        ),
        Outcome::Wait
    );
    assert_eq!(
        decide(
            Agreement::ConsensusOrHuman,
            &input(&supervisors, &proposer, &lead, &votes, DEADLINE)
        ),
        Outcome::Unresolved
    );
}

#[test]
fn majority_counts_the_proposer() {
    let three = order(&["alpha", "beta", "gamma"]);
    let four = order(&["alpha", "beta", "gamma", "delta"]);
    let proposer = supervisor("alpha");
    let lead = supervisor("alpha");
    let one_other_yes = [ballot(voter("beta"), Vote::Yes)];

    assert_eq!(
        decide(
            Agreement::Majority,
            &input(&three, &proposer, &lead, &one_other_yes, "2026-12-30T10:01:00Z")
        ),
        Outcome::Run
    );
    assert_eq!(
        decide(
            Agreement::Majority,
            &input(&four, &proposer, &lead, &one_other_yes, "2026-12-30T10:01:00Z")
        ),
        Outcome::Wait
    );
    let two_other_yes = [ballot(voter("beta"), Vote::Yes), ballot(voter("gamma"), Vote::Yes)];
    assert_eq!(
        decide(
            Agreement::Majority,
            &input(&four, &proposer, &lead, &two_other_yes, "2026-12-30T10:01:00Z")
        ),
        Outcome::Run
    );
}

#[test]
fn a_tie_is_unresolved() {
    let supervisors = order(&["alpha", "beta"]);
    let proposer = supervisor("alpha");
    let lead = supervisor("alpha");
    let votes = [ballot(voter("beta"), Vote::No)];

    assert_eq!(
        decide(
            Agreement::Majority,
            &input(&supervisors, &proposer, &lead, &votes, "2026-12-30T10:14:59Z")
        ),
        Outcome::Wait
    );
    assert_eq!(
        decide(
            Agreement::Majority,
            &input(&supervisors, &proposer, &lead, &votes, DEADLINE)
        ),
        Outcome::Unresolved
    );
}

#[test]
fn the_lead_passes_on_after_lead_hours() {
    let supervisors = order(&["alpha", "beta", "gamma"]);
    let since = at("2026-12-30T00:00:00Z");

    assert_eq!(
        current_lead(&supervisors, 24, since, at("2026-12-30T00:00:00Z")),
        Some(&supervisors[0])
    );
    assert_eq!(
        current_lead(&supervisors, 24, since, at("2026-12-30T23:59:59Z")),
        Some(&supervisors[0])
    );
    assert_eq!(
        current_lead(&supervisors, 24, since, at("2026-12-31T00:00:00Z")),
        Some(&supervisors[1])
    );
    assert_eq!(
        current_lead(&supervisors, 24, since, at("2027-01-01T00:00:00Z")),
        Some(&supervisors[2])
    );
    assert_eq!(
        current_lead(&supervisors, 24, since, at("2027-01-02T00:00:00Z")),
        Some(&supervisors[0])
    );
    assert_eq!(current_lead(&[], 24, since, at("2026-12-30T00:00:00Z")), None);
}

#[test]
fn the_human_vote_decides_at_once_whatever_the_rule() {
    let supervisors = order(&["alpha", "beta"]);
    let proposer = supervisor("alpha");
    let lead = supervisor("alpha");
    let human_yes = [ballot(Voter::Human, Vote::Yes)];
    let human_no = [ballot(Voter::Human, Vote::No)];
    let other_no = [ballot(voter("beta"), Vote::No)];

    for rule in [Agreement::Lead, Agreement::ConsensusOrHuman, Agreement::Majority] {
        assert_eq!(
            decide(
                rule,
                &input(&supervisors, &proposer, &lead, &human_yes, "2026-12-30T10:00:00Z")
            ),
            Outcome::Run,
            "{rule:?}"
        );
        assert_eq!(
            decide(
                rule,
                &input(&supervisors, &proposer, &lead, &human_no, "2026-12-30T10:00:00Z")
            ),
            Outcome::Drop,
            "{rule:?}"
        );
    }
    let both = [ballot(voter("beta"), Vote::No), ballot(Voter::Human, Vote::Yes)];
    assert_eq!(
        decide(Agreement::Lead, &input(&supervisors, &proposer, &lead, &both, DEADLINE)),
        Outcome::Run
    );
    assert_eq!(
        decide(
            Agreement::Lead,
            &input(&supervisors, &proposer, &lead, &other_no, "2026-12-30T10:00:00Z")
        ),
        Outcome::Wait
    );
}

#[test]
fn a_proposal_from_an_unknown_supervisor_is_dropped() {
    let supervisors = order(&["alpha", "beta"]);
    let unknown = supervisor("gamma");
    let lead = supervisor("alpha");
    let proposer = supervisor("alpha");
    let unknown_lead = supervisor("delta");

    assert_eq!(
        decide(
            Agreement::Lead,
            &input(&supervisors, &unknown, &lead, &[], "2026-12-30T10:00:00Z")
        ),
        Outcome::Drop
    );
    assert_eq!(
        decide(
            Agreement::Lead,
            &input(&supervisors, &proposer, &unknown_lead, &[], "2026-12-30T10:00:00Z")
        ),
        Outcome::Drop
    );
}

#[test]
fn one_supervisor_runs_at_once() {
    let supervisors = order(&["alpha"]);
    let proposer = supervisor("alpha");
    let lead = supervisor("alpha");

    assert_eq!(
        decide(
            Agreement::Lead,
            &input(&supervisors, &proposer, &lead, &[], "2026-12-30T10:00:00Z")
        ),
        Outcome::Run
    );
}

#[test]
fn votes_from_unknown_supervisors_are_ignored() {
    let supervisors = order(&["alpha", "beta", "gamma"]);
    let proposer = supervisor("alpha");
    let lead = supervisor("alpha");
    let votes = [ballot(voter("delta"), Vote::Yes), ballot(voter("gamma"), Vote::No)];

    assert_eq!(
        decide(
            Agreement::Majority,
            &input(&supervisors, &proposer, &lead, &votes, "2026-12-30T10:00:00Z")
        ),
        Outcome::Wait
    );
    assert_eq!(
        decide(
            Agreement::Majority,
            &input(&supervisors, &proposer, &lead, &votes, DEADLINE)
        ),
        Outcome::Unresolved
    );
}

#[test]
fn the_objection_deadline_uses_the_configured_minutes() {
    let supervisors = order(&["alpha", "beta", "gamma"]);
    let proposer = supervisor("alpha");
    let lead = supervisor("alpha");
    let votes = [];
    let before = Input {
        supervisors: &supervisors,
        proposer: &proposer,
        lead: &lead,
        votes: &votes,
        opened_at: at(OPENED),
        objection_minutes: 5,
        now: at("2026-12-30T10:04:59Z"),
    };
    let exact = Input {
        now: at("2026-12-30T10:05:00Z"),
        ..before
    };

    assert_eq!(decide(Agreement::Lead, &before), Outcome::Wait);
    assert_eq!(decide(Agreement::Lead, &exact), Outcome::Run);
}

#[test]
fn the_lead_passes_on_after_the_configured_lead_hours() {
    let supervisors = order(&["alpha", "beta", "gamma"]);
    let since = at("2026-12-30T00:00:00Z");

    assert_eq!(
        current_lead(&supervisors, 6, since, at("2026-12-30T05:59:59Z")),
        Some(&supervisors[0])
    );
    assert_eq!(
        current_lead(&supervisors, 6, since, at("2026-12-30T06:00:00Z")),
        Some(&supervisors[1])
    );
    assert_eq!(
        current_lead(&supervisors, 6, since, at("2026-12-30T18:00:00Z")),
        Some(&supervisors[0])
    );
}

#[test]
fn agreement_and_vote_use_their_configuration_names() {
    let agreements = [
        (Agreement::Lead, "lead"),
        (Agreement::ConsensusOrHuman, "consensus_or_human"),
        (Agreement::Majority, "majority"),
    ];
    for (agreement, name) in agreements {
        assert_eq!(serde_json::to_string(&agreement).unwrap(), format!("\"{name}\""));
        let parsed: Agreement = serde_json::from_str(&format!("\"{name}\"")).unwrap();
        assert_eq!(parsed, agreement);
    }
    let votes = [(Vote::Yes, "yes"), (Vote::No, "no")];
    for (vote, name) in votes {
        assert_eq!(serde_json::to_string(&vote).unwrap(), format!("\"{name}\""));
        let parsed: Vote = serde_json::from_str(&format!("\"{name}\"")).unwrap();
        assert_eq!(parsed, vote);
    }
}
