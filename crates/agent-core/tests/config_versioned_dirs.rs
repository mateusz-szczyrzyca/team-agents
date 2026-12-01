//! The key `versioned_dirs` of `[repos.NAME.checks]` through the public API: the directories whose version a round that
//! changes their code must raise.

#[cfg(test)]
mod config_versioned_dirs {
    use agent_core::config::Config;
    use agent_core::repo_path::RepoPath;

    /// A configuration with one repository whose `checks` table is `body`.
    fn config_with_checks(body: &str) -> String {
        format!(
            "[agents.claude-1]\ncli = \"claude\"\n[investigators.inv-1]\ncli = \"claude\"\n\
             [investigators.inv-2]\ncli = \"claude\"\n[tiers]\nnormal = [\"claude-1\"]\n\
             [repos.team-agents]\nbase_branch = \"main\"\ngate = [\"true\"]\n[repos.team-agents.checks]\n{body}"
        )
    }

    fn versioned_dirs_of(text: &str) -> agent_core::repo_path::PathPatterns {
        Config::from_toml_str(text)
            .unwrap()
            .repo(&"team-agents".parse().unwrap())
            .unwrap()
            .versioned_dirs
            .clone()
    }

    fn path(text: &str) -> RepoPath {
        text.parse().unwrap()
    }

    #[test]
    fn the_key_names_the_versioned_directories() {
        let dirs = versioned_dirs_of(&config_with_checks("versioned_dirs = [\"crates/*\"]\n"));

        assert!(dirs.matches(&path("crates/agent-core")));
        assert!(!dirs.matches(&path("crates/agent-core/src")));
        assert!(!dirs.matches(&path("tools/errgen")));
    }

    #[test]
    fn without_the_key_no_directory_is_versioned() {
        let dirs = versioned_dirs_of(&config_with_checks("test_paths = [\"tests/\"]\n"));

        assert_eq!(dirs.as_slice(), []);
    }

    #[test]
    fn a_repository_without_the_checks_table_has_no_versioned_directory() {
        let text = config_with_checks("").replace("[repos.team-agents.checks]\n", "");

        assert_eq!(versioned_dirs_of(&text).as_slice(), []);
    }

    #[test]
    fn a_pattern_that_is_not_valid_is_refused() {
        let text = config_with_checks("versioned_dirs = [\"a/../b\"]\n");

        assert!(Config::from_toml_str(&text).is_err());
    }
}
