use std::path::PathBuf;

use agent_core::config::{Config, SandboxPathError, SandboxPathKey};

use super::{SettingsError, check_sandbox_extra_paths};

const BASE_CONFIG: &str = r#"
[agents.claude-1]
cli = "claude"

[investigators.inv-opus]
cli = "claude"
model = "opus"

[tiers]
normal = ["claude-1"]

[repos.team-agents]
base_branch = "main"
gate = ["make", "gate"]
"#;

#[tokio::test]
async fn absolute_extra_paths_succeed_when_home_is_unset() {
    let dir = tempfile::tempdir().unwrap();
    let existing = dir.path().join("abs-dir");
    std::fs::create_dir(&existing).unwrap();
    let config_path = dir.path().join("agents.toml");
    let config = Config::from_toml_str(&format!(
        "{BASE_CONFIG}\n[sandbox]\nextra_writable = [{:?}]\n",
        existing.to_str().unwrap()
    ))
    .unwrap();

    check_sandbox_extra_paths(&config, &config_path, None)
        .await
        .expect("absolute path must not require HOME");
}

#[tokio::test]
async fn tilde_extra_path_refuses_unset_and_non_absolute_home() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("agents.toml");
    let config = Config::from_toml_str(&format!("{BASE_CONFIG}\n[sandbox]\nextra_writable = [\"~/cache\"]\n")).unwrap();

    for bad_home in [None, Some(""), Some("relative/home")] {
        let err = check_sandbox_extra_paths(&config, &config_path, bad_home)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, SettingsError::SandboxHome { path } if *path == config_path),
            "expected SandboxHome for {bad_home:?}, got {err:?}"
        );
    }
}

#[tokio::test]
async fn tilde_extra_path_expands_against_home_for_existing_and_missing() {
    let dir = tempfile::tempdir().unwrap();
    let existing = dir.path().join("present");
    std::fs::create_dir(&existing).unwrap();
    let config_path = dir.path().join("agents.toml");
    let home_str = dir.path().to_str().unwrap();

    let ok_config =
        Config::from_toml_str(&format!("{BASE_CONFIG}\n[sandbox]\nextra_readable = [\"~/present\"]\n")).unwrap();
    check_sandbox_extra_paths(&ok_config, &config_path, Some(home_str))
        .await
        .expect("existing tilde path should pass");

    let missing_config =
        Config::from_toml_str(&format!("{BASE_CONFIG}\n[sandbox]\nextra_readable = [\"~/absent\"]\n")).unwrap();
    let err = check_sandbox_extra_paths(&missing_config, &config_path, Some(home_str))
        .await
        .unwrap_err();
    let expected = PathBuf::from(home_str).join("absent");
    assert!(
        matches!(
            &err,
            SettingsError::SandboxPath {
                path,
                source: SandboxPathError::Missing {
                    key: SandboxPathKey::ExtraReadable,
                    path: missing_path,
                    ..
                }
            } if *path == config_path && *missing_path == expected
        ),
        "unexpected error: {err:?}"
    );
}

#[tokio::test]
async fn load_config_reads_agents_toml_without_opening_secrets_toml() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let root = agent_core::config::AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap();
    let home = crate::store::Home::new(&root);
    std::fs::write(home.config_file(), BASE_CONFIG).unwrap();
    std::fs::write(home.secrets_file(), "not valid toml = = =").unwrap();
    std::fs::set_permissions(home.secrets_file(), std::fs::Permissions::from_mode(0o000)).unwrap();

    let config = super::Settings::load_config(&home)
        .await
        .expect("must not open secrets.toml");

    assert!(config.repo(&"team-agents".parse().unwrap()).is_some());
}

fn home_in(dir: &tempfile::TempDir) -> crate::store::Home {
    let root = agent_core::config::AbsolutePath::try_from(dir.path().to_str().unwrap().to_owned()).unwrap();
    crate::store::Home::new(&root)
}

fn config_with_check_refuse(value: &str) -> String {
    format!("{BASE_CONFIG}\n[plan]\ncheck_refuse = [{value:?}]\n")
}

#[tokio::test]
async fn load_config_prefers_the_run_config_copy() {
    let dir = tempfile::tempdir().unwrap();
    let home = home_in(&dir);
    std::fs::write(home.config_file(), config_with_check_refuse("from-agents-toml")).unwrap();
    std::fs::create_dir_all(home.run_config_dir()).unwrap();
    std::fs::write(home.run_config_file(), config_with_check_refuse("from-run-config")).unwrap();

    let config = super::Settings::load_config(&home)
        .await
        .expect("load the run config copy");

    assert_eq!(config.plan().check_refuse(), ["from-run-config"]);
}

