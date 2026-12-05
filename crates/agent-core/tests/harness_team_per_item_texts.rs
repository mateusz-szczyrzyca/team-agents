//! The texts of a team that publishes each item on its own: the items of its team and the briefing of a member's
//! work, against their golden text in `fixtures/role-per-item/` and `fixtures/lead-takes-work/`.

#[cfg(test)]
mod harness_team_per_item_texts {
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

    /// The golden text `name` under `dir`.
    fn golden(dir: &str, name: &str) -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(dir)
                .join(name),
        )
        .unwrap()
    }

    #[test]
    fn the_items_of_a_per_item_team_are_judged_but_not_integrated() {
        let spec = HarnessPrompt::TeamItemsPerItem.spec();

        let text = spec.render(&read_prompt(spec.path()), &Variables::new()).unwrap();

        assert_eq!(text, golden("role-per-item", "team-items-per-item.txt"));
    }

    #[test]
    fn the_lead_of_a_per_item_team_does_not_use_the_members_branch() {
        let spec = HarnessPrompt::LeadBriefingPerItem.spec();
        let values = [
            ("reason", "no_status"),
            ("task", "task-20261121-101500-k2m4"),
            ("base", "main"),
            ("branch", "agents/claude-1/task-20261121-101500-k2m4-1.1"),
            ("commits", "- 1a2b3c4d Add the parser"),
            ("uncommitted", "- draft.txt\n- notes/żółw.md"),
            (
                "snapshot",
                "refs/agents/snapshots/round-20261121-101400-a1b2/task-20261121-101500-k2m4/1",
            ),
            ("plan", "- [x] 1 Read the code\n- [>] 2 Write the parser"),
            ("runs", "- 2026-11-21 10:14 claude-1: no status"),
            ("runs_left_out", ""),
            ("answers", "- Question 1, Which parser?: ok"),
            ("answers_left_out", ""),
            ("left_out", ""),
            ("messages", "- #12 inv-opus:\n  Look at the cache first."),
        ]
        .iter()
        .try_fold(Variables::new(), |values, (name, value)| values.with(name, *value))
        .unwrap();

        let text = spec.render(&read_prompt(spec.path()), &values).unwrap();

        assert_eq!(text, golden("lead-takes-work", "lead-briefing-per-item.txt"));
    }
}
