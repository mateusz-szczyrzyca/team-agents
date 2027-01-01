use crate::ids::AgentName;
use crate::protocol::AgentList;

use super::{ProducedListAnswer, produced_list_answer};

fn agents(names: &[&str]) -> AgentList {
    let list: Vec<AgentName> = names.iter().map(|name| name.parse().expect("valid agent")).collect();
    AgentList::try_from(list).expect("valid agent list")
}

#[test]
fn produced_list_answer_parses_a_b_and_run_agents() {
    assert_eq!(produced_list_answer("a"), Some(ProducedListAnswer::Recommended));
    assert_eq!(produced_list_answer("A)"), Some(ProducedListAnswer::Recommended));
    assert_eq!(
        produced_list_answer("a — start it"),
        Some(ProducedListAnswer::Recommended)
    );
    assert_eq!(produced_list_answer("b"), Some(ProducedListAnswer::Dismiss));
    assert_eq!(produced_list_answer("B) leave it"), Some(ProducedListAnswer::Dismiss));
    assert_eq!(
        produced_list_answer("run: claude-1 codex-1"),
        Some(ProducedListAnswer::Run(agents(&["claude-1", "codex-1"])))
    );
    assert_eq!(
        produced_list_answer("  RUN:   claude-1  "),
        Some(ProducedListAnswer::Run(agents(&["claude-1"])))
    );
}

#[test]
fn produced_list_answer_rejects_invalid_or_empty_answers() {
    assert_eq!(produced_list_answer(""), None);
    assert_eq!(produced_list_answer("ok"), None);
    assert_eq!(produced_list_answer("c fix it"), None);
    assert_eq!(produced_list_answer("ab"), None);
    assert_eq!(produced_list_answer("run:"), None);
    assert_eq!(produced_list_answer("run:   "), None);
    assert_eq!(produced_list_answer("run: bad/agent"), None);
    assert_eq!(produced_list_answer("run: a a"), None);
}
