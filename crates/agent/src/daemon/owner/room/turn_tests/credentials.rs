//! Carrying-run credentials and repeated snapshot polling tests for room turn commands.
use super::*;
use agent_core::{
    protocol::{ControlToken, FailureKind, RoomTurnAssignment},
    state::RoomId,
};

/// Creates a [`RoomRequest::PollTurn`] with explicit continuation cursors.
fn poll_turn_page(include_context: bool, after: Option<RoomId>, through: Option<RoomId>) -> RoomRequest {
    RoomRequest::PollTurn {
        include_context,
        after,
        through,
    }
}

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

#[tokio::test]
async fn carrying_run_credential_is_issued_on_full_context_poll() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    let part = obtain_credential(&mut owner, "zeta", "invented-token").await;
    assert!(
        part.turn_token.is_some(),
        "full-context PollTurn with SupervisorTurn must issue a carrying-run credential"
    );
    assert_eq!(part.first, first);
    assert!(part.through.is_some(), "initial page must have a through boundary");
    started.writer.close().unwrap();
}

#[tokio::test]
async fn ordinary_supervisor_post_preserves_queued_turn_and_consumes_timestamp_when_credential_exists() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    // Issue a credential so a lease exists.
    let part = obtain_credential(&mut owner, "zeta", "invented-token").await;
    assert!(part.turn_token.is_some());
    // Save the exact queued turn after credential issue.
    let original = owner.parts.store.load().await.unwrap();
    let posted_at = Timestamp::now(&daemon.clock).unwrap();
    // Ordinary supervisor post (no token) before StartTurn.
    ask(&mut owner, post("ordinary-post"), supervisor("zeta"))
        .await
        .unwrap();
    // The queued turn must be unchanged.
    let after = owner.parts.store.load().await.unwrap();
    assert_eq!(
        original.room_turn(),
        after.room_turn(),
        "ordinary supervisor post must preserve the queued turn"
    );
    // The summary poll must still return the same first identifier.
    let after_part = assigned(ask(&mut owner, poll_turn(false), supervisor("zeta")).await.unwrap());
    assert_eq!(after_part.first, first);
    // The outside-part posting timestamp must be consumed.
    let name: agent_core::config::SupervisorName = "zeta".parse().unwrap();
    let posts = owner.room_posts.get(&name).unwrap();
    assert_eq!(
        posts.as_slice(),
        &[posted_at],
        "outside-part post must record the posting timestamp"
    );
    started.writer.close().unwrap();
}

#[tokio::test]
async fn credential_bearing_post_advances_turn_before_start() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    // Obtain a carrying-run credential.
    let part = obtain_credential(&mut owner, "zeta", "invented-token").await;
    let turn_token = part.turn_token.clone().unwrap();
    // Post with the credential before StartTurn — fast-child case.
    ask(
        &mut owner,
        post("fast-child-reply"),
        Authority::SupervisorTurn {
            name: "zeta".parse().unwrap(),
            turn_token: turn_token.clone(),
        },
    )
    .await
    .unwrap();
    // The turn must have advanced to the next supervisor.
    let alpha_part = assigned(ask(&mut owner, poll_turn(false), supervisor("alpha")).await.unwrap());
    assert_eq!(
        alpha_part.first, first,
        "credential-bearing post must advance to the next supervisor"
    );
    started.writer.close().unwrap();
}

