//! The text a member or coordinator is told on the bus at the checkpoint that finds its plan unreadable.

use std::path::Path;

use agent_core::prompt::{HarnessPrompt, PROMPTS_DIR, Variables};

/// The error of the parser that the text of the tests quotes, with its line.
const ERROR: &str = "line 4: invalid path in Check: exists";

#[test]
fn plan_unreadable_now_renders_the_text_of_the_brief_with_the_error_of_the_parser() {
    let spec = HarnessPrompt::PlanUnreadableNow.spec();
    let template = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../")
            .join(PROMPTS_DIR)
            .join(spec.path()),
    )
    .unwrap();

    let text = spec
        .render(&template, &Variables::new().with("error", ERROR).unwrap())
        .unwrap();

    assert_eq!(
        text,
        "Your plan `.agent/plan.md` does not read: line 4: invalid path in Check: exists\n\
         The harness reads it at every checkpoint and keeps nothing of it while it does not read. Fix the file now, \
         before your next commit. A `Check: exists PATH` takes a path from the repository's root, never an absolute \
         path.\n"
    );
}
