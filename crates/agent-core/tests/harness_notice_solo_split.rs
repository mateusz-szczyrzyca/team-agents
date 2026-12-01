//! The notification the human gets when a solo task proposes to split an item.

use std::path::Path;

use agent_core::prompt::{HarnessPrompt, PROMPTS_DIR, Variables};

#[test]
fn notice_solo_split_renders_the_text_of_the_brief_with_the_task_and_the_item() {
    let spec = HarnessPrompt::NoticeSoloSplit.spec();
    let template = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../")
            .join(PROMPTS_DIR)
            .join(spec.path()),
    )
    .unwrap();
    let values = Variables::new()
        .with("task", "task-20261201-101500-ab12")
        .unwrap()
        .with("item", "1.1")
        .unwrap();

    let text = spec.render(&template, &values).unwrap();

    assert_eq!(
        text,
        "A solo task proposed a split: task-20261201-101500-ab12\n\
         It proposed to split item 1.1, and a solo task cannot split. The proposal file stays in its worktree. \
         To split the item, run the list as a team; otherwise answer the task.\n"
    );
}
