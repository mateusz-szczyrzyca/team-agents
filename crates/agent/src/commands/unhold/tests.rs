//! What `agent unhold` prints for the reply of the daemon.

use super::*;

fn name(text: &str) -> AgentName {
    text.parse().unwrap()
}

#[test]
fn each_lifted_agent_gets_a_line_and_an_ended_account_pause_one_more() {
    let text = unheld_text(&name("router-key"), &[name("router-deep"), name("router-haiku")], true);

    assert_eq!(
        text,
        "lifted the provider hold of router-deep: it takes new runs again\n\
         lifted the provider hold of router-haiku: it takes new runs again\n\
         ended the pause of account router-key\n"
    );
}

#[test]
fn nothing_held_says_so_with_the_name_asked_for() {
    let text = unheld_text(&name("router-deep"), &[], false);

    assert_eq!(text, "router-deep was not held by its provider: nothing to lift\n");
}
