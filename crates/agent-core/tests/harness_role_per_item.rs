//! The role texts of a team that publishes each item on its own, against their golden text in
//! `fixtures/role-per-item/`.

#[cfg(test)]
mod harness_role_per_item {
    use std::path::Path;

    use agent_core::prompt::{HarnessPrompt, PROMPTS_DIR, Variables};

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

    /// The text of `id`, rendered with no variables.
    fn render(id: HarnessPrompt) -> String {
        let spec = id.spec();
        spec.render(&read_prompt(spec.path()), &Variables::new()).unwrap()
    }

    #[test]
    fn a_coordinator_of_a_per_item_team_is_told_the_harness_publishes_each_item() {
        assert_eq!(
            render(HarnessPrompt::RoleCoordinatorPerItem),
            golden("role-coordinator-per-item.txt")
        );
    }

    #[test]
    fn a_member_of_a_per_item_team_is_told_to_work_only_on_its_item_branch() {
        assert_eq!(
            render(HarnessPrompt::RoleMemberPerItem),
            golden("role-member-per-item.txt")
        );
    }
}
