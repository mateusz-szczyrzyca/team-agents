//! The fix text of a member of a team that publishes each item on its own, against its golden text in
//! `fixtures/role-per-item/`.

#[cfg(test)]
mod harness_member_fix_per_item {
    use std::path::Path;

    use agent_core::prompt::{AutopilotPrompt, PROMPTS_DIR, Variables};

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

    #[test]
    fn a_member_of_a_per_item_team_fixes_its_own_pull_request_on_its_branch() {
        let spec = AutopilotPrompt::ReviewMemberFixPerItem.spec();

        let text = spec.render(&read_prompt(spec.path()), &Variables::new()).unwrap();

        assert_eq!(
            text,
            std::fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/role-per-item/member-fix-per-item.txt"),
            )
            .unwrap()
        );
    }
}
