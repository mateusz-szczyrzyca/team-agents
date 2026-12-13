//! The reason text of a briefing whose task got a new session because its round went past `[limits] round_minutes`,
//! against its golden text in `fixtures/round-overdue/`.

#[cfg(test)]
mod harness_round_overdue_prompt {
    use std::path::Path;

    use agent_core::prompt::{HarnessPrompt, PROMPTS_DIR, Variables};

    fn read_prompt(path: &str) -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../")
                .join(PROMPTS_DIR)
                .join(path),
        )
        .unwrap()
    }

    fn golden(name: &str) -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/round-overdue")
                .join(name),
        )
        .unwrap()
    }

    fn render(pairs: &[(&str, &str)]) -> String {
        let spec = HarnessPrompt::BriefingRoundOverdue.spec();
        let values = pairs.iter().fold(Variables::new(), |values, (name, value)| {
            values.with(name, *value).unwrap()
        });
        spec.render(&read_prompt(spec.path()), &values).unwrap()
    }

    #[test]
    fn the_round_overdue_reason_renders_as_its_golden_text() {
        let text = render(&[
            ("round", "round-20261120-090000-abcd"),
            ("item", "1.2"),
            ("minutes", "130"),
            ("limit", "120"),
        ]);

        assert_eq!(text, golden("briefing-round-overdue.txt"));
    }

    fn render_notice(pairs: &[(&str, &str)]) -> String {
        let spec = HarnessPrompt::NoticeRoundOverdue.spec();
        let values = pairs.iter().fold(Variables::new(), |values, (name, value)| {
            values.with(name, *value).unwrap()
        });
        spec.render(&read_prompt(spec.path()), &values).unwrap()
    }

    #[test]
    fn the_round_overdue_question_renders_as_its_golden_text() {
        let text = render_notice(&[
            ("round", "round-20261120-090000-abcd"),
            ("item", "1.2"),
            ("minutes", "150"),
            ("limit", "120"),
            ("agent", "member-alpha"),
        ]);

        assert_eq!(text, golden("notice-round-overdue.txt"));
    }

    #[test]
    fn the_round_overdue_reason_names_its_round_and_the_limit_it_went_past() {
        let text = render(&[
            ("round", "round-20261120-090000-abcd"),
            ("item", "1.2"),
            ("minutes", "130"),
            ("limit", "120"),
        ]);

        assert!(text.contains("round-20261120-090000-abcd"), "{text}");
        assert!(text.contains("went on 130 minutes"), "{text}");
        assert!(text.contains("`[limits] round_minutes = 120`"), "{text}");
    }
}
