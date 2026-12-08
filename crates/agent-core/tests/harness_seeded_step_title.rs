//! The texts about the worker steps the harness seeds into a plan tell the agent to keep each step's title as it is:
//! the harness compares the title, and a shortened or annotated title sends the run back (#345's round, 08.12).

#[cfg(test)]
mod harness_seeded_step_title {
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

    /// `prompt` rendered with the one value `name` = `value`.
    fn rendered(prompt: HarnessPrompt, name: &str, value: &str) -> String {
        let spec = prompt.spec();
        let values = Variables::new().with(name, value).unwrap();
        spec.render(&read_prompt(spec.path()), &values).unwrap()
    }

    #[test]
    fn the_seeding_notice_says_to_keep_the_titles_word_for_word() {
        let text = rendered(HarnessPrompt::PlanSeeded, "item_id", "3.1");

        assert!(
            text.contains("Keep the title of every step of stage 1 word for word"),
            "{text}"
        );
    }

    #[test]
    fn the_send_back_says_the_title_must_match_word_for_word() {
        let text = rendered(HarnessPrompt::PlanWorkerStepDropped, "step", "1.1");

        assert!(text.contains("Step 1.1 came from the task file"), "{text}");
        assert!(
            text.contains("its title word for word as the harness seeded it"),
            "{text}"
        );
    }
}
