//! The checklist a worker runs before a review, `worker_checklist` under `[repos.NAME.checks]` and `checklist_minutes`
//! under `[workers]`, through the public API: off without the key, the path read as given, fifteen minutes by default.

#[cfg(test)]
mod config_worker_checklist {
    use agent_core::config::Config;

    /// A configuration with one agent and the repository `team-agents`, followed by `extra`.
    fn config_with(extra: &str) -> String {
        format!(
            "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n\
             [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n{extra}"
        )
    }

    // Rule: without the key there is no checklist.
    #[test]
    fn the_checklist_is_off_without_the_key() {
        let config = Config::from_toml_str(&config_with("")).unwrap_or_else(|error| panic!("{error:?}"));
        let repo = config.repo(&"team-agents".parse().unwrap()).unwrap();
        assert_eq!(repo.worker_checklist, None);
    }

    // Rule: the path is read from the checks table as the file gives it.
    #[test]
    fn the_checklist_path_is_read_from_the_checks_table() {
        let text = config_with("[repos.team-agents.checks]\nworker_checklist = \"docs/review-checklist.md\"\n");
        let config = Config::from_toml_str(&text).unwrap_or_else(|error| panic!("{error:?}"));
        let repo = config.repo(&"team-agents".parse().unwrap()).unwrap();
        assert_eq!(
            repo.worker_checklist.as_ref().map(ToString::to_string).as_deref(),
            Some("docs/review-checklist.md")
        );
    }

    // Rule: the wait defaults to fifteen minutes and is read from the workers table.
    #[test]
    fn checklist_minutes_defaults_to_fifteen() {
        let config = Config::from_toml_str(&config_with("")).unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(config.workers().checklist_minutes(), 15);
        let config = Config::from_toml_str(&config_with("[workers]\nchecklist_minutes = 3\n"))
            .unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(config.workers().checklist_minutes(), 3);
    }

    // Rule: the example configuration names both keys.
    #[test]
    fn the_example_config_names_both_keys() {
        let example = include_str!("../../../config/agents.example.toml");
        assert!(example.contains("# worker_checklist = \"docs/review-checklist.md\""));
        assert!(example.contains("# checklist_minutes = 15"));
    }
}
