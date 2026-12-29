use super::*;
use agent_core::protocol::FailureKind;

#[tokio::test]
async fn supervisor_post_before_start_turn_leaves_queued_turn_unchanged_and_summary_poll_returns_first_id() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    // Save the original queued turn for comparison
    let original_queued = owner.parts.store.load().await.unwrap();
    let posted_at = Timestamp::now(&_daemon.clock).unwrap();
    // Supervisor posts before start turn
    ask(&mut owner, post("pre"), supervisor("zeta")).await.unwrap();
    // Compare the exact original queued turn after the request
    let updated_queued = owner.parts.store.load().await.unwrap();
    assert_eq!(original_queued.room_turn(), updated_queued.room_turn());
    // Poll turn should still return the original queued turn
    let part = assigned(ask(&mut owner, poll_turn(false), supervisor("zeta")).await.unwrap());
    assert_eq!(part.first, first);
    // Owner's room_posts should record the supervisor's timestamp
    let name = "zeta".parse().unwrap();
    assert!(owner.room_posts.get(&name).is_some_and(|v| !v.is_empty()));
    // Verify the exact recorded posting timestamp
    let posts = owner.room_posts.get(&name).unwrap();
    assert_eq!(posts.as_slice(), &[posted_at]);
    started.writer.close().unwrap();
}

#[tokio::test]
async fn supervisor_pass_before_start_turn_is_refused_and_queued_turn_unchanged() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    let original_queued = owner.parts.state.room_turn().cloned();
    // Save the original room entries for comparison
    let original_entries: Vec<_> = owner.parts.state.room().iter().cloned().collect();
    // Supervisor attempts to pass before start turn
    let result = ask(
        &mut owner,
        RoomRequest::Pass {
            reason: "no comment".to_owned().try_into().unwrap(),
        },
        supervisor("zeta"),
    )
    .await;
    assert_eq!(result.unwrap_err().kind, FailureKind::Refused);
    // Compare the original room entries after the refused request
    let updated_entries: Vec<_> = owner.parts.state.room().iter().cloned().collect();
    assert_eq!(original_entries, updated_entries);
    assert_eq!(original_queued.as_ref(), owner.parts.state.room_turn());
    // Poll turn should still return the original queued turn
    let part = assigned(ask(&mut owner, poll_turn(false), supervisor("zeta")).await.unwrap());
    assert_eq!(part.first, first);
    started.writer.close().unwrap();
}

#[tokio::test]
async fn future_start_turn_timestamp_is_refused_and_queued_turn_unchanged_and_summary_poll_returns_it() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    // Save the original queued turn for comparison
    let original_queued = owner.parts.store.load().await.unwrap();
    // Advance clock by one minute to get a future timestamp
    _daemon.clock.advance(time::Duration::minutes(1));
    let future = Timestamp::now(&_daemon.clock).unwrap();
    _daemon.clock.advance(time::Duration::minutes(-1));
    // Attempt to start turn with future timestamp
    let result = ask(&mut owner, start_turn(first.clone(), future), supervisor("zeta")).await;
    assert_eq!(result.unwrap_err().kind, FailureKind::Refused);
    // Compare the exact original queued turn after the request
    let updated_queued = owner.parts.store.load().await.unwrap();
    assert_eq!(original_queued.room_turn(), updated_queued.room_turn());
    // Poll turn should still return the original queued turn
    let part = assigned(ask(&mut owner, poll_turn(false), supervisor("zeta")).await.unwrap());
    assert_eq!(part.first, first);
    started.writer.close().unwrap();
}
