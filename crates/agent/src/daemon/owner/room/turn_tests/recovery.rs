//! Recovery of a persisted room turn after its supervisors change in the configuration.
use super::*;
use agent_core::config::{Config, SupervisorName};
use std::sync::Arc;

/// A valid replacement configuration: full sandbox and required control token, only supervisor `alpha`.
const ONLY_ALPHA: &str = r#"
[agents.normal]
cli = "codex"

[investigators.inv]
cli = "claude"

[tiers]
normal = ["normal"]

[control]
require_token = true

[sandbox]
mode = "full"

[supervisors.alpha]
cli = "claude"
"#;

/// A valid replacement configuration: full sandbox and required control token, no supervisor.
const NONE: &str = r#"
[agents.normal]
cli = "codex"

[investigators.inv]
cli = "claude"

[tiers]
normal = ["normal"]

[control]
require_token = true

[sandbox]
mode = "full"
"#;

/// A valid replacement configuration: full sandbox and required control token, only supervisor `zeta`.
const ONLY_ZETA: &str = r#"
[agents.normal]
cli = "codex"

[investigators.inv]
cli = "claude"

[tiers]
normal = ["normal"]

[control]
require_token = true

[sandbox]
mode = "full"

[supervisors.zeta]
cli = "claude"
"#;

#[tokio::test]
async fn a_reloaded_queued_turn_advances_to_the_remaining_supervisor_after_its_current_is_removed() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    let reloaded = owner.parts.store.load().await.unwrap();
    owner.parts.state = reloaded;
    let settings = Arc::get_mut(&mut owner.parts.settings).unwrap();
    settings.config = Config::from_toml_str(ONLY_ALPHA).unwrap();
    owner
        .expire_room_turn(Timestamp::now(&daemon.clock).unwrap())
        .await
        .unwrap();
    let part = assigned(ask(&mut owner, poll_turn(false), supervisor("alpha")).await.unwrap());
    assert_eq!(part.first, first);
    let entry = owner.parts.state.room().last().unwrap();
    assert_eq!(entry.kind, RoomKind::Turn);
    assert_eq!(entry.from, RoomAuthor::Daemon);
    assert!(entry.text.as_str().contains("zeta"));
    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_reloaded_queued_turn_closes_and_notes_everyone_when_all_supervisors_are_removed() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let _opened = opening(&mut owner).await;
    let reloaded = owner.parts.store.load().await.unwrap();
    owner.parts.state = reloaded;
    let settings = Arc::get_mut(&mut owner.parts.settings).unwrap();
    settings.config = Config::from_toml_str(NONE).unwrap();
    owner
        .expire_room_turn(Timestamp::now(&daemon.clock).unwrap())
        .await
        .unwrap();
    assert!(owner.parts.state.room_turn().is_none());
    let notes: Vec<&str> = owner
        .parts
        .state
        .room()
        .iter()
        .filter(|entry| entry.kind == RoomKind::Turn && entry.from == RoomAuthor::Daemon)
        .map(|entry| entry.text.as_str())
        .collect();
    assert!(notes.iter().any(|text| text.contains("zeta")));
    assert!(notes.iter().any(|text| text.contains("alpha")));
    started.writer.close().unwrap();
}

#[tokio::test]
async fn a_reloaded_running_turn_keeps_its_launch_and_closes_when_the_removed_supervisor_was_remaining() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    let first = opening(&mut owner).await.first;
    let at = Timestamp::now(&daemon.clock).unwrap();
    let credential = carrying(
        ask(&mut owner, start_turn(first.clone(), at), supervisor("zeta"))
            .await
            .unwrap(),
    );
    let reloaded = owner.parts.store.load().await.unwrap();
    owner.parts.state = reloaded;
    let settings = Arc::get_mut(&mut owner.parts.settings).unwrap();
    settings.config = Config::from_toml_str(ONLY_ZETA).unwrap();
    owner
        .expire_room_turn(Timestamp::now(&daemon.clock).unwrap())
        .await
        .unwrap();
    let turn = owner.parts.state.room_turn().unwrap();
    let zeta: SupervisorName = "zeta".parse().unwrap();
    assert_eq!(*turn.current(), zeta);
    assert_eq!(turn.phase(), agent_core::decide::turn::Phase::Running { started: at });
    assert_eq!(turn.first(), &first);
    let notes: Vec<&str> = owner
        .parts
        .state
        .room()
        .iter()
        .filter(|entry| entry.kind == RoomKind::Turn && entry.from == RoomAuthor::Daemon)
        .map(|entry| entry.text.as_str())
        .collect();
    assert!(notes.iter().any(|text| text.contains("alpha")));
    ask(&mut owner, carried_post("reply", credential), supervisor("zeta"))
        .await
        .unwrap();
    assert!(owner.parts.state.room_turn().is_none());
    started.writer.close().unwrap();
}