#[tokio::test]
async fn after_start_ordinary_post_preserves_running_turn_and_valid_token_post_advances() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    // Issue credential.
    let part = obtain_credential(&mut owner, "zeta", "invented-token").await;
    let turn_token = part.turn_token.clone().unwrap();
    // StartTurn with the issued token — turn becomes Running.
    ask(
        &mut owner,
        start_turn(first.clone(), Timestamp::now(&daemon.clock).unwrap()),
        Authority::SupervisorTurn {
            name: "zeta".parse().unwrap(),
            turn_token: turn_token.clone(),
        },
    )
    .await
    .unwrap();
    // Snapshot the running turn before the ordinary post.
    let running_before = owner.parts.state.room_turn().cloned().unwrap();
    // Ordinary supervisor post (no token) during Running.
    ask(&mut owner, post("ordinary-during-run"), supervisor("zeta"))
        .await
        .unwrap();
    // The running turn must be preserved (not advanced).
    assert_eq!(
        owner.parts.state.room_turn().cloned(),
        Some(running_before),
        "ordinary post during running turn must preserve the turn"
    );
    // Valid-token post during Running must advance.
    ask(
        &mut owner,
        post("credentialed-during-run"),
        Authority::SupervisorTurn {
            name: "zeta".parse().unwrap(),
            turn_token: turn_token.clone(),
        },
    )
    .await
    .unwrap();
    // Turn must have advanced to alpha.
    let alpha_part = assigned(ask(&mut owner, poll_turn(false), supervisor("alpha")).await.unwrap());
    assert_eq!(
        alpha_part.first, first,
        "valid-token post during running turn must advance"
    );
    started.writer.close().unwrap();
}

#[tokio::test]
async fn token_from_zeta_part_must_not_acknowledge_alpha_next_part() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    // Obtain zeta's credential.
    let part = obtain_credential(&mut owner, "zeta", "invented-token").await;
    let zeta_token = part.turn_token.clone().unwrap();
    // Advance past zeta so alpha is queued.
    ask(
        &mut owner,
        post("zeta-done"),
        Authority::SupervisorTurn {
            name: "zeta".parse().unwrap(),
            turn_token: zeta_token.clone(),
        },
    )
    .await
    .unwrap();
    // Zeta's token must not acknowledge alpha's StartTurn.
    let start_result = ask(
        &mut owner,
        start_turn(first.clone(), Timestamp::now(&daemon.clock).unwrap()),
        Authority::SupervisorTurn {
            name: "alpha".parse().unwrap(),
            turn_token: zeta_token.clone(),
        },
    )
    .await;
    assert_eq!(
        start_result.unwrap_err().kind,
        FailureKind::Conflict,
        "zeta's token must not acknowledge alpha's start — Conflict"
    );
    // Zeta's token must not pass alpha's turn.
    let pass_result = ask(
        &mut owner,
        RoomRequest::Pass {
            reason: "trying-with-zeta-token".to_owned().try_into().unwrap(),
        },
        Authority::SupervisorTurn {
            name: "alpha".parse().unwrap(),
            turn_token: zeta_token.clone(),
        },
    )
    .await;
    assert_eq!(
        pass_result.unwrap_err().kind,
        FailureKind::Refused,
        "zeta's token must not pass alpha's turn — Refused"
    );
    started.writer.close().unwrap();
}

