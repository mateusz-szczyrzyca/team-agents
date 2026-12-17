//! The texts of a gate given to a worker to read, against the files of `prompts/harness/team/`: the worker's request and
//! the holder's message say what to do and carry the variables they name.

#[cfg(test)]
mod gate_triage_prompts {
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
    fn gate_triage_texts_render_with_their_variables() {
        let request_spec = TeamPrompt::GateTriageRequest.spec();
        assert_eq!(request_spec.path(), "harness/team/gate-triage-request.md");
        assert_eq!(request_spec.variables(), &["task", "head", "log"]);
        let holder_spec = TeamPrompt::GateEndedTriage.spec();
        assert_eq!(holder_spec.path(), "harness/team/gate-ended-triage.md");
        assert_eq!(holder_spec.variables(), &["head", "log", "request"]);

        let request_values = Variables::new()
            .with("task", "task-1")
            .unwrap()
            .with("head", "abc123")
            .unwrap()
            .with("log", "tasks/task-1/gate-2.log")
            .unwrap();
        let request = request_spec
            .render(&file_text(TeamPrompt::GateTriageRequest), &request_values)
            .unwrap();
        assert!(request.contains("tasks/task-1/gate-2.log"), "{request}");
        assert!(request.contains("commit nothing"), "{request}");
        assert!(!request.contains("{{"), "{request}");

        let holder_values = Variables::new()
            .with("head", "abc123")
            .unwrap()
            .with("log", "tasks/task-1/gate-2.log")
            .unwrap()
            .with("request", "7")
            .unwrap();
        let holder = holder_spec
            .render(&file_text(TeamPrompt::GateEndedTriage), &holder_values)
            .unwrap();
        assert!(holder.contains("wait_for_message"), "{holder}");
        assert!(holder.contains("H7"), "{holder}");
        assert!(!holder.contains("{{"), "{holder}");
    }
}
