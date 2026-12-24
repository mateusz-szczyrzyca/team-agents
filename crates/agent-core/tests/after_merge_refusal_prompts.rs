//! The texts of the notices about a refused follow-up of a failed `after_pr_merged` check: the question that is still
//! open tells the refusal again with the answer; the question that was already answered is not asked again.

use std::path::Path;

use agent_core::prompt::{PROMPTS_DIR, TeamPrompt, Variables};

/// Renders `prompt` with the values of a refused follow-up of check `publish-check` of pull request 7.
fn render_refusal(prompt: TeamPrompt) -> Result<String, Box<dyn std::error::Error>> {
    let spec = prompt.spec();
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../")
            .join(PROMPTS_DIR)
            .join(spec.path()),
    )?;
    let values = Variables::new()
        .with("team", "team-7")?
        .with("check", "publish-check")?
        .with("pr", "7")?
        .with("commit", "abc123")?
        .with("refusal", "The follow-up task could not start: refused.")?;
    Ok(spec.render(&text, &values)?)
}

#[test]
fn a_refusal_beside_an_answered_question_says_the_question_is_not_asked_again()
-> Result<(), Box<dyn std::error::Error>> {
    let text = render_refusal(TeamPrompt::NoticeAfterMergeFollowUpRefusedSettled)?;

    assert!(
        text.contains("was already answered, so it is not asked again"),
        "the notice says the answered question is not asked again: {text}"
    );
    assert!(
        !text.contains("kept for the lead"),
        "the notice does not say that an answered question is kept for the lead: {text}"
    );
    Ok(())
}

#[test]
fn a_refusal_beside_an_open_question_says_it_is_told_again_with_the_answer()
-> Result<(), Box<dyn std::error::Error>> {
    let text = render_refusal(TeamPrompt::NoticeAfterMergeFollowUpRefused)?;

    assert!(
        text.contains("is still open") && text.contains("told again when you answer it"),
        "the notice says the open question keeps the refusal for the answer: {text}"
    );
    Ok(())
}
