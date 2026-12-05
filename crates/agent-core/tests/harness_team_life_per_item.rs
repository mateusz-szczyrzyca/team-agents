//! The texts of a team's life in a team that publishes each item on its own, against their golden text in
//! `fixtures/role-per-item/`.

#[cfg(test)]
mod harness_team_life_per_item {
    use std::path::Path;

    use agent_core::prompt::{PROMPTS_DIR, TeamPrompt, Variables};

    /// The text of the catalog's file `path`.
    fn read_prompt(path: &str) -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../")
                .join(PROMPTS_DIR)
                .join(path),
        )
        .unwrap()
    }

    /// The golden text `name`.
    fn golden(name: &str) -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/role-per-item")
                .join(name),
        )
        .unwrap()
    }

    /// The text of `id`, rendered with `values`.
    fn render(id: TeamPrompt, values: &[(&str, &str)]) -> String {
        let spec = id.spec();
        let values = values
            .iter()
            .try_fold(Variables::new(), |values, (name, value)| values.with(name, *value))
            .unwrap();
        spec.render(&read_prompt(spec.path()), &values).unwrap()
    }

    /// The values of a team of `claude-1`, a member of `inv-opus`, on its item branch.
    const CONTEXT: &[(&str, &str)] = &[
        ("team", "team-20261121-101500-k2m4"),
        ("coordinator", "inv-opus"),
        ("members", "claude-1"),
        ("workers", "glm-1"),
        ("branch", "agents/claude-1/task-20261121-101500-k2m4-1.1"),
        ("base", "main"),
    ];

    /// The values of an item for `claude-1`.
    const ASSIGNMENT: &[(&str, &str)] = &[
        ("item_id", "1.2"),
        ("branch", "agents/claude-1/task-20261121-101500-k2m4-1.1"),
        ("base", "main"),
    ];

    /// The values of the notice that `claude-1` finished item `1.1`.
    const FINISHED: &[(&str, &str)] = &[
        ("member", "claude-1"),
        ("item", "1.1"),
        ("branch", "agents/claude-1/task-20261121-101500-k2m4-1.1"),
    ];

    /// The values of the notice that `claude-1` finished work that is no item.
    const FINISHED_PLAIN: &[(&str, &str)] = &[
        ("member", "claude-1"),
        ("branch", "agents/claude-1/task-20261121-101500-k2m4-1.1"),
    ];

    #[test]
    fn the_context_of_a_per_item_team_reads_branches_but_does_not_merge_them() {
        assert_eq!(
            render(TeamPrompt::ContextPerItem, CONTEXT),
            golden("context-per-item.txt")
        );
    }

    #[test]
    fn an_assignment_in_a_per_item_team_gives_the_item_its_own_branch_and_gate() {
        assert_eq!(
            render(TeamPrompt::AssignmentPerItem, ASSIGNMENT),
            golden("assignment-per-item.txt")
        );
    }

    #[test]
    fn a_finished_item_is_announced_as_its_own_pull_request() {
        assert_eq!(
            render(TeamPrompt::MemberFinishedPerItem, FINISHED),
            golden("bus-member-finished-per-item.txt")
        );
    }

    #[test]
    fn finished_work_without_an_item_is_announced_as_its_own_pull_request() {
        assert_eq!(
            render(TeamPrompt::MemberFinishedPlainPerItem, FINISHED_PLAIN),
            golden("bus-member-finished-plain-per-item.txt")
        );
    }
}
