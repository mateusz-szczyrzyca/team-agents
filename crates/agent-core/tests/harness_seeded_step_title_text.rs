//! The catalog text for a dropped seeded step's title puts the seeded title on its own line so the agent can copy it
//! word for word (#907).

#[cfg(test)]
mod harness_seeded_step_title_text {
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

    #[test]
    fn the_seeded_title_text_shows_the_title_on_its_own_line() {
        let title = "Create `changes/next.md` — żółć";
        let spec = HarnessPrompt::PlanWorkerStepTitle.spec();
        let values = Variables::new()
            .with("step", "1.1")
            .unwrap()
            .with("title", title)
            .unwrap();

        let text = spec.render(&read_prompt(spec.path()), &values).unwrap();

        assert!(text.contains("step 1.1"), "{text}");
        assert_eq!(text.lines().last(), Some(title), "{text}");
    }
}
