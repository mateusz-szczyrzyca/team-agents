//! The question to the human after the last step when the team's lead cannot use a member's work, rendered with the
//! variables of `last_step_spec()`.

#[cfg(test)]
mod harness_last_step_no_lead_question {
    use std::path::Path;

    use agent_core::prompt::{HarnessPrompt, PROMPTS_DIR, Variables};
    use agent_core::questions::QuestionsFile;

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

    /// The question rendered with the values of the last-step tests.
    fn rendered() -> String {
        let spec = HarnessPrompt::NoticeLastStepNoLead.spec();
        let values = Variables::new()
            .with("task", "task-20261121-101500-k2m4")
            .unwrap()
            .with("agent", "claude-2")
            .unwrap()
            .with("held", "claude-1, żółw-agent")
            .unwrap()
            .with("reason", "no_status")
            .unwrap();
        spec.render(&read_prompt(spec.path()), &values).unwrap()
    }

    #[test]
    fn stopping_leaves_the_work_in_its_worktree_for_the_human_because_the_lead_cannot_use_it() {
        let text = rendered();

        assert!(
            text.contains(
                "b) stop the task — nothing more runs on it; its work stays in its worktree and on its branch, and its \
                 item waits for you (the lead of this team cannot use a member's work);"
            ),
            "{text}"
        );
        assert!(
            text.contains("any answer other than a), `ok` included, stops the task too"),
            "{text}"
        );
        assert!(!text.contains("goes to its lead"), "{text}");
    }

    #[test]
    fn the_question_is_a_questions_file_the_harness_reads() {
        let file = QuestionsFile::parse(&rendered()).expect("a questions file of one question");

        assert_eq!(file.entries().len(), 1);
    }
}
