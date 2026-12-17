use super::*;

#[test]
fn worker_step_config_defaults_apply_to_old_and_partial_configurations() {
    for text in [
        "",
        "[workers]\ntries = 1\n",
        "[workers]\nsteps_per_task = 2\n",
        "[workers]\nstep_wait_minutes = 30\n",
    ] {
        let config = Config::from_toml_str(text).unwrap();
        assert_eq!(config.workers().steps_per_task(), 2);
        assert_eq!(config.workers().step_wait_minutes(), 30);
    }
    assert_eq!(WorkerSettings::default().steps_per_task(), 2);
    assert_eq!(WorkerSettings::default().step_wait_minutes(), 30);
}

#[test]
fn worker_step_config_accepts_explicit_keys_and_disabled_values() {
    for (steps, minutes) in [(7, 45), (0, 0), (u32::MAX, 9_223_372_036_854_775_807)] {
        let config = Config::from_toml_str(&format!(
            "[workers]\nsteps_per_task = {steps}\nstep_wait_minutes = {minutes}\n"
        ))
        .unwrap();
        assert_eq!(config.workers().steps_per_task(), steps);
        assert_eq!(config.workers().step_wait_minutes(), minutes);
    }
}

#[test]
fn worker_step_config_rejects_negative_or_overflowed_counts() {
    for text in [
        "[workers]\nsteps_per_task = -1\n",
        "[workers]\nsteps_per_task = 4294967296\n",
        "[workers]\nstep_wait_minutes = -1\n",
    ] {
        assert!(
            matches!(Config::from_toml_str(text).unwrap_err(), ConfigError::Parse(_)),
            "{text}"
        );
    }
}

#[test]
fn repo_worker_paths_config_reads_patterns_from_checks() {
    let text = r#"
[repos.sample]
base_branch = "main"
gate = ["true"]

[repos.sample.checks]
worker_paths = ["README.md", "docs/"]
"#;
    let parsed = Config::from_toml_str(text);
    let repo_name = "sample".parse().unwrap();
    let expected = vec!["README.md".parse().unwrap(), "docs/".parse().unwrap()]
        .try_into()
        .unwrap();

    assert!(
        matches!(&parsed, Ok(config) if config.repo(&repo_name).is_some_and(|repo| repo.worker_paths == expected)),
        "{parsed:?}"
    );
}

#[test]
fn repo_worker_paths_config_defaults_to_empty_when_checks_or_key_are_missing() {
    for text in [
        r#"
[repos.sample]
base_branch = "main"
gate = ["true"]
"#,
        r#"
[repos.sample]
base_branch = "main"
gate = ["true"]

[repos.sample.checks]
"#,
    ] {
        let parsed = Config::from_toml_str(text);
        let repo_name = "sample".parse().unwrap();

        assert!(
            matches!(&parsed, Ok(config) if config.repo(&repo_name).is_some_and(|repo| repo.worker_paths == PathPatterns::default())),
            "{parsed:?}"
        );
    }
}
