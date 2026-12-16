//! The texts that tell an agent to send a read-only question with one checkable answer to a worker
//! before it asks an investigator.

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
fn every_role_prompt_sends_simple_questions_to_a_worker_first() {
    for (role, text) in ROLE_TEXTS {
        assert!(
            text.contains("Send a read-only question with one checkable answer to a worker first"),
            "the {role}'s text does not send a simple question to a worker first"
        );
        assert!(
            text.contains("request_investigation"),
            "the {role}'s text does not keep `request_investigation` for a question that needs judgment"
        );
    }
}

#[test]
fn the_investigator_paragraph_names_the_worker_first() {
    for (role, text) in ROLE_TEXTS {
        assert!(
            text.contains("Ask a worker first when the question is one of fact"),
            "the {role}'s text does not say to ask a worker first when the question is one of fact"
        );
    }
}

#[test]
fn every_role_prompt_sends_the_question_as_a_plan_step() {
    for (role, text) in ROLE_TEXTS {
        assert!(
            text.contains("add a look-up step to your plan"),
            "the {role}'s text does not send the question as a plan step"
        );
        assert!(
            !text.contains("no plan step"),
            "the {role}'s text still sends the question with no plan step, which the bus refuses for an agent with a plan"
        );
    }
}
