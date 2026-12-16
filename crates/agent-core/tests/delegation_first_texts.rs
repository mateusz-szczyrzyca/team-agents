//! The texts that make an agent give a simple step to a worker first and rate its own worker results at once.

/// The five role texts that keep a plan: the member, the solo agent and the coordinator, each in both team modes.
const ROLE_TEXTS: [(&str, &str); 5] = [
    ("member", include_str!("../../../prompts/harness/run/role-member.md")),
    ("solo", include_str!("../../../prompts/harness/run/role-solo.md")),
    (
        "coordinator",
        include_str!("../../../prompts/harness/run/role-coordinator.md"),
    ),
    (
        "member-per-item",
        include_str!("../../../prompts/harness/run/role-member-per-item.md"),
    ),
    (
        "coordinator-per-item",
        include_str!("../../../prompts/harness/run/role-coordinator-per-item.md"),
    ),
];

#[test]
fn every_role_with_a_plan_is_told_to_give_simple_steps_first() {
    for (role, text) in ROLE_TEXTS {
        assert!(
            text.contains("Before you start a step yourself, mark it `By: worker`"),
            "the {role}'s text does not tell it to mark a simple step `By: worker` before it starts it"
        );
        assert!(
            text.contains(
                "Rate every done result of your own `delegate` request at once with `delegation_feedback`"
            ),
            "the {role}'s text does not tell it to rate its own `delegate` results at once"
        );
    }
}

#[test]
fn a_coordinator_is_told_to_plan_worker_parts() {
    let text = include_str!("../../../prompts/harness/run/role-coordinator.md");

    assert!(
        text.contains("Give a part that is only mechanical work tier `worker`"),
        "the coordinator's text does not tell it to give a mechanical part tier `worker`"
    );
}

#[test]
fn the_plan_prompt_names_by_and_after() {
    let text = include_str!("../../../prompts/harness/run/plan.md");

    assert!(
        text.contains("one `By: worker` line"),
        "the plan prompt does not name the `By: worker` line of a step"
    );
    assert!(
        text.contains("one `After:` line"),
        "the plan prompt does not name the `After:` line of a step"
    );
}

#[test]
fn the_team_context_does_not_send_a_bare_lookup_with_a_plan() {
    for (context, text) in [
        (
            "context",
            include_str!("../../../prompts/harness/team/context.md"),
        ),
        (
            "context-per-item",
            include_str!("../../../prompts/harness/team/context-per-item.md"),
        ),
    ] {
        assert!(
            text.contains("with a plan, as a `By: worker` step"),
            "the {context}'s text still sends a lookup to `delegate` while a plan exists"
        );
    }
}
