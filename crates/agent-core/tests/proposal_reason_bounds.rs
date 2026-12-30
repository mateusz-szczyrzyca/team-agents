//! Persisted proposal and vote reasons share the room text byte limit.
use agent_core::state::{Proposal, Vote};
use serde_json::error::Category::Data;
use serde_json::json;

/// Maximum number of UTF-8 bytes in a room reason.
const REASON_LIMIT: usize = 16 * 1024;

#[test]
fn proposal_reason_rejects_16385_byte_ascii() {
    // 16385 bytes ASCII string
    let too_long = "x".repeat(REASON_LIMIT + 1);
    let proposal_json = json!({
        "id": "P-1",
        "by": "zeta",
        "command": { "command": "room", "action": "pass", "reason": "test" },
        "reason": too_long,
        "at": "2026-12-28T12:02:00Z",
        "votes": []
    });

    let err = serde_json::from_value::<Proposal>(proposal_json).unwrap_err();
    assert_eq!(err.classify(), Data);
}

#[test]
fn proposal_reason_rejects_16386_byte_multibyte() {
    // 8193 é characters = 16386 bytes in UTF-8
    let too_long = "é".repeat(8193);
    let proposal_json = json!({
        "id": "P-1",
        "by": "zeta",
        "command": { "command": "room", "action": "pass", "reason": "test" },
        "reason": too_long,
        "at": "2026-12-28T12:02:00Z",
        "votes": []
    });

    let err = serde_json::from_value::<Proposal>(proposal_json).unwrap_err();
    assert_eq!(err.classify(), Data);
}

#[test]
fn proposal_reason_accepts_empty() {
    let proposal_json = json!({
        "id": "P-1",
        "by": "zeta",
        "command": { "command": "room", "action": "pass", "reason": "test" },
        "reason": "",
        "at": "2026-12-28T12:02:00Z",
        "votes": []
    });

    let proposal = serde_json::from_value::<Proposal>(proposal_json).unwrap();
    assert_eq!(proposal.reason.as_str(), "");

    // Test reserialization works
    let reserialized = serde_json::to_value(&proposal).unwrap();
    assert_eq!(reserialized["reason"].as_str().unwrap(), "");
}

#[test]
fn proposal_reason_accepts_exactly_16384_byte_ascii() {
    let exactly_limit = "x".repeat(REASON_LIMIT);
    let proposal_json = json!({
        "id": "P-1",
        "by": "zeta",
        "command": { "command": "room", "action": "pass", "reason": "test" },
        "reason": exactly_limit,
        "at": "2026-12-28T12:02:00Z",
        "votes": []
    });

    let proposal = serde_json::from_value::<Proposal>(proposal_json).unwrap();
    assert_eq!(proposal.reason.as_str(), exactly_limit);

    // Test reserialization works
    let reserialized = serde_json::to_value(&proposal).unwrap();
    assert_eq!(reserialized["reason"].as_str().unwrap(), exactly_limit);
}

#[test]
fn proposal_reason_accepts_exactly_16384_byte_utf8() {
    // 8192 é characters = 16384 bytes in UTF-8
    let exactly_limit = "é".repeat(8192);
    let proposal_json = json!({
        "id": "P-1",
        "by": "zeta",
        "command": { "command": "room", "action": "pass", "reason": "test" },
        "reason": exactly_limit,
        "at": "2026-12-28T12:02:00Z",
        "votes": []
    });

    let proposal = serde_json::from_value::<Proposal>(proposal_json).unwrap();
    assert_eq!(proposal.reason.as_str(), exactly_limit);

    // Test reserialization works
    let reserialized = serde_json::to_value(&proposal).unwrap();
    assert_eq!(reserialized["reason"].as_str().unwrap(), exactly_limit);
}

#[test]
fn vote_reason_rejects_16385_byte_ascii() {
    // 16385 bytes ASCII string
    let too_long = "x".repeat(REASON_LIMIT + 1);
    let vote_json = json!({
        "by": "supervisor:zeta",
        "yes": true,
        "reason": too_long,
        "at": "2026-12-28T12:03:00Z"
    });

    let err = serde_json::from_value::<Vote>(vote_json).unwrap_err();
    assert_eq!(err.classify(), Data);
}

#[test]
fn vote_reason_rejects_16386_byte_multibyte() {
    // 8193 é characters = 16386 bytes in UTF-8
    let too_long = "é".repeat(8193);
    let vote_json = json!({
        "by": "supervisor:zeta",
        "yes": true,
        "reason": too_long,
        "at": "2026-12-28T12:03:00Z"
    });

    let err = serde_json::from_value::<Vote>(vote_json).unwrap_err();
    assert_eq!(err.classify(), Data);
}

#[test]
fn vote_reason_accepts_empty() {
    let vote_json = json!({
        "by": "supervisor:zeta",
        "yes": true,
        "reason": "",
        "at": "2026-12-28T12:03:00Z"
    });

    let vote = serde_json::from_value::<Vote>(vote_json).unwrap();
    assert_eq!(vote.reason.as_str(), "");

    // Test reserialization works
    let reserialized = serde_json::to_value(&vote).unwrap();
    assert_eq!(reserialized["reason"].as_str().unwrap(), "");
}

#[test]
fn vote_reason_accepts_exactly_16384_byte_ascii() {
    let exactly_limit = "x".repeat(REASON_LIMIT);
    let vote_json = json!({
        "by": "supervisor:zeta",
        "yes": true,
        "reason": exactly_limit,
        "at": "2026-12-28T12:03:00Z"
    });

    let vote = serde_json::from_value::<Vote>(vote_json).unwrap();
    assert_eq!(vote.reason.as_str(), exactly_limit);

    // Test reserialization works
    let reserialized = serde_json::to_value(&vote).unwrap();
    assert_eq!(reserialized["reason"].as_str().unwrap(), exactly_limit);
}

#[test]
fn vote_reason_accepts_exactly_16384_byte_utf8() {
    // 8192 é characters = 16384 bytes in UTF-8
    let exactly_limit = "é".repeat(8192);
    let vote_json = json!({
        "by": "supervisor:zeta",
        "yes": true,
        "reason": exactly_limit,
        "at": "2026-12-28T12:03:00Z"
    });

    let vote = serde_json::from_value::<Vote>(vote_json).unwrap();
    assert_eq!(vote.reason.as_str(), exactly_limit);

    // Test reserialization works
    let reserialized = serde_json::to_value(&vote).unwrap();
    assert_eq!(reserialized["reason"].as_str().unwrap(), exactly_limit);
}
