//! A checker receives the request bound to its reviewed commit and private document.

use super::*;
use crate::daemon::owner::rounds::prompts::{Addition, sections_for};
use crate::daemon::owner::rounds::security::SECURITY_DOCUMENT;
use crate::daemon::owner::start::Context;
use agent_core::prompt::AutopilotPrompt;
use agent_core::prompt::Variables;

#[tokio::test]
async fn security_checker_receives_the_security_request() {
    let daemon = approved("always");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let team = owner.parts.state.team(&team_id(0)).unwrap();
    let check = team.item("1.1".parse().unwrap()).unwrap().security.as_ref().unwrap();
    let task = check.task.as_ref().unwrap();
    let working = daemon.home.worktree_dir(team.repo(), task);
    let document = daemon.home.task_dir(task).join(SECURITY_DOCUMENT);
    let texts = agent_runtime::autopilot_prompts::AutopilotPrompts::load(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        owner.parts.settings.config.language(),
    )
    .await
    .unwrap();
    let expected = texts
        .render(
            AutopilotPrompt::SecurityRequest,
            &Variables::new()
                .with("pr", "1")
                .unwrap()
                .with("head", check.tip.as_str())
                .unwrap()
                .with("base", "main")
                .unwrap()
                .with("document", document.to_str().unwrap())
                .unwrap()
                .with("item", "1.1")
                .unwrap(),
        )
        .unwrap();
    let ctx = Context {
        state: &owner.parts.state,
        settings: &owner.parts.settings,
        texts: &owner.parts.texts,
        team_texts: &owner.parts.team_texts,
        question_texts: &owner.parts.question_texts,
        rules: &owner.parts.rules,
        home: owner.parts.store.home(),
        clock: &owner.parts.clock,
        why: owner.reasons.get(task),
        autopilot: Some(&texts),
        checks: None,
    };
    let found = owner.parts.state.find_task(task).unwrap();
    assert_eq!(
        sections_for(&ctx, &texts, &found, &working, ctx.why).await.unwrap(),
        Some(Addition::Append(expected))
    );
}

#[tokio::test]
async fn a_reused_checker_receives_the_request_of_its_current_item() {
    let daemon = approved("always");
    super::scenarios::configure_only_agent(&daemon, "inv-z");
    let (mut owner, _sinks) = daemon.bare_owner().await;
    super::scenarios::approve_second_item(&mut owner.parts.state);
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    let first = super::scenarios::checker_of(&owner, "1.1");
    {
        let (_, mut member) = owner.parts.state.find_task_mut(&first).unwrap();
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
    owner
        .ask_security_checks(&team_id(0), &mut Look::default())
        .await
        .unwrap();
    assert_eq!(super::scenarios::checker_of(&owner, "1.2"), first);
    let tip = owner
        .parts
        .state
        .team(&team_id(0))
        .unwrap()
        .item("1.2".parse().unwrap())
        .unwrap()
        .security
        .as_ref()
        .unwrap()
        .tip
        .clone();
    let texts = agent_runtime::autopilot_prompts::AutopilotPrompts::load(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../prompts"),
        owner.parts.settings.config.language(),
    )
    .await
    .unwrap();
    let document = daemon.home.task_dir(&first).join(SECURITY_DOCUMENT);
    let expected = texts
        .render(
            AutopilotPrompt::SecurityRequest,
            &Variables::new()
                .with("pr", "1")
                .unwrap()
                .with("head", tip.as_str())
                .unwrap()
                .with("base", "main")
                .unwrap()
                .with("document", document.to_str().unwrap())
                .unwrap()
                .with("item", "1.2")
                .unwrap(),
        )
        .unwrap();
    let ctx = Context {
        state: &owner.parts.state,
        settings: &owner.parts.settings,
        texts: &owner.parts.texts,
        team_texts: &owner.parts.team_texts,
        question_texts: &owner.parts.question_texts,
        rules: &owner.parts.rules,
        home: owner.parts.store.home(),
        clock: &owner.parts.clock,
        why: owner.reasons.get(&first),
        autopilot: Some(&texts),
        checks: None,
    };
    let found = owner.parts.state.find_task(&first).unwrap();
    let working = daemon.home.worktree_dir(&"team-agents".parse().unwrap(), &first);
    assert_eq!(
        sections_for(&ctx, &texts, &found, &working, ctx.why).await.unwrap(),
        Some(Addition::Append(expected))
    );
}
