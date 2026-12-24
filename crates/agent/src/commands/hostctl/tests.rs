//! Unit tests of the report of `agent hostctl status`.

use agent_core::protocol::Versions;

use super::status::daemon_line;

/// The versions of the fixture: each crate has its own number.
fn versions() -> Versions {
    Versions {
        agent: "1.2.3".to_owned(),
        agent_core: "1.2.4".to_owned(),
        agent_runtime: "1.2.5".to_owned(),
        agent_web: "1.2.6".to_owned(),
    }
}

#[test]
fn daemon_line_names_the_versions_of_the_four_crates() {
    assert_eq!(
        daemon_line(Some(&versions())),
        "daemon answers: agent 1.2.3 · agent-core 1.2.4 · agent-runtime 1.2.5 · agent-web 1.2.6"
    );
}

#[test]
fn daemon_line_says_when_the_daemon_did_not_tell_its_versions() {
    assert_eq!(daemon_line(None), "daemon answers, its versions are not told");
}
