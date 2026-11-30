//! The three texts of a stuck team member: what the member and its lead are told, and the notification of the human.

#[cfg(test)]
mod stuck_prompts {
    use std::path::Path;

    use agent_core::prompt::{Audience, AutopilotPrompt, PROMPTS_DIR, TeamPrompt, Variables};

    /// The text of the file the catalog names for `path`.
    fn text_of(path: &str) -> String {
        std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../")
                .join(PROMPTS_DIR)
                .join(path),
        )
        .unwrap()
    }

    /// Values for the variables `names`, each rendered as `<name>-value`.
    fn values(names: &[&str]) -> Variables {
        names.iter().fold(Variables::new(), |values, name| {
            values.with(name, format!("<{name}-value>")).unwrap()
        })
    }

    #[test]
    fn the_member_is_told_its_item_the_minutes_and_the_crew() {
        let spec = TeamPrompt::MemberStuck.spec();

        assert_eq!(spec.path(), "harness/team/bus-member-stuck.md");
        assert_eq!(spec.audience(), Audience::Model);
        assert_eq!(spec.variables(), &["item", "minutes", "tasks"]);
        let rendered = spec.render(&text_of(spec.path()), &values(spec.variables())).unwrap();
        for needed in [
            "<item-value>",
            "<minutes-value>",
            "<tasks-value>",
            "do not wait",
            "end your turn",
        ] {
            assert!(rendered.contains(needed), "{needed}: {rendered}");
        }
    }

    #[test]
    fn the_lead_is_told_the_member_its_item_the_minutes_and_the_crew() {
        let spec = TeamPrompt::LeadMemberStuck.spec();

        assert_eq!(spec.path(), "harness/team/bus-lead-member-stuck.md");
        assert_eq!(spec.audience(), Audience::Model);
        assert_eq!(spec.variables(), &["member", "item", "minutes", "tasks"]);
        let rendered = spec.render(&text_of(spec.path()), &values(spec.variables())).unwrap();
        for needed in [
            "<member-value>",
            "<item-value>",
            "<minutes-value>",
            "<tasks-value>",
            "Unblock it",
            "exclude it",
        ] {
            assert!(rendered.contains(needed), "{needed}: {rendered}");
        }
    }

    #[test]
    fn the_human_is_told_the_team_the_member_its_item_the_crew_and_the_lead() {
        let spec = AutopilotPrompt::NoticeMemberStuck.spec();

        assert_eq!(spec.path(), "harness/pr/notice-member-stuck.md");
        assert_eq!(spec.audience(), Audience::Human);
        assert_eq!(
            spec.variables(),
            &["team", "member", "item", "minutes", "tasks", "lead"]
        );
        let rendered = spec.render(&text_of(spec.path()), &values(spec.variables())).unwrap();
        let title = rendered.lines().next().unwrap();
        assert_eq!(
            title,
            "Team <team-value>: <member-value> is stuck with item <item-value>"
        );
        for needed in ["<minutes-value>", "<tasks-value>", "<lead-value>"] {
            assert!(rendered.contains(needed), "{needed}: {rendered}");
        }
    }
}
