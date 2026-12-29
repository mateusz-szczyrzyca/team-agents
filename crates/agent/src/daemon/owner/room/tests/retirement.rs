//! Ended room credentials leave the live set through bounded retirement.
use super::*;

#[tokio::test]
async fn an_advanced_credential_is_retired() {
    for completion in ["post", "pass", "timeout", "replacement"] {
        let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
        owner.history.use_runtime_secrets(owner.room_secrets.clone());
        owner.room_token_factory = || Ok(ControlToken::new("invented-retired-carrier".into()));
        opening(&mut owner).await;
        let credential = launch(&mut owner, &daemon).await;
        match completion {
            "post" => {
                ask(&mut owner, carried("done", credential.clone()), supervisor("zeta"))
                    .await
                    .unwrap();
            }
            "pass" => {
                ask(
                    &mut owner,
                    RoomRequest::CarriedPass {
                        reason: "done".to_owned().try_into().unwrap(),
                        turn: credential.clone(),
                    },
                    supervisor("zeta"),
                )
                .await
                .unwrap();
            }
            "timeout" => {
                daemon.clock.advance(time::Duration::minutes(11));
                owner
                    .expire_room_turn(Timestamp::now(&daemon.clock).unwrap())
                    .await
                    .unwrap();
            }
            "replacement" => {
                let config = r#"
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
                Arc::get_mut(&mut owner.parts.settings).unwrap().config =
                    agent_core::config::Config::from_toml_str(config).unwrap();
                owner
                    .expire_room_turn(Timestamp::now(&daemon.clock).unwrap())
                    .await
                    .unwrap();
            }
            _ => panic!("unknown completion case: {completion}"),
        }
        assert_eq!(owner.parts.state.room_turn().unwrap().credential(), None);
        // Fill the registry's documented 64-entry expired bound: a retired carrier is then evicted,
        // while a mistakenly live carrier would still mask this outside-turn post.
        for index in 0..64 {
            let token = ControlToken::new(format!("invented-expired-{index}"));
            owner.room_secrets.register(&token);
            owner.room_secrets.retire(&token);
        }
        ask(&mut owner, post(credential.expose()), supervisor("alpha"))
            .await
            .unwrap();
        assert_eq!(
            owner.parts.state.room().last().unwrap().text.as_str(),
            credential.expose(),
            "{completion}"
        );
        started.writer.close().unwrap();
    }
}

#[tokio::test]
async fn a_recovered_part_expires_from_its_first_launch() {
    let (daemon, mut owner, _sinks, started) = setup_turn_test().await;
    opening(&mut owner).await;
    launch(&mut owner, &daemon).await;
    let saved = owner.parts.store.load().await.unwrap();
    let history = owner.history.clone();
    drop(owner);
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner.history = history;
    owner.parts.state = saved;
    daemon.clock.advance(time::Duration::minutes(10));
    owner
        .expire_room_turn(Timestamp::now(&daemon.clock).unwrap())
        .await
        .unwrap();
    assert_eq!(owner.parts.state.room_turn().unwrap().current().as_str(), "alpha");
    assert_eq!(
        owner.parts.state.room_turn().unwrap().phase(),
        agent_core::decide::turn::Phase::Queued
    );
    started.writer.close().unwrap();
}
