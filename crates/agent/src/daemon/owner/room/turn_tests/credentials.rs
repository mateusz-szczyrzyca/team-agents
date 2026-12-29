//! Repeated snapshot polling tests for room turn commands.

use super::*;
use agent_core::state::RoomId;

/// Creates a [`RoomRequest::PollTurn`] with explicit continuation cursors.
fn poll_turn_page(include_context: bool, after: Option<RoomId>, through: Option<RoomId>) -> RoomRequest {
    RoomRequest::PollTurn {
        include_context,
        after,
        through,
    }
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
    // Obtain the first page.
    let part1 = assigned(ask(&mut owner, poll_turn(true), supervisor("zeta")).await.unwrap());
    assert_eq!(part1.first, first);
    assert!(
        part1.more,
        "41 turn entries must paginate beyond the 32-entry page limit"
    );
    let first_page_through = part1.through.clone().unwrap();

    // Join another human message, moving the snapshot boundary.
    ask(&mut owner, human("extra-message"), Authority::Owner).await.unwrap();

    // Fresh initial full-context poll: must not refuse and must be a consistent
    // new snapshot whose through bound includes the extra human message.
    let part2 = assigned(ask(&mut owner, poll_turn(true), supervisor("zeta")).await.unwrap());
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
        part2.more,
        "fresh initial page must still paginate with 42 turn entries"
    );
    let second_page_through = part2.through.clone().unwrap();

    // Continue with its last entry and through bound.
    let second_page_last_turn = part2.turn.last().unwrap().id.clone();
    let part2b = assigned(
        ask(
            &mut owner,
            poll_turn_page(true, Some(second_page_last_turn), Some(second_page_through)),
            supervisor("zeta"),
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
