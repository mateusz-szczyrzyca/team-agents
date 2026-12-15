//! The texts of a team's life against the files of `prompts/harness/team/`: the catalog and the directory list the
//! same files, and each text says who it is for.

#[cfg(test)]
mod harness_team_prompts {
    use std::collections::BTreeSet;
    use std::path::Path;

    use agent_core::prompt::{Audience, PROMPTS_DIR, TeamPrompt, Variables};

    /// The directory of the texts of a team's life, in the catalog's paths.
    const TEAM_DIR: &str = "harness/team";

    fn listed() -> BTreeSet<String> {
        TeamPrompt::ALL.iter().map(|id| id.spec().path().to_owned()).collect()
    }

    #[test]
    fn the_catalog_has_the_texts_of_a_teams_life() {
        let listed = listed();

        for needed in ["context", "assignment", "wake", "delegation", "notice-team-done"] {
            assert!(
                listed.contains(&format!("{TEAM_DIR}/{needed}.md")),
                "no text {needed} in the catalog: {listed:?}"
            );
        }
    }

    #[test]
    fn every_file_of_the_team_directory_is_in_the_catalog() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../")
            .join(PROMPTS_DIR)
            .join(TEAM_DIR);

        let on_disk: BTreeSet<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| format!("{TEAM_DIR}/{}", entry.unwrap().file_name().to_str().unwrap()))
            .collect();

        assert_eq!(on_disk, listed());
    }

    #[test]
    fn what_the_team_tells_a_model_is_for_a_model_and_the_notification_for_the_human() {
        for id in TeamPrompt::ALL {
            let expected = if format!("{id:?}").starts_with("Notice") {
                Audience::Human
            } else {
                Audience::Model
            };

            assert_eq!(id.spec().audience(), expected, "{id:?}");
        }
    }

    #[test]
    fn every_text_exists_and_renders_with_exactly_its_variables() {
        for id in TeamPrompt::ALL {
            let spec = id.spec();
            let text = std::fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../")
                    .join(PROMPTS_DIR)
                    .join(spec.path()),
            )
            .unwrap_or_else(|error| panic!("{id:?}: {}: {error}", spec.path()));
            let values = spec
                .variables()
                .iter()
                .fold(Variables::new(), |values, name| values.with(name, "value").unwrap());

            let rendered = spec
                .render(&text, &values)
                .unwrap_or_else(|error| panic!("{id:?}: {}: {error}", spec.path()));

            assert!(!rendered.trim().is_empty(), "{id:?}: {} is empty", spec.path());
        }
    }

    #[test]
    fn the_notification_has_a_title_line_and_a_body() {
        let text = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../")
                .join(PROMPTS_DIR)
                .join(TeamPrompt::NoticeTeamDone.spec().path()),
        )
        .unwrap();

        let mut lines = text.lines();
        let title = lines.next().unwrap_or_default();
        let body: Vec<_> = lines.filter(|line| !line.trim().is_empty()).collect();

        assert_ne!(title.trim(), "");
        assert_ne!(body.len(), 0);
    }

    #[test]
    fn member_item_failure_messages_render_with_item_and_branch_guidance() {
        for (id, filename, vars) in [
            (
                TeamPrompt::MemberFailedItem,
                "bus-member-failed-item.md",
                vec!["member", "item", "branch", "message"],
            ),
            (
                TeamPrompt::MemberNoStatusItem,
                "bus-member-no-status-item.md",
                vec!["member", "item", "branch"],
            ),
        ] {
            let spec = id.spec();
            assert_eq!(spec.path(), format!("{TEAM_DIR}/{filename}"));
            assert_eq!(spec.variables(), &vars);
            let text = std::fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../")
                    .join(PROMPTS_DIR)
                    .join(spec.path()),
            )
            .unwrap();
            let mut values = Variables::new()
                .with("member", "claude-1")
                .and_then(|v| v.with("item", "1.1"))
                .and_then(|v| v.with("branch", "agents/claude-1/1.1"))
                .unwrap();
            if vars.contains(&"message") {
                values = values.with("message", "the error message").unwrap();
            }
            let rendered = spec.render(&text, &values).unwrap();
            assert!(rendered.contains("claude-1"));
            assert!(rendered.contains("1.1"));
            assert!(rendered.contains("agents/claude-1/1.1"));
            assert!(rendered.contains("take over"));
            assert!(rendered.contains("STATUS: DONE"));
        }
    }
}

#[test]
fn coordination_shift_announcement_is_in_the_catalog() {
    assert!(
        agent_core::prompt::TeamPrompt::ALL
            .iter()
            .any(|id| id.spec().path() == "harness/team/coordination-shift.md")
    );
}

#[test]
fn gate_ended_after_run_prompt_is_in_the_catalog_and_renders_with_its_variables() {
    use std::path::Path;

    use agent_core::prompt::{Audience, PROMPTS_DIR, TeamPrompt, Variables};

    let spec = TeamPrompt::GateEndedAfterRun.spec();
    assert_eq!(spec.path(), "harness/team/gate-ended-after-run.md");
    assert_eq!(spec.audience(), Audience::Model);
    assert_eq!(spec.variables(), &["outcome", "head", "log"]);

    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../")
            .join(PROMPTS_DIR)
            .join(spec.path()),
    )
    .unwrap();
    let values = Variables::new()
        .with("outcome", "failed")
        .and_then(|v| v.with("head", "abc1234"))
        .and_then(|v| v.with("log", "/tmp/gate-1.log"))
        .unwrap();
    let rendered = spec.render(&text, &values).unwrap();
    assert!(rendered.contains("ended after your run did"));
    assert!(rendered.contains("failed"));
    assert!(rendered.contains("abc1234"));
    assert!(rendered.contains("/tmp/gate-1.log"));
}