#[tokio::test]
async fn repeated_initial_full_context_poll_returns_consistent_new_snapshot() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    // Build 40 human messages so pagination is exercised: with the opening
    // message, 41 total turn entries exceed the 32-entry page limit.
    for i in 0..40 {
        ask(&mut owner, human(&format!("message-{i:02}")), Authority::Owner)
            .await
            .unwrap();
    }
    // Obtain first page with credential.
    let part1 = obtain_credential(&mut owner, "zeta", "invented-token").await;
    assert!(part1.turn_token.is_some(), "first page must issue a credential");
    assert_eq!(part1.first, first);
    assert!(
        part1.more,
        "41 turn entries must paginate beyond the 32-entry page limit"
    );
    let first_page_through = part1.through.clone().unwrap();
    let first_page_credential = part1.turn_token.clone().unwrap();

    // Join another human message, moving the snapshot boundary.
    ask(&mut owner, human("extra-message"), Authority::Owner).await.unwrap();

    // Fresh initial full-context poll: must not refuse and must be a consistent
    // new snapshot whose through bound includes the extra human message.
    let part2 = assigned(
        ask(
            &mut owner,
            poll_turn(true),
            Authority::SupervisorTurn {
                name: "zeta".parse().unwrap(),
                turn_token: first_page_credential.clone(),
            },
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        part2.first, first,
        "fresh initial page must have the same first identifier"
    );
    assert_ne!(
        part2.through.clone().unwrap(),
        first_page_through,
        "fresh initial page must move its through bound past the extra message"
    );
    assert!(
        part2.turn_token.is_some(),
        "fresh initial page must return the carrying-run credential"
    );
    assert!(
        part2.more,
        "fresh initial page must still paginate with 42 turn entries"
    );
    let second_page_through = part2.through.clone().unwrap();
    let second_page_credential = part2.turn_token.clone().unwrap();

    // Continue with its last entry and through bound and returned credential.
    let second_page_last_turn = part2.turn.last().unwrap().id.clone();
    let part2b = assigned(
        ask(
            &mut owner,
            poll_turn_page(true, Some(second_page_last_turn), Some(second_page_through)),
            Authority::SupervisorTurn {
                name: "zeta".parse().unwrap(),
                turn_token: second_page_credential,
            },
        )
        .await
        .unwrap(),
    );
    // The complete snapshot must end with the extra message, not refuse or mix bounds.
    assert!(
        !part2b.more,
        "continuation of the fresh initial page must exhaust its entries"
    );
    assert_eq!(
        part2b.turn.last().unwrap().text.as_str(),
        "extra-message",
        "the fresh snapshot must be complete, ending with the extra message"
    );

    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_restarted_owner_keeps_the_completion_authority_of_the_issued_credential() {
    let (daemon, mut owner, sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    // Issue zeta's carrying-run credential on a full-context poll.
    let part = obtain_credential(&mut owner, "zeta", "invented-token").await;
    let turn_token = part.turn_token.clone().unwrap();
    // Acknowledge the launch with that credential: the part is running.
    let at = Timestamp::now(&daemon.clock).unwrap();
    ask(
        &mut owner,
        start_turn(first.clone(), at),
        Authority::SupervisorTurn {
            name: "zeta".parse().unwrap(),
            turn_token: turn_token.clone(),
        },
    )
    .await
    .unwrap();
    // The saved state keeps the running phase and the first identifier before the restart.
    let saved = owner.parts.store.load().await.unwrap();
    let saved_turn = saved.room_turn().unwrap();
    assert_eq!(
        saved_turn.phase(),
        agent_core::decide::turn::Phase::Running { started: at }
    );
    assert_eq!(saved_turn.first(), &first);
    assert_eq!(
        *saved_turn.current(),
        "zeta".parse::<agent_core::config::SupervisorName>().unwrap()
    );
    // The restart: a new owner reads the saved state, without the lease of the old one.
    drop(owner);
    drop(sinks);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.history = started.history.clone();
    // The credential of the issued run still completes the part after the restart.
    ask(
        &mut owner,
        post("credentialed-after-restart"),
        Authority::SupervisorTurn {
            name: "zeta".parse().unwrap(),
            turn_token: turn_token.clone(),
        },
    )
    .await
    .unwrap();
    // The post is recorded.
    let entry = owner.parts.state.room().last().unwrap();
    assert_eq!(entry.text.as_str(), "credentialed-after-restart");
    assert_eq!(entry.kind, RoomKind::Message);
    // The turn advanced to the next supervisor.
    let turn = owner.parts.state.room_turn().unwrap();
    assert_eq!(
        *turn.current(),
        "alpha".parse::<agent_core::config::SupervisorName>().unwrap(),
        "the issued credential must complete the part after a restart"
    );
    // The next part keeps the first identifier of the turn.
    let alpha_part = assigned(ask(&mut owner, poll_turn(false), supervisor("alpha")).await.unwrap());
    assert_eq!(alpha_part.first, first);
    started.writer.close().unwrap();
}
