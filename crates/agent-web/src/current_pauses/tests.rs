use super::*;

#[test]
fn github_access_settings_reason_names_both_keys() {
    let error = SettingsError::GithubAccess(agent_core::config::GithubAccessError);

    assert_eq!(
        settings_reason(&error),
        "[github] agent_access = read requires github_read_token in secrets.toml"
    );
}

#[test]
fn configuration_settings_reason_names_agents_toml_and_repository_rules() {
    let error = SettingsError::Config {
        path: std::path::PathBuf::from("agents.toml"),
        source: agent_core::config::ConfigError::SnapshotKeepZero,
    };

    let reason = settings_reason(&error);
    assert!(reason.contains("agents.toml is not a valid configuration"), "{reason}");
    assert!(reason.contains("repository rules file"), "{reason}");
}
