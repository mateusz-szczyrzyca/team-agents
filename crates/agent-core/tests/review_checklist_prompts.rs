//! The texts of the worker's checklist before a review, against the files of `prompts/harness/team/`: the worker's request
//! and the lead's report say what to do and carry the variables they name.

#[cfg(test)]
mod review_checklist_prompts {
    use std::path::Path;

    use agent_core::prompt::{PROMPTS_DIR, TeamPrompt, Variables};

    /// The text of `prompt` as the file of the catalog holds it.
    fn file_text(prompt: TeamPrompt) -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../")
                .join(PROMPTS_DIR)
                .join(prompt.spec().path()),
        )
        .unwrap()
    }

    #[test]
    fn checklist_texts_render_with_their_variables() {
        let request_spec = TeamPrompt::ReviewChecklistRequest.spec();
        assert_eq!(request_spec.path(), "harness/team/review-checklist-request.md");
        assert_eq!(request_spec.variables(), &["title", "checklist", "base", "head"]);
        let report_spec = TeamPrompt::ReviewChecklistReport.spec();
        assert_eq!(report_spec.path(), "harness/team/review-checklist-report.md");
        assert_eq!(report_spec.variables(), &["title", "report"]);

        let request_values = Variables::new()
            .with("title", "Checklist before the review of 1.1, first round")
            .unwrap()
            .with("checklist", "docs/review-checklist.md")
            .unwrap()
            .with("base", "main")
            .unwrap()
            .with("head", "abc123")
            .unwrap();
        let request = request_spec
            .render(&file_text(TeamPrompt::ReviewChecklistRequest), &request_values)
            .unwrap();
        assert!(request.contains("docs/review-checklist.md"), "{request}");
        assert!(request.contains("NO FLAGS"), "{request}");
        assert!(request.contains("commit nothing"), "{request}");
        assert!(!request.contains("{{"), "{request}");

        let report_values = Variables::new()
            .with("title", "Checklist before the review of 1.1, first round")
            .unwrap()
            .with("report", "FLAGS: 1\n1. crates/agent-core/src/config.rs:12 missing docs")
            .unwrap();
        let report = report_spec
            .render(&file_text(TeamPrompt::ReviewChecklistReport), &report_values)
            .unwrap();
        assert!(report.contains("STATUS: DONE"), "{report}");
        assert!(report.contains("FLAGS: 1"), "{report}");
        assert!(!report.contains("{{"), "{report}");
    }
}
