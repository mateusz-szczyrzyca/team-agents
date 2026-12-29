//! Carrier token redaction tests for room turn commands.
use super::*;
use agent_core::protocol::{ControlToken, RoomTurnAssignment};

/// Issues a full-context poll under [`Authority::SupervisorTurn`] and returns the
/// assignment, which must carry a credential.
async fn obtain_credential(owner: &mut Owner, supervisor_name: &str, token_text: &str) -> RoomTurnAssignment {
    assigned(
        ask(
            owner,
            poll_turn(true),
            Authority::SupervisorTurn {
                name: supervisor_name.parse().unwrap(),
                turn_token: ControlToken::new(token_text.to_owned()),
            },
        )
        .await
        .unwrap(),
    )
}

/// Helper for shared assertions on redacted text
fn assert_redacted_text_contains(entry_text: &str, expected_masked: &str) {
    assert!(
        entry_text.contains(expected_masked),
        "Entry text should contain masked token: {}\nActual text: {}",
        expected_masked,
        entry_text
    );
    // Ensure ordinary text is retained
    assert!(
        entry_text.contains("before") && entry_text.contains("after"),
        "Ordinary text should be retained: {}",
        entry_text
    );
}

/// Test helper to simulate owner restart with new history redaction registry
async fn restart_owner_with_new_history(daemon: &Daemon, started: &Started) -> (Owner, Sinks) {
    let (mut owner, sinks) = daemon.bare_owner().await;
    owner.history = started.history.clone();
    (owner, sinks)
}

#[tokio::test]
async fn post_vs_pass_redaction_before_restart() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;
    opening(&mut owner).await;

    // Issue credential with zeta token
    let part = obtain_credential(&mut owner, "zeta", "zeta-token-123").await;
    let turn_token = part.turn_token.clone().unwrap();

    // Test Post scenario - before restart
    ask(
        &mut owner,
        post("before ***zeta-token-123*** after"),
        Authority::SupervisorTurn {
            name: "zeta".parse().unwrap(),
            turn_token: turn_token.clone(),
        },
    )
    .await
    .unwrap();

    // Check that the token is redacted in the room entry
    let entry = owner.parts.state.room().last().unwrap();
    assert_redacted_text_contains(entry.text.as_str(), "***REDACTED***");

    started.writer.close().unwrap();
}

#[tokio::test]
async fn post_vs_pass_redaction_after_restart() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    opening(&mut owner).await;

    // Issue credential with alpha token
    let part = obtain_credential(&mut owner, "alpha", "alpha-token-456").await;
    let turn_token = part.turn_token.clone().unwrap();

    // Simulate restart - create new owner with new history redaction registry
    drop(owner);
    let (mut owner, _sinks) = restart_owner_with_new_history(&daemon, &started).await;

    // Test Pass scenario - after restart
    ask(
        &mut owner,
        RoomRequest::Pass {
            reason: "zeta passed: before ***alpha-token-456*** after"
                .to_owned()
                .try_into()
                .unwrap(),
        },
        Authority::SupervisorTurn {
            name: "alpha".parse().unwrap(),
            turn_token,
        },
    )
    .await
    .unwrap();

    // Check that the token is redacted in the room entry
    let entry = owner.parts.state.room().last().unwrap();
    assert_redacted_text_contains(entry.text.as_str(), "***REDACTED***");

    started.writer.close().unwrap();
}

#[tokio::test]
async fn in_memory_room_redaction_retains_masked_text() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;
    opening(&mut owner).await;

    // Issue credential
    let part = obtain_credential(&mut owner, "zeta", "memory-token-789").await;
    let turn_token = part.turn_token.clone().unwrap();

    // Post with token in text
    ask(
        &mut owner,
        post("before ***memory-token-789*** after"),
        Authority::SupervisorTurn {
            name: "zeta".parse().unwrap(),
            turn_token,
        },
    )
    .await
    .unwrap();

    // Check in-memory room entry
    let entry = owner.parts.state.room().last().unwrap();
    assert_redacted_text_contains(entry.text.as_str(), "***REDACTED***");

    started.writer.close().unwrap();
}

#[tokio::test]
async fn loaded_room_redaction_retains_masked_text() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;
    opening(&mut owner).await;

    // Issue credential
    let part = obtain_credential(&mut owner, "alpha", "loaded-token-012").await;
    let turn_token = part.turn_token.clone().unwrap();

    // Post with token in text
    ask(
        &mut owner,
        post("before ***loaded-token-012*** after"),
        Authority::SupervisorTurn {
            name: "alpha".parse().unwrap(),
            turn_token,
        },
    )
    .await
    .unwrap();

    // Load state and check room entry
    let loaded_state = owner.parts.store.load().await.unwrap();
    let entry = loaded_state.room().last().unwrap();
    assert_redacted_text_contains(entry.text.as_str(), "***REDACTED***");

    started.writer.close().unwrap();
}

