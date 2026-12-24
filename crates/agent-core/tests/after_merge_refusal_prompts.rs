//! The texts of the notices about a refused follow-up of a failed `after_pr_merged` check: the question that is still
//! open tells the refusal again with the answer; the question that was already answered is not asked again.

use std::path::Path;

use agent_core::prompt::{PROMPTS_DIR, TeamPrompt, Variables};

/// Renders `prompt` with the values of a refused follow-up of check `publish-check` of pull request 7.
fn render_refusal(prompt: TeamPrompt) -> String {
    let spec = prompt.spec();
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../")
            .join(PROMPTS_DIR)
            .join(spec.path()),
    )
    .expect("the file of the notice exists");
    let values = Variables::new()
        .with("team", "team-7")
        .and_then(|values| values.with("check", "publish-check"))
        .and_then(|values| values.with("pr", "7"))
        .and_then(|values| values.with("commit", "abc123"))
        .and_then(|values| values.with("refusal", "The follow-up task could not start: refused."))
        .expect("the values of the notice");
    spec.render(&text, &values).expect("the notice renders")
}

#[test]
fn a_refusal_beside_an_answered_question_says_the_question_is_not_asked_again() {
    let text = render_refusal(TeamPrompt::NoticeAfterMergeFollowUpRefusedSettled);

    assert!(
        text.contains("was already answered, so it is not asked again"),
        "the notice says the answered question is not asked again: {text}"
    );
    assert!(
        !text.contains("kept for the lead"),
        "the notice does not say that an answered question is kept for the lead: {text}"
    );
}

#[test]
fn a_refusal_beside_an_open_question_says_it_is_told_again_with_the_answer() {
    let text = render_refusal(TeamPrompt::NoticeAfterMergeFollowUpRefused);

    assert!(
        text.contains("is still open") && text.contains("told again when you answer it"),
        "the notice says the open question keeps the refusal for the answer: {text}"
    );
}
