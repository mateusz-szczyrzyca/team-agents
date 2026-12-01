//! The notification of a message an agent sent to the human on the bus: its sender, its team and its text.

use std::path::Path;

use agent_core::prompt::{HarnessPrompt, PROMPTS_DIR, Variables};

#[test]
fn message_to_human_renders_the_sender_the_team_and_the_text_on_two_lines() {
    let spec = HarnessPrompt::NoticeMessageToHuman.spec();
    let template = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../")
            .join(PROMPTS_DIR)
            .join(spec.path()),
    )
    .unwrap();

    let values = Variables::new()
        .with("from", "claude-1")
        .unwrap()
        .with("team", "team-20261119-131420-8hbi")
        .unwrap()
        .with("text", "The tests of item 2.1 are green.")
        .unwrap();
    let text = spec.render(&template, &values).unwrap();

    assert_eq!(
        text,
        "Message from claude-1 (team-20261119-131420-8hbi)\nThe tests of item 2.1 are green.\n"
    );
}
