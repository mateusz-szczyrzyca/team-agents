//! Integration tests for `[sandbox]` path checks during `Settings::load` and `agent-core` → `agent-runtime`
//! `sandbox-rules.json` contract round-trips.

#[cfg(test)]
mod sandbox_settings {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::str::FromStr;

    use agent_core::config::{AbsolutePath, SandboxMode, SandboxPathError, SandboxPathKey};
    use agent_core::kinds::CliKind;
    use agent_core::sandbox::{AgentSandboxConfig, RunEnvironment, TaskPlaces, sandbox_rules};
    use agent_runtime::sandbox::SandboxRules as RuntimeSandboxRules;
    use agent_runtime::settings::{Settings, SettingsError};
    use agent_runtime::store::Home;

    /// Minimal valid `agents.toml` before appending a `[sandbox]` table.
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

    fn home_in(dir: &tempfile::TempDir) -> Home {
        Home::new(&AbsolutePath::from_str(dir.path().to_str().unwrap()).unwrap())
    }

    fn abs(path: &str) -> AbsolutePath {
        AbsolutePath::from_str(path).unwrap()
    }

    #[tokio::test]
    async fn settings_load_refuses_missing_extra_writable_path_naming_key_and_path() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let missing = dir.path().join("does-not-exist-writable");
        let text = format!(
            "{BASE_CONFIG}\n[sandbox]\nextra_writable = [{:?}]\n",
            missing.to_str().unwrap()
        );
        std::fs::write(home.config_file(), text).unwrap();

        let err = Settings::load(&home).await.unwrap_err();
        assert!(
            matches!(
                &err,
                SettingsError::SandboxPath {
                    path,
                    source: SandboxPathError::Missing {
                        key: SandboxPathKey::ExtraWritable,
                        path: missing_path,
                        ..
                    }
                } if *path == home.config_file() && *missing_path == missing
            ),
            "unexpected error: {err:?}"
        );
    }

    #[tokio::test]
    async fn settings_load_refuses_missing_extra_readable_path_naming_key_and_path() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let missing = dir.path().join("does-not-exist-readable");
        let text = format!(
            "{BASE_CONFIG}\n[sandbox]\nextra_readable = [{:?}]\n",
            missing.to_str().unwrap()
        );
        std::fs::write(home.config_file(), text).unwrap();

        let err = Settings::load(&home).await.unwrap_err();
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
                } if *path == home.config_file() && *missing_path == missing
            ),
            "unexpected error: {err:?}"
        );
    }

    #[tokio::test]
    async fn settings_load_accepts_existing_extra_writable_and_readable_paths() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let writable = dir.path().join("extra-w");
        let readable = dir.path().join("extra-r");
        std::fs::create_dir(&writable).unwrap();
        std::fs::create_dir(&readable).unwrap();
        let text = format!(
            "{BASE_CONFIG}\n[sandbox]\nmode = \"full\"\nextra_writable = [{:?}]\nextra_readable = [{:?}]\n",
            writable.to_str().unwrap(),
            readable.to_str().unwrap()
        );
        std::fs::write(home.config_file(), text).unwrap();

        let settings = Settings::load(&home).await.unwrap();
        assert_eq!(settings.config.sandbox().mode(), SandboxMode::Full);
        assert_eq!(settings.config.sandbox().extra_writable().len(), 1);
        assert_eq!(settings.config.sandbox().extra_readable().len(), 1);
    }

    #[tokio::test]
    async fn settings_load_expands_tilde_extra_path_against_process_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = home_in(&dir);
        let rel = "definitely-missing-sandbox-tilde-path-719";
        let text = format!("{BASE_CONFIG}\n[sandbox]\nextra_writable = [\"~/{rel}\"]\n");
        std::fs::write(home.config_file(), text).unwrap();

        let err = Settings::load(&home).await.unwrap_err();
        match std::env::var("HOME")
            .ok()
            .and_then(|raw| AbsolutePath::from_str(&raw).ok())
        {
            Some(user_home) => {
                let expected = user_home.as_path().join(rel);
                assert!(
                    matches!(
                        &err,
                        SettingsError::SandboxPath {
                            path,
                            source: SandboxPathError::Missing {
                                key: SandboxPathKey::ExtraWritable,
                                path: missing_path,
                                ..
                            }
                        } if *path == home.config_file() && *missing_path == expected
                    ),
                    "unexpected error: {err:?}"
                );
            }
            None => {
                assert!(
                    matches!(&err, SettingsError::SandboxHome { path } if *path == home.config_file()),
                    "unexpected error when HOME is unset/invalid: {err:?}"
                );
            }
        }
    }

    #[test]
    fn core_sandbox_rules_json_parses_with_runtime_parser() {
        let task = TaskPlaces {
            worktree: Some(abs("/home/dev/agents/worktrees/team-agents/task-1")),
            task_dir: abs("/home/dev/agents/tasks/task-1"),
            git_common_dir: Some(abs("/home/dev/projects/team-agents/.git")),
            git_worktree_dir: Some(abs("/home/dev/projects/team-agents/.git/worktrees/task-1")),
            repo_checkout: Some(abs("/home/dev/projects/team-agents")),
            agent: Some(agent_core::ids::AgentName::from_str("agent-a").expect("valid agent name")),
            bus_dir: abs("/home/dev/agents/bus"),
            teammate_places: Vec::new(),
            teammate_entries: Vec::new(),
        };
        let env = RunEnvironment {
            home: abs("/home/dev"),
            agents_home: abs("/home/dev/agents"),
            temp_dir: abs("/tmp"),
            path_dirs: vec![abs("/usr/bin"), abs("/home/dev/.local/bin")],
            resolved_binaries: vec![abs("/usr/bin/git")],
        };

        for mode in [SandboxMode::Writes, SandboxMode::Full] {
            let agent = AgentSandboxConfig {
                cli: CliKind::Claude,
                mode,
                extra_writable: Vec::new(),
                extra_readable: Vec::new(),
                account_env: BTreeMap::new(),
                signing_key: None,
            };
            let rules = sandbox_rules(&task, &agent, &env).expect("non-off mode produces rules");
            let json = serde_json::to_string(&rules).unwrap();
            let parsed = RuntimeSandboxRules::parse(&json).unwrap();
            assert_eq!(parsed.writable(), rules.writable());
            assert_eq!(parsed.readable(), rules.readable());
            assert_eq!(parsed.scopes().len(), rules.scopes().len());
            assert!(
                parsed
                    .writable()
                    .iter()
                    .any(|p| p.as_path() == Path::new("/home/dev/agents/tasks/task-1")),
                "the task's directory must survive the round trip as writable"
            );
        }
    }
}
