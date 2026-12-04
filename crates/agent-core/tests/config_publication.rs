//! The publication mode of a repository, `publication` under `[repos.NAME]`, through the public API: `"integration"` by
//! default, `"per-item"` for an item of its own, and any other value refused with the key named.

#[cfg(test)]
mod config_publication {
    use agent_core::config::{Config, ConfigError, PublicationMode};

    /// A configuration with one agent and the repository `team-agents`, followed by `extra`.
    fn config_with(extra: &str) -> String {
        format!(
            "[agents.claude-1]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n\
             [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n{extra}"
        )
    }

    /// The publication mode of the repository `team-agents` in `text`.
    fn mode_of(text: &str) -> PublicationMode {
        let config = Config::from_toml_str(text).unwrap_or_else(|error| panic!("{error:?}"));
        config.repo(&"team-agents".parse().unwrap()).unwrap().publication
    }

    // Rule: without the key a repository publishes through the lead's integration branch, as before.
    #[test]
    fn the_mode_is_integration_without_the_key() {
        assert_eq!(mode_of(&config_with("")), PublicationMode::Integration);
    }

    // Rule: `publication = "per-item"` selects one pull request per item.
    #[test]
    fn per_item_selects_one_pull_request_per_item() {
        assert_eq!(
            mode_of(&config_with("publication = \"per-item\"\n")),
            PublicationMode::PerItem
        );
    }

    // Rule: `publication = "integration"` is the default written out.
    #[test]
    fn integration_is_accepted_as_written() {
        assert_eq!(
            mode_of(&config_with("publication = \"integration\"\n")),
            PublicationMode::Integration
        );
    }

    // Rule: any other value is refused, and the error names the key.
    #[test]
    fn an_unknown_mode_is_refused_naming_the_key() {
        let text = config_with("publication = \"x\"\n");

        let error = Config::from_toml_str(&text).unwrap_err();

        assert!(matches!(&error, ConfigError::Parse(_)), "{error:?}");
        // The message of `invalid configuration` is generic: the cause, the TOML error, names the key.
        let cause = std::error::Error::source(&error)
            .map(ToString::to_string)
            .unwrap_or_default();
        assert!(cause.contains("publication"), "{cause}");
    }
}