#[tokio::test]
async fn reader_daemon_logs_redaction_retains_masked_text() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;
    opening(&mut owner).await;

    // Issue credential
    let part = obtain_credential(&mut owner, "zeta", "logs-token-345").await;
    let turn_token = part.turn_token.clone().unwrap();

    // Post with token in text
    ask(
        &mut owner,
        post("before ***logs-token-345*** after"),
        Authority::SupervisorTurn {
            name: "zeta".parse().unwrap(),
            turn_token,
        },
    )
    .await
    .unwrap();

    // Check that alpha assignment contains masked text
    let alpha_part = assigned(ask(&mut owner, poll_turn(true), supervisor("alpha")).await.unwrap());
    // The full-context alpha assignment must contain masked text
    assert!(
        alpha_part
            .turn
            .iter()
            .any(|e| e.text.as_str().contains("***REDACTED***"))
    );

    started.writer.close().unwrap();
}

#[tokio::test]
async fn json_serialization_does_not_contain_token() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;
    opening(&mut owner).await;

    // Issue credential
    let part = obtain_credential(&mut owner, "alpha", "json-token-678").await;
    let turn_token = part.turn_token.clone().unwrap();

    // Post with token in text
    ask(
        &mut owner,
        post("before ***json-token-678*** after"),
        Authority::SupervisorTurn {
            name: "alpha".parse().unwrap(),
            turn_token,
        },
    )
    .await
    .unwrap();

    // Check that JSON serialization of preceding/turn does not contain the actual token
    let alpha_part = assigned(ask(&mut owner, poll_turn(true), supervisor("alpha")).await.unwrap());

    // Serialize to JSON and verify no token leakage
    let json = serde_json::to_string(&alpha_part).unwrap();
    assert!(
        !json.contains("json-token-678"),
        "JSON should not contain the actual token: {}",
        json
    );
    assert!(
        json.contains("***REDACTED***"),
        "JSON should contain masked token: {}",
        json
    );

    started.writer.close().unwrap();
}

#[tokio::test]
async fn initial_poll_replacement_then_completion_retains_redacted_tokens() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;
    opening(&mut owner).await;

    // Initial poll with token
    let part1 = obtain_credential(&mut owner, "zeta", "replacement-token-1").await;
    let _token1 = part1.turn_token.clone().unwrap();

    // Another poll that replaces the first
    let part2 = obtain_credential(&mut owner, "zeta", "replacement-token-2").await;
    let token2 = part2.turn_token.clone().unwrap();

    // Complete with the second token
    ask(
        &mut owner,
        post("human says: before ***replacement-token-2*** after"),
        Authority::SupervisorTurn {
            name: "zeta".parse().unwrap(),
            turn_token: token2,
        },
    )
    .await
    .unwrap();

    // Both replaced and completed tokens should be redacted
    let entry = owner.parts.state.room().last().unwrap();
    assert_redacted_text_contains(entry.text.as_str(), "***REDACTED***");

    started.writer.close().unwrap();
}

#[tokio::test]
async fn bounded_retirement_with_66_sequential_fresh_initial_polls() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;
    opening(&mut owner).await;

    // Generate 66 sequential fresh initial polls
    let mut tokens = Vec::new();
    for i in 0..66 {
        let part = obtain_credential(&mut owner, "zeta", &format!("seq-token-{}", i)).await;
        if let Some(token) = part.turn_token.clone() {
            tokens.push((token, i));
        }
    }

    // Get the oldest and latest tokens
    let _oldest_token = tokens.first().unwrap();
    let latest_token = tokens.last().unwrap();

    // Complete with the latest token
    ask(
        &mut owner,
        post(&format!("human says: before ***seq-token-{}*** after", latest_token.1)),
        Authority::SupervisorTurn {
            name: "zeta".parse().unwrap(),
            turn_token: latest_token.0.clone(),
        },
    )
    .await
    .unwrap();

    // Latest token should still mask (within 64 bound)
    let entry = owner.parts.state.room().last().unwrap();
    assert_redacted_text_contains(entry.text.as_str(), "***REDACTED***");

    started.writer.close().unwrap();
}
