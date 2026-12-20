//! Reading the per-repository rules files of `AGENTS_HOME/rules/` through `Settings`: the effective configuration of
//! each repository, refusals naming the rules file, the in-run copies in `run-config/rules/` and the compatibility of
//! a home without `rules/`.

#[cfg(test)]
mod rules_settings {
    use std::path::{Path, PathBuf};
    use std::str::FromStr;

    use agent_core::config::{
        AbsolutePath, CommandLine, Config, ConfigError, MAX_CONFIG_BYTES, RepoName, ValueRule,
    };
    use agent_runtime::settings::{Settings, SettingsError};
    use agent_runtime::store::Home;

    /// A configuration with two repositories and a round limit to override.
    const BASE: &str = r#"
[agents.claude-1]
cli = "claude"

[investigators.inv-opus]
cli = "claude"
model = "opus"

[tiers]
normal = ["claude-1"]

[repos.a]
base_branch = "main"
gate = ["make", "gate-a"]

[repos.b]
base_branch = "main"
gate = ["make", "gate-b"]

[limits]
round_minutes = 120
"#;

    fn home_in(dir: &tempfile::TempDir) -> Home {
        Home::new(&AbsolutePath::from_str(dir.path().to_str().unwrap()).unwrap())
    }

    fn repo_name(name: &str) -> RepoName {
        name.parse().expect("valid repository name")
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, text).unwrap();
    }

    fn write_rule(home: &Home, repo: &str, text: &str) -> PathBuf {
        let path = home.rules_dir().join(format!("{repo}.toml"));
        write(&path, text);
        path
    }

    fn command(words: &[&str]) -> CommandLine {
        CommandLine::try_from(words.iter().map(|word| (*word).to_owned()).collect::<Vec<_>>()).unwrap()
    }

    /// [`BASE`] without the gate of repository `a`, so a rules file can supply it.
    fn base_without_a_gate() -> String {
        BASE.replace("gate = [\"make\", \"gate-a\"]\n", "")
    }

    #[test]
    fn the_rules_directories_lie_beside_the_configuration_and_its_run_copy() {
        let home = Home::new(&AbsolutePath::from_str("/srv/agents-home").unwrap());

        assert_eq!(home.rules_dir(), PathBuf::from("/srv/agents-home/rules"));
        assert_eq!(
            home.run_config_rules_dir(),
            PathBuf::from("/srv/agents-home/run-config/rules")
        );
    }

    #[tokio::test]
    async fn a_repository_sees_its_rules_while_another_sees_the_global_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        write(&home.config_file(), BASE);
        write_rule(&home, "a", "[limits]\nround_minutes = 30\n");

        let settings = Settings::load(&home).await.unwrap();

        assert_eq!(settings.config_for(&repo_name("a")).limits().round_minutes, 30);
        assert_eq!(settings.config_for(&repo_name("b")).limits().round_minutes, 120);
        assert_eq!(settings.config_for(&repo_name("b")), &settings.config);
        assert_eq!(settings.config.limits().round_minutes, 120);
    }

    #[tokio::test]
    async fn rules_for_an_unconfigured_repository_are_refused_naming_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        write(&home.config_file(), BASE);
        let path = write_rule(&home, "zzz", "[limits]\nround_minutes = 30\n");

        let error = Settings::load(&home).await.unwrap_err();

        assert!(
            matches!(
                &error,
                SettingsError::Config { path: error_path, source: ConfigError::RulesUnknownRepo { repo } }
                    if *error_path == path && *repo == repo_name("zzz")
            ),
            "{error:?}"
        );
        assert!(error.to_string().contains("rules/zzz.toml"), "{error}");
    }

    #[tokio::test]
    async fn a_rules_file_that_is_not_utf8_or_too_large_is_refused_like_agents_toml() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        write(&home.config_file(), BASE);
        let path = home.rules_dir().join("a.toml");
        std::fs::create_dir_all(home.rules_dir()).unwrap();
        std::fs::write(&path, [0xff, 0xfe]).unwrap();

        let error = Settings::load(&home).await.unwrap_err();

        assert!(
            matches!(&error, SettingsError::NotUtf8 { path: error_path, .. } if *error_path == path),
            "{error:?}"
        );

        std::fs::write(&path, "#".repeat(MAX_CONFIG_BYTES + 1)).unwrap();
        let error = Settings::load(&home).await.unwrap_err();

        assert!(
            matches!(
                &error,
                SettingsError::TooLarge { path: error_path, limit }
                    if *error_path == path && *limit == MAX_CONFIG_BYTES
            ),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn a_rules_file_not_named_after_a_repository_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        write(&home.config_file(), BASE);
        let path = home.rules_dir().join("bad name.toml");
        write(&path, "[limits]\nround_minutes = 30\n");

        let error = Settings::load(&home).await.unwrap_err();

        assert!(
            matches!(
                &error,
                SettingsError::InvalidRulesFile { path: error_path, source }
                    if *error_path == path
                        && source.what == "repository name"
                        && source.value == "bad name"
                        && source.rule == ValueRule::ForbiddenChar(' ')
            ),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn a_non_toml_entry_in_the_rules_directory_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        write(&home.config_file(), BASE);
        write(&home.rules_dir().join("README.md"), "notes");
        write_rule(&home, "a", "[limits]\nround_minutes = 30\n");

        let settings = Settings::load(&home).await.unwrap();

        assert_eq!(settings.config_for(&repo_name("a")).limits().round_minutes, 30);
    }

    #[tokio::test]
    async fn without_a_rules_directory_load_and_load_config_match_the_agents_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        write(&home.config_file(), BASE);
        let expected = Config::from_toml_str(BASE).unwrap();

        let settings = Settings::load(&home).await.unwrap();
        let config = Settings::load_config(&home).await.unwrap();

        assert_eq!(settings.config, expected);
        assert_eq!(settings.config_for(&repo_name("a")), &expected);
        assert_eq!(settings.config_for(&repo_name("b")), &expected);
        assert_eq!(config, expected);
    }

    #[tokio::test]
    async fn load_config_for_reads_the_run_config_rules_first_and_falls_back_to_home_rules() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        write(&home.config_file(), BASE);
        write_rule(&home, "a", "[plan]\ncheck_refuse = [\"home-rule\"]\n");
        write(&home.run_config_file(), BASE);
        let copy = home.run_config_rules_dir().join("a.toml");
        write(&copy, "[plan]\ncheck_refuse = [\"run-rule\"]\n");
        let a = repo_name("a");

        let config = Settings::load_config_for(&home, &a).await.unwrap();
        assert_eq!(config.plan().check_refuse(), ["run-rule"]);

        std::fs::remove_dir_all(home.run_config_rules_dir()).unwrap();
        let config = Settings::load_config_for(&home, &a).await.unwrap();
        assert_eq!(config.plan().check_refuse(), ["home-rule"]);
    }

    #[tokio::test]
    async fn load_config_reads_repository_rules_from_run_config_or_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let base = base_without_a_gate();
        write(&home.config_file(), &base);
        write_rule(&home, "a", "[repo]\ngate = [\"make\", \"home-gate\"]\n");
        write(&home.run_config_file(), &base);
        let copy = home.run_config_rules_dir().join("a.toml");
        write(&copy, "[repo]\ngate = [\"make\", \"run-gate\"]\n");
        let a = repo_name("a");

        let config = Settings::load_config(&home).await.unwrap();
        assert_eq!(config.repo(&a).unwrap().gate, command(&["make", "run-gate"]));

        std::fs::remove_dir_all(home.run_config_rules_dir()).unwrap();
        let config = Settings::load_config(&home).await.unwrap();
        assert_eq!(config.repo(&a).unwrap().gate, command(&["make", "home-gate"]));
    }

    #[tokio::test]
    async fn a_repo_gate_in_rules_is_in_the_global_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        write(&home.config_file(), &base_without_a_gate());
        write_rule(&home, "a", "[repo]\ngate = [\"make\", \"rules-gate\"]\n");

        let settings = Settings::load(&home).await.unwrap();

        let expected = command(&["make", "rules-gate"]);
        assert_eq!(settings.config.repo(&repo_name("a")).unwrap().gate, expected);
        assert_eq!(
            settings.config_for(&repo_name("a")).repo(&repo_name("a")).unwrap().gate,
            expected
        );
        assert_eq!(
            settings.config.repo(&repo_name("b")).unwrap().gate,
            command(&["make", "gate-b"])
        );
    }

    #[tokio::test]
    async fn load_config_for_falls_back_to_home_rules_when_the_run_rules_copy_is_denied() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        write(&home.config_file(), BASE);
        write_rule(&home, "a", "[plan]\ncheck_refuse = [\"home-rule\"]\n");
        write(&home.run_config_file(), BASE);
        let copy_dir = home.run_config_rules_dir();
        std::fs::create_dir_all(&copy_dir).unwrap();
        std::fs::set_permissions(&copy_dir, std::fs::Permissions::from_mode(0o000)).unwrap();

        let config = Settings::load_config_for(&home, &repo_name("a")).await;
        std::fs::set_permissions(&copy_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let config = config.expect("fall back to the home rules when the copy cannot be opened");

        assert_eq!(config.plan().check_refuse(), ["home-rule"]);
    }

    #[tokio::test]
    async fn load_config_for_refuses_a_run_rules_copy_that_is_not_utf8_without_falling_back() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        write(&home.config_file(), BASE);
        write_rule(&home, "a", "[plan]\ncheck_refuse = [\"home-rule\"]\n");
        write(&home.run_config_file(), BASE);
        let copy = home.run_config_rules_dir().join("a.toml");
        std::fs::create_dir_all(home.run_config_rules_dir()).unwrap();
        std::fs::write(&copy, [0xff, 0xfe]).unwrap();

        let error = Settings::load_config_for(&home, &repo_name("a"))
            .await
            .expect_err("a run rules copy that is not UTF-8 must not fall back to the home rules");

        assert!(
            matches!(&error, SettingsError::NotUtf8 { path: error_path, .. } if *error_path == copy),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn an_empty_run_rules_copy_takes_precedence_over_rules_added_to_the_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        write(&home.config_file(), BASE);
        write(&home.run_config_file(), BASE);
        std::fs::create_dir_all(home.run_config_rules_dir()).unwrap();
        write_rule(&home, "a", "[plan]\ncheck_refuse = [\"home-rule\"]\n");

        let config = Settings::load_config_for(&home, &repo_name("a")).await.unwrap();

        assert_eq!(config.plan().check_refuse(), ["agent gate", "make gate"]);
    }
}
