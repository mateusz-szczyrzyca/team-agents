use super::*;
use agent_core::protocol::FailureKind;

#[tokio::test]
async fn supervisor_post_before_start_turn_leaves_queued_turn_unchanged_and_summary_poll_returns_first_id() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    // Supervisor posts before start turn
    ask(&mut owner, post("pre"), supervisor("zeta"))
        .await
        .unwrap();
    // Poll turn should still return the original queued turn
    let part = assigned(ask(&mut owner, poll_turn(false), supervisor("alpha")).await.unwrap());
    assert_eq!(part.first, first);
    // Owner's room_posts should record the supervisor's timestamp
    let name = "zeta".parse().unwrap();
    assert!(owner.room_posts.get(&name).map_or(false, |v| !v.is_empty()));
    started.writer.close().unwrap();
}

#[tokio::test]
async fn supervisor_pass_before_start_turn_is_refused_and_queued_turn_unchanged() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    // Supervisor attempts to pass before start turn
    let result = ask(&mut owner, RoomRequest::Pass { reason: "no comment".to_owned().try_into().unwrap() }, supervisor("zeta"))
        .await;
    assert_eq!(result.unwrap_err().kind, FailureKind::Refused);
    // Poll turn should still return the original queued turn
    let part = assigned(ask(&mut owner, poll_turn(false), supervisor("alpha")).await.unwrap());
    assert_eq!(part.first, first);
    started.writer.close().unwrap();
}

#[tokio::test]
async fn future_start_turn_timestamp_is_refused_and_queued_turn_unchanged_and_summary_poll_returns_it() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    // Advance clock by one minute to get a future timestamp
    daemon.clock.advance(time::Duration::minutes(1));
    let future_ts = Timestamp::now(&daemon.clock).unwrap();
    // Attempt to start turn with future timestamp
    let result = ask(&mut owner, start_turn(first.clone(), future_ts), supervisor("zeta"))
        .await;
    assert_eq!(result.unwrap_err().kind, FailureKind::Refused);
    // Poll turn should still return the original queued turn
    let part = assigned(ask(&mut owner, poll_turn(false), supervisor("alpha")).await.unwrap());
    assert_eq!(part.first, first);
    // Restore clock (optional)
    daemon.clock.advance(time::Duration::minutes(-1));
    started.writer.close().unwrap();
}
