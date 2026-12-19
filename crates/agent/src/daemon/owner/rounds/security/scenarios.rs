//! Security policy and threat-document launch contracts.

use super::*;

#[tokio::test]
async fn no_check_starts_when_check_is_off() {
    let daemon = approved("off");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let before = owner.parts.state.clone();
    let mut look = Look::default();
    owner.ask_security_checks(&team_id(0), &mut look).await.unwrap();
    assert_eq!(owner.parts.state, before);
    assert!(!look.changed);
}

#[tokio::test]
async fn the_configured_agents_are_used_when_set() {
    let daemon = approved("always");
    daemon.configure("[investigators.inv-z]\ncli = \"claude\"\n");
    let path = daemon.home.config_file();
    let config = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        config.replace("check = \"always\"", "check = \"always\"\nagents = [\"inv-z\"]"),
    )
    .unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let check = team.item("1.1".parse().unwrap()).unwrap().security.as_ref().unwrap();
    assert_eq!(check.agent.as_ref().unwrap().as_str(), "inv-z");
}

#[tokio::test]
async fn the_document_is_copied_into_the_checkers_task_directory() {
    let daemon = approved("always");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let check = team.item("1.1".parse().unwrap()).unwrap().security.as_ref().unwrap();
    let copy = daemon
        .home
        .task_dir(check.task.as_ref().unwrap())
        .join("security-threats.md");
    let copied = std::fs::read_to_string(copy);
    assert!(
        matches!(&copied, Ok(text) if text == "Read every changed path."),
        "{copied:?}"
    );
}

#[tokio::test]
async fn a_missing_document_starts_no_run() {
    let daemon = approved("always");
    std::fs::remove_file(daemon.home.root().join("threats.md")).unwrap();
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let before = owner.parts.state.clone();
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    assert_eq!(owner.parts.state, before);
}

#[tokio::test]
async fn the_checker_is_not_a_crew_member_nor_a_reviewer_of_the_last_pass() {
    for (name, number) in [("inv-opus", 1), ("inv-codex", 4)] {
        let daemon = approved("always");
        daemon.configure(&format!("[investigators.{name}]\ncli = \"claude\"\n"));
        let path = daemon.home.config_file();
        let config = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            &path,
            config.replace(
                "check = \"always\"",
                &format!("check = \"always\"\nagents = [\"{name}\"]"),
            ),
        )
        .unwrap();
        let (mut owner, _sinks) = daemon.bare_owner().await;
        let (_, mut member) = owner.parts.state.find_task_mut(&task(number)).unwrap();
        member.transition(agent_core::status::TaskStatus::Running).unwrap();
        member.transition(agent_core::status::TaskStatus::Waiting).unwrap();
        let before = owner.parts.state.clone();
        owner
            .ask_security_checks(&team_id(0), &mut Look::default())
            .await
            .unwrap();
        assert_eq!(owner.parts.state, before, "{name}");
    }
}

#[tokio::test]
async fn a_settled_check_of_the_reviewed_tip_is_not_started_again() {
    let daemon = approved("always");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let checker = owner
        .parts
        .state
        .team(&team_id(0))
        .unwrap()
        .item("1.1".parse().unwrap())
        .unwrap()
        .security
        .as_ref()
        .unwrap()
        .task
        .clone()
        .unwrap();
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&checker).unwrap();
        member.transition(agent_core::status::TaskStatus::Running).unwrap();
        member.transition(agent_core::status::TaskStatus::Waiting).unwrap();
    }
    {
        let mut team = owner.parts.state.team_mut(&team_id(0)).unwrap();
        let mut item = team.item_mut("1.1".parse().unwrap()).unwrap();
        let mut check = item.security.clone().unwrap();
        check.state = SecurityState::Passed;
        item.set_security_check(check);
    }
    let before = owner.parts.state.clone();
    let reasons = owner.reasons.clone();
    let mut look = Look::default();
    let result = owner.ask_security_checks(&team_id(0), &mut look).await;
    assert!(matches!(&result, Ok(())), "{result:?}");
    assert_eq!(owner.parts.state, before);
    assert_eq!(owner.reasons, reasons);
    assert!(!look.changed);
}

#[tokio::test]
async fn security_merge_waits_for_a_verdict_of_the_reviewed_tip() {
    let daemon = approved("always");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    let id = "1.1".parse().unwrap();
    let tip = "0123456789012345678901234567890123456789".parse().unwrap();
    assert!(!owner.security_merge_ready(&team_id(0), &[id], &tip));
    for (state, expected) in [
        (SecurityState::Running, false),
        (SecurityState::Passed, true),
        (SecurityState::Allowed, true),
        (SecurityState::Skipped, true),
        (SecurityState::Blocked, false),
        (SecurityState::Refused, false),
        (
            SecurityState::AskingHuman {
                question: std::num::NonZeroU32::MIN,
            },
            false,
        ),
    ] {
        owner
            .parts
            .state
            .team_mut(&team_id(0))
            .unwrap()
            .item_mut(id)
            .unwrap()
            .set_security_check(agent_core::state::SecurityCheckState {
                tip: tip.clone(),
                task: None,
                agent: None,
                state: state.clone(),
            });
        assert_eq!(
            owner.security_merge_ready(&team_id(0), &[id], &tip),
            expected,
            "{state:?}"
        );
        let other = "1123456789012345678901234567890123456789".parse().unwrap();
        assert!(!owner.security_merge_ready(&team_id(0), &[id], &other), "{state:?}");
    }
}

#[tokio::test]
async fn security_merge_does_not_wait_when_checks_are_off() {
    let daemon = approved("off");
    let (owner, _sinks) = daemon.bare_owner().await;
    assert!(owner.security_merge_ready(
        &team_id(0),
        &["1.1".parse().unwrap()],
        &"0123456789012345678901234567890123456789".parse().unwrap(),
    ));
}
