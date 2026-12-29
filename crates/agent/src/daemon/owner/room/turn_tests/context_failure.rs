//! Recovery of a queued room turn when its retained context cannot be read.
use super::*;
use agent_core::config::SupervisorName;

#[tokio::test]
async fn a_poll_with_unavailable_retained_context_skips_and_advances() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    std::fs::rename(
        daemon.home.history_file(),
        daemon.home.root().join("held-history.db"),
    )
    .unwrap();
    assert_eq!(
        ask(&mut owner, poll_turn(true), supervisor("zeta")).await.unwrap(),
        Reply::RoomTurn { assignment: None }
    );
    let turn = owner.parts.state.room_turn().unwrap();
    let alpha: SupervisorName = "alpha".parse().unwrap();
    assert_eq!(*turn.current(), alpha);
    assert_eq!(turn.first(), &first);
    let entry = owner.parts.state.room().last().unwrap();
    assert_eq!(entry.kind, RoomKind::Turn);
    assert_eq!(entry.from, RoomAuthor::Daemon);
    assert!(entry.text.as_str().contains("zeta"));
    assert!(entry.text.as_str().contains("unavailable"));
    started.writer.close().unwrap();
}
