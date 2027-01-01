//! A running part belongs to its carrying credential, with legacy name compatibility.
use super::*;
use agent_core::protocol::ControlToken;

async fn launch(owner: &mut Owner, daemon: &Daemon) -> ControlToken {
    let first = owner.parts.state.room_turn().unwrap().first().clone();
    let name = owner.parts.state.room_turn().unwrap().current().to_string();
    let reply = ask(
        owner,
        start_turn(first, Timestamp::now(&daemon.clock).unwrap()),
        supervisor(&name),
    )
    .await
    .unwrap();
    assert!(matches!(&reply, Reply::RoomTurnStarted { .. }), "{reply:?}");
    let Reply::RoomTurnStarted { credential } = reply else {
        panic!("expected a credential acknowledgement: {reply:?}")
    };
    credential
}
fn carried(text: &str, credential: ControlToken) -> RoomRequest {
    RoomRequest::CarriedPost {
        text: text.to_owned().try_into().unwrap(),
        reply_to: None,
        turn: credential,
        request: None,
    }
}

#[tokio::test]
async fn a_refused_pass_explains_the_required_room_credential() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    opening(&mut owner).await;
    launch(&mut owner, &daemon).await;
    for request in [
        RoomRequest::Pass {
            reason: "done".to_owned().try_into().unwrap(),
        },
        RoomRequest::CarriedPass {
            reason: "done".to_owned().try_into().unwrap(),
            turn: ControlToken::new("invented-wrong".into()),
        },
    ] {
        let failure = ask(&mut owner, request, supervisor("zeta")).await.unwrap_err();
        assert_eq!(failure.kind, agent_core::protocol::FailureKind::Refused);
        assert_eq!(
            failure.message,
            "pass requires the current supervisor and its matching room credential"
        );
    }
    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_launch_issues_one_credential_for_the_part() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    opening(&mut owner).await;
    let credential = launch(&mut owner, &daemon).await;
    assert_ne!(credential.expose().len(), 0);
    let saved = owner.parts.store.load().await.unwrap();
    assert_eq!(saved.room_turn().unwrap().credential(), Some(&credential));
    assert_eq!(
        saved.room_turn().unwrap().phase(),
        agent_core::decide::turn::Phase::Running {
            started: Timestamp::now(&daemon.clock).unwrap()
        }
    );
    ask(&mut owner, carried("first", credential.clone()), supervisor("zeta"))
        .await
        .unwrap();
    let next = launch(&mut owner, &daemon).await;
    assert_ne!(credential, next);
    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_repeated_launch_keeps_the_credential_and_the_deadline() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    let credential = launch(&mut owner, &daemon).await;
    let saved = owner.parts.state.room_turn().unwrap().clone();
    daemon.clock.advance(time::Duration::minutes(1));
    let reply = ask(
        &mut owner,
        start_turn(first, Timestamp::now(&daemon.clock).unwrap()),
        supervisor("zeta"),
    )
    .await
    .unwrap();
    assert_eq!(
        reply,
        Reply::Applied {
            tasks: vec![],
            entry: None,
        }
    );
    assert_eq!(owner.parts.state.room_turn(), Some(&saved));
    ask(&mut owner, carried("reply", credential), supervisor("zeta"))
        .await
        .unwrap();
    assert_eq!(owner.parts.state.room_turn().unwrap().current().as_str(), "alpha");
    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_post_without_the_credential_leaves_the_part_open() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    ask(
        &mut owner,
        start_turn(first, Timestamp::now(&daemon.clock).unwrap()),
        supervisor("zeta"),
    )
    .await
    .unwrap();
    let running = owner.parts.state.room_turn().unwrap().clone();
    ask(&mut owner, post("outside"), supervisor("zeta")).await.unwrap();
    assert_eq!(owner.parts.state.room_turn(), Some(&running));
    assert_eq!(
        owner.room_posts.get(&"zeta".parse().unwrap()).unwrap(),
        &[Timestamp::now(&daemon.clock).unwrap()]
    );
    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_wrong_credential_leaves_the_part_open() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    opening(&mut owner).await;
    launch(&mut owner, &daemon).await;
    let running = owner.parts.state.room_turn().unwrap().clone();
    ask(
        &mut owner,
        carried("outside", ControlToken::new("invented-wrong".into())),
        supervisor("zeta"),
    )
    .await
    .unwrap();
    assert_eq!(owner.parts.state.room_turn(), Some(&running));
    assert_eq!(
        owner.room_posts.get(&"zeta".parse().unwrap()).unwrap(),
        &[Timestamp::now(&daemon.clock).unwrap()]
    );
    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_pass_requires_the_credential_and_matching_supervisor() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    opening(&mut owner).await;
    let credential = launch(&mut owner, &daemon).await;
    let running = owner.parts.state.room_turn().unwrap().clone();
    for (name, request) in [
        (
            "zeta",
            RoomRequest::Pass {
                reason: "outside".to_owned().try_into().unwrap(),
            },
        ),
        (
            "zeta",
            RoomRequest::CarriedPass {
                reason: "outside".to_owned().try_into().unwrap(),
                turn: ControlToken::new("wrong".into()),
            },
        ),
        (
            "alpha",
            RoomRequest::CarriedPass {
                reason: "outside".to_owned().try_into().unwrap(),
                turn: credential.clone(),
            },
        ),
    ] {
        assert_eq!(
            ask(&mut owner, request, supervisor(name)).await.unwrap_err().kind,
            agent_core::protocol::FailureKind::Refused
        );
        assert_eq!(owner.parts.state.room_turn(), Some(&running));
    }
    ask(
        &mut owner,
        RoomRequest::CarriedPass {
            reason: "done 世界".to_owned().try_into().unwrap(),
            turn: credential,
        },
        supervisor("zeta"),
    )
    .await
    .unwrap();
    assert_eq!(owner.parts.state.room_turn().unwrap().current().as_str(), "alpha");
    started.writer.close().unwrap();
}

#[tokio::test]
async fn the_carrying_run_completes_its_part_after_a_restart() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    opening(&mut owner).await;
    let credential = launch(&mut owner, &daemon).await;
    let saved = owner.parts.store.load().await.unwrap();
    let history = owner.history.clone();
    drop(owner);
    let (mut restarted, _sinks) = daemon.bare_owner().await;
    restarted.history = history;
    restarted.parts.state = saved;
    daemon.clock.advance(time::Duration::minutes(9));
    ask(&mut restarted, carried("reply", credential), supervisor("zeta"))
        .await
        .unwrap();
    assert_eq!(restarted.parts.state.room_turn().unwrap().current().as_str(), "alpha");
    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_legacy_running_turn_loads_byte_for_byte_and_completes_by_name() {
    let (_daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let before = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../agent-core/tests/fixtures/state-before-turn-credential.json"
    ));
    let state = State::from_json(before).unwrap();
    assert_eq!(state.to_json().unwrap(), before);
    owner.parts.state = state;
    // Use a current launch timestamp so the legacy part is not already expired.
    let mut value = serde_json::to_value(&owner.parts.state).unwrap();
    value["supervision"]["turn"]["phase"]["started"] =
        serde_json::to_value(Timestamp::now(&owner.parts.clock).unwrap()).unwrap();
    owner.parts.state = State::from_json(&value.to_string()).unwrap();
    ask(&mut owner, post("legacy"), supervisor("zeta")).await.unwrap();
    assert_eq!(owner.parts.state.room_turn().unwrap().current().as_str(), "alpha");
    started.writer.close().unwrap();
}

#[path = "retirement.rs"]
mod retirement;
