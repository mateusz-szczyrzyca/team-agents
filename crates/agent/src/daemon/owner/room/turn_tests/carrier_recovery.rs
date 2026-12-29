//! Completion authority remains bound to the carrying run across owner restarts.
use super::*;
use agent_core::{
    decide::turn::Phase,
    protocol::{ControlToken, FailureKind},
};

/// Authenticates zeta with a particular carrying-run credential.
fn carrying(token: ControlToken) -> Authority {
    Authority::SupervisorTurn {
        name: "zeta".parse().unwrap(),
        turn_token: token,
    }
}

/// A pass whose reason can be checked in the daemon's turn entry.
fn pass() -> RoomRequest {
    RoomRequest::Pass {
        reason: "recovered carrier passed".to_owned().try_into().unwrap(),
    }
}

/// Restarts after launch, rejects an unrelated post and passes, then completes with the issued token.
async fn recover_and_complete(unrelated: Authority) {
    let (daemon, mut owner, sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    let part = assigned(
        ask(
            &mut owner,
            poll_turn(true),
            carrying(ControlToken::new("initial-run".into())),
        )
        .await
        .unwrap(),
    );
    let token = part.turn_token.unwrap();
    let at = Timestamp::now(&daemon.clock).unwrap();
    ask(&mut owner, start_turn(first.clone(), at), carrying(token.clone()))
        .await
        .unwrap();
    let saved = owner.parts.store.load().await.unwrap();
    let running = saved.room_turn().cloned();
    assert_eq!(running.as_ref().unwrap().phase(), Phase::Running { started: at });
    assert_eq!(running.as_ref().unwrap().first(), &first);
    drop(owner);
    drop(sinks);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.history = started.history.clone();
    assert_eq!(owner.parts.state.room_turn(), running.as_ref());

    ask(&mut owner, post("unrelated run after restart"), unrelated)
        .await
        .unwrap();
    let entry = owner.parts.state.room().last().unwrap();
    assert_eq!(entry.kind, RoomKind::Message);
    assert_eq!(entry.text.as_str(), "unrelated run after restart");
    assert_eq!(
        owner.parts.state.room_turn(),
        running.as_ref(),
        "an unrelated post must preserve the running part"
    );
    assert_eq!(owner.parts.store.load().await.unwrap().room_turn(), running.as_ref());
    for authority in [carrying(ControlToken::new("wrong-run".into())), supervisor("zeta")] {
        assert_eq!(
            ask(&mut owner, pass(), authority).await.unwrap_err().kind,
            FailureKind::Refused
        );
        assert_eq!(owner.parts.state.room_turn(), running.as_ref());
    }

    ask(&mut owner, pass(), carrying(token.clone()))
        .await
        .expect("the issued carrier must retain its completion authority");
    let entry = owner.parts.state.room().last().unwrap();
    assert_eq!(entry.kind, RoomKind::Turn);
    assert_eq!(entry.from, RoomAuthor::Daemon);
    assert!(entry.text.as_str().contains("recovered carrier passed"));
    let next = owner.parts.state.room_turn().cloned();
    assert_eq!(
        next.as_ref().unwrap().current(),
        &"alpha".parse::<agent_core::config::SupervisorName>().unwrap()
    );
    assert_eq!(next.as_ref().unwrap().phase(), Phase::Queued);
    assert_eq!(next.as_ref().unwrap().first(), &first);
    assert_eq!(
        ask(&mut owner, pass(), carrying(token)).await.unwrap_err().kind,
        FailureKind::Refused
    );
    assert_eq!(owner.parts.state.room_turn(), next.as_ref());
    started.writer.close().unwrap();
}

#[tokio::test]
async fn supervisor_post_with_wrong_token_preserves_turn() {
    recover_and_complete(carrying(ControlToken::new("wrong-run".into()))).await;
}

#[tokio::test]
async fn supervisor_post_with_missing_token_preserves_turn() {
    recover_and_complete(supervisor("zeta")).await;
}