#[tokio::test]
async fn load_config_falls_back_to_agents_toml_without_a_copy() {
    let dir = tempfile::tempdir().unwrap();
    let home = home_in(&dir);
    std::fs::write(home.config_file(), config_with_check_refuse("from-agents-toml")).unwrap();

    let config = super::Settings::load_config(&home)
        .await
        .expect("fall back to agents.toml");

    assert_eq!(config.plan().check_refuse(), ["from-agents-toml"]);
}

#[tokio::test]
async fn load_config_falls_back_to_agents_toml_when_the_copy_is_unreadable() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let home = home_in(&dir);
    std::fs::write(home.config_file(), config_with_check_refuse("from-agents-toml")).unwrap();
    std::fs::create_dir_all(home.run_config_dir()).unwrap();
    std::fs::write(home.run_config_file(), config_with_check_refuse("from-run-config")).unwrap();
    std::fs::set_permissions(home.run_config_file(), std::fs::Permissions::from_mode(0o000)).unwrap();

    let config = super::Settings::load_config(&home)
        .await
        .expect("fall back to agents.toml when the copy cannot be read");

    assert_eq!(config.plan().check_refuse(), ["from-agents-toml"]);
}

#[tokio::test]
async fn load_config_returns_the_copy_error_when_it_is_not_utf8() {
    let dir = tempfile::tempdir().unwrap();
    let home = home_in(&dir);
    std::fs::write(home.config_file(), config_with_check_refuse("from-agents-toml")).unwrap();
    std::fs::create_dir_all(home.run_config_dir()).unwrap();
    std::fs::write(home.run_config_file(), [0xff, 0xfe]).unwrap();

    let err = super::Settings::load_config(&home)
        .await
        .expect_err("a copy that is not UTF-8 must not fall back to agents.toml");

    assert!(
        matches!(&err, SettingsError::NotUtf8 { path, .. } if *path == home.run_config_file()),
        "unexpected error: {err:?}"
    );
}

#[tokio::test]
async fn load_keeps_the_exact_agents_toml_text() {
    let dir = tempfile::tempdir().unwrap();
    let home = home_in(&dir);
    let text = format!("{BASE_CONFIG}\n# a comment — żółć\n[plan]\ncheck_refuse = [\"custom\"]\n");
    std::fs::write(home.config_file(), &text).unwrap();

    let (settings, config_text) = super::Settings::load_with_config_text(&home)
        .await
        .expect("load settings");

    assert_eq!(config_text, text);
    assert!(settings.config.repo(&"team-agents".parse().unwrap()).is_some());
}

#[test]
fn github_access_keys_default_and_validate_the_read_secret() {
    use agent_core::config::{AgentAccess, GithubAccessError, Secrets};
    let default = Config::from_toml_str(BASE_CONFIG).unwrap();
    assert_eq!(default.github().agent_access, AgentAccess::Inherit);
    for (mode, expected) in [
        ("inherit", AgentAccess::Inherit),
        ("read", AgentAccess::Read),
        ("none", AgentAccess::None),
    ] {
        let config = Config::from_toml_str(&format!("{BASE_CONFIG}\n[github]\nagent_access = {mode:?}\n")).unwrap();
        assert_eq!(config.github().agent_access, expected);
        let result = config.github().check_secrets(&Secrets::default());
        assert_eq!(
            result,
            if expected == AgentAccess::Read {
                Err(GithubAccessError)
            } else {
                Ok(())
            }
        );
        let secrets = Secrets::parse("github_read_token = 'read-credential-λ'", 0o600).unwrap();
        assert_eq!(
            secrets.github_read_token().map(agent_core::config::Secret::expose),
            Some("read-credential-λ")
        );
        assert_eq!(config.github().check_secrets(&secrets), Ok(()));
    }
}

#[tokio::test]
async fn github_access_read_is_refused_when_loading_without_a_secret() {
    use agent_core::config::AbsolutePath;
    use std::str::FromStr;
    let dir = tempfile::tempdir().unwrap();
    let root = AbsolutePath::from_str(dir.path().to_str().unwrap()).unwrap();
    let home = crate::store::Home::new(&root);
    std::fs::write(
        home.config_file(),
        format!("{BASE_CONFIG}\n[github]\nagent_access = 'read'\n"),
    )
    .unwrap();
    let loaded = super::Settings::load(&home).await;
    assert!(
        matches!(
            loaded,
            Err(SettingsError::GithubAccess(agent_core::config::GithubAccessError))
        ),
        "read access must not start without its own credential"
    );
}
