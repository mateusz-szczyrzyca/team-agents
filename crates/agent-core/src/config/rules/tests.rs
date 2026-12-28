use std::collections::BTreeMap;
use std::time::Duration;

use super::*;
use crate::config::{CheckName, CommandLine, StageName};
use crate::repo_path::RepoPath;

const BASE: &str = r#"
[repos.a]
base_branch = "main"
gate = ["true"]

[repos.b]
base_branch = "main"
gate = ["true"]

[limits]
round_minutes = 120
"#;

fn repo_name(name: &str) -> RepoName {
    name.parse().expect("valid repository name")
}

fn rules(entries: &[(&str, &str)]) -> BTreeMap<RepoName, String> {
    entries
        .iter()
        .map(|(name, text)| (repo_name(name), (*text).to_owned()))
        .collect()
}

#[test]
fn no_rules_returns_the_agents_configuration_for_every_repository() {
    let base = Config::from_toml_str(BASE).unwrap();
    let configs = Config::for_repos(BASE, &BTreeMap::new()).unwrap();

    assert_eq!(configs.global(), &base);
    assert_eq!(configs.get(&repo_name("a")), &base);
    assert_eq!(configs.get(&repo_name("b")), &base);
}

#[test]
fn a_repository_sees_its_own_project_values_and_another_keeps_the_agents_value() {
    let configs = Config::for_repos(BASE, &rules(&[("a", "[limits]\nround_minutes = 30\n")])).unwrap();
    let expected_a = Config::from_toml_str(&BASE.replace("round_minutes = 120", "round_minutes = 30")).unwrap();
    let base = Config::from_toml_str(BASE).unwrap();

    assert_eq!(configs.get(&repo_name("a")), &expected_a);
    assert_eq!(configs.get(&repo_name("b")), &base);
    assert_eq!(configs.global(), &base);
}

#[test]
fn a_repo_gate_fills_a_missing_gate_for_that_repository() {
    let base = r#"
[repos.a]
base_branch = "main"

[repos.b]
base_branch = "main"
gate = ["true"]
"#;
    let configs = Config::for_repos(base, &rules(&[("a", "[repo]\ngate = [\"npm\", \"run\", \"gate\"]\n")])).unwrap();
    let gate = CommandLine::try_from(vec!["npm".to_owned(), "run".to_owned(), "gate".to_owned()]).unwrap();

    assert_eq!(configs.get(&repo_name("a")).repo(&repo_name("a")).unwrap().gate, gate);
    assert_eq!(configs.global().repo(&repo_name("a")).unwrap().gate, gate);
}

#[test]
fn a_repo_key_set_in_both_files_is_refused_naming_the_file_repo_and_key() {
    let error = Config::for_repos(BASE, &rules(&[("a", "[repo]\ngate = [\"npm\", \"run\", \"gate\"]\n")])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesTwice { repo, key } if *repo == repo_name("a") && key == "gate"),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("rules/a.toml"), "{message}");
    assert!(message.contains("[repo]"), "{message}");
    assert!(message.contains("gate"), "{message}");
}

#[test]
fn machine_wide_sections_and_keys_are_refused_naming_the_key() {
    for (text, key) in [
        ("[accounts.x]\nowner = \"owner\"\n", "accounts"),
        ("[limits]\nruns_per_agent = 2\n", "runs_per_agent"),
        ("[disk]\nmin_free_gb = 10\n", "min_free_gb"),
        ("[workers]\njudge_last = 3\n", "judge_last"),
        ("[security]\nagents = []\n", "agents"),
    ] {
        let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();

        assert!(
            matches!(&error, ConfigError::RulesMachineWide { repo, key: refused } if *repo == repo_name("a") && refused.contains(key)),
            "{text}: {error:?}"
        );
        let message = error.to_string();
        assert!(message.contains("rules/a.toml"), "{message}");
        assert!(message.contains(key), "{message}");
    }
}

#[test]
fn an_unknown_key_in_a_rules_file_is_refused_naming_it() {
    let error = Config::for_repos(BASE, &rules(&[("a", "[review]\nfix_pases = 1\n")])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains("fix_pases")),
        "{error:?}"
    );
    assert!(error.to_string().contains("rules/a.toml"), "{error}");
}

#[test]
fn an_unknown_section_in_a_rules_file_is_refused_naming_it() {
    let error = Config::for_repos(BASE, &rules(&[("a", "[reviewz]\nfix_passes = 1\n")])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains("reviewz")),
        "{error:?}"
    );
}

#[test]
fn invalid_toml_in_a_rules_file_is_refused_naming_the_file() {
    let error = Config::for_repos(BASE, &rules(&[("a", "[review\nfix_passes = 1\n")])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesParse { repo, .. } if *repo == repo_name("a")),
        "{error:?}"
    );
    assert!(error.to_string().contains("rules/a.toml"), "{error}");
}

#[test]
fn rules_for_an_unconfigured_repository_are_refused_naming_the_file() {
    let error = Config::for_repos(BASE, &rules(&[("zzz", "[limits]\nround_minutes = 30\n")])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesUnknownRepo { repo } if *repo == repo_name("zzz")),
        "{error:?}"
    );
    assert!(error.to_string().contains("rules/zzz.toml"), "{error}");
}

#[test]
fn a_value_out_of_bounds_is_refused_as_in_agents_toml() {
    let invalid = format!("{BASE}\nmax_turns = 0\n");
    let base_error = Config::from_toml_str(&invalid).unwrap_err();
    assert!(matches!(base_error, ConfigError::Parse(_)), "{base_error:?}");

    let rules_error = Config::for_repos(BASE, &rules(&[("a", "[limits]\nmax_turns = 0\n")])).unwrap_err();

    assert!(
        matches!(&rules_error, ConfigError::RulesParse { repo, .. } if *repo == repo_name("a")),
        "{rules_error:?}"
    );
    assert!(rules_error.to_string().contains("rules/a.toml"), "{rules_error}");
}

#[test]
fn a_section_partly_set_in_both_files_keeps_both_values() {
    let base = r#"
[repos.a]
base_branch = "main"
gate = ["true"]

[review]
fix_passes = 3
"#;
    let configs = Config::for_repos(base, &rules(&[("a", "[review]\ncheck_passes = 7\n")])).unwrap();

    assert_eq!(configs.get(&repo_name("a")).review().fix_passes, 3);
    assert_eq!(configs.get(&repo_name("a")).review().check_passes, 7);
}

#[test]
fn a_missing_gate_with_no_rules_is_refused_like_before() {
    let base = r#"
[repos.a]
base_branch = "main"
"#;
    let error = Config::for_repos(base, &BTreeMap::new()).unwrap_err();

    assert!(matches!(error, ConfigError::Parse(_)), "{error:?}");
}

#[test]
fn a_missing_base_branch_with_no_rules_is_refused_like_before() {
    let base = r#"
[repos.a]
gate = ["true"]
"#;
    let error = Config::for_repos(base, &BTreeMap::new()).unwrap_err();

    assert!(matches!(error, ConfigError::Parse(_)), "{error:?}");
}

#[test]
fn a_rules_file_can_fill_a_missing_base_branch() {
    let base = r#"
[repos.a]
gate = ["true"]
"#;
    let configs = Config::for_repos(base, &rules(&[("a", "[repo]\nbase_branch = \"main\"\n")])).unwrap();

    assert_eq!(
        configs
            .get(&repo_name("a"))
            .repo(&repo_name("a"))
            .unwrap()
            .base_branch
            .to_string(),
        "main"
    );
}

#[test]
fn repo_checks_tables_merge_key_by_key() {
    let base = r#"
[repos.a]
base_branch = "main"
gate = ["true"]

[repos.a.checks]
test_paths = ["tests/**"]
"#;
    let configs = Config::for_repos(base, &rules(&[("a", "[repo.checks]\ncommit_guard = false\n")])).unwrap();
    let repo = configs.get(&repo_name("a")).repo(&repo_name("a")).unwrap();

    assert_eq!(repo.commit_guard, crate::config::CommitGuard::Disabled);
    assert_eq!(repo.checks.as_ref().unwrap().test_paths.as_slice().len(), 1);
}

#[test]
fn two_repositories_each_supply_their_missing_gate_in_their_rules_file() {
    let base = r#"
[repos.a]
base_branch = "main"

[repos.b]
base_branch = "main"
"#;
    let configs = Config::for_repos(
        base,
        &rules(&[
            ("a", "[repo]\ngate = [\"make\", \"gate-a\"]\n"),
            ("b", "[repo]\ngate = [\"make\", \"gate-b\"]\n"),
        ]),
    )
    .unwrap();
    let gate_a = CommandLine::try_from(vec!["make".to_owned(), "gate-a".to_owned()]).unwrap();
    let gate_b = CommandLine::try_from(vec!["make".to_owned(), "gate-b".to_owned()]).unwrap();

    for config in [
        configs.global(),
        configs.get(&repo_name("a")),
        configs.get(&repo_name("b")),
    ] {
        assert_eq!(config.repo(&repo_name("a")).unwrap().gate, gate_a);
        assert_eq!(config.repo(&repo_name("b")).unwrap().gate, gate_b);
    }
}

#[test]
fn a_non_parse_validation_error_from_rules_names_the_file_and_key() {
    let error = Config::for_repos(BASE, &rules(&[("a", "[workers]\ntries = 0\n")])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesInvalid { repo, source } if *repo == repo_name("a") && source.to_string().contains("tries")),
        "{error:?}"
    );
    assert!(error.to_string().contains("rules/a.toml"), "{error}");
}

#[test]
fn invalid_rules_value_is_attributed_to_the_repository_whose_rules_set_it() {
    let base = r#"
[repos.a]
base_branch = "main"

[repos.b]
base_branch = "main"
"#;
    let error = Config::for_repos(
        base,
        &rules(&[
            ("a", "[repo]\ngate = [\"make\", \"gate-a\"]\n"),
            ("b", "[repo]\ngate = []\n"),
        ]),
    )
    .unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesParse { repo, .. } if *repo == repo_name("b")),
        "{error:?}"
    );
    assert!(error.to_string().contains("rules/b.toml"), "{error}");
}

#[test]
fn a_non_parse_rules_error_keeps_the_typed_validation_error_as_source() {
    let error = Config::for_repos(BASE, &rules(&[("a", "[workers]\ntries = 0\n")])).unwrap_err();

    let source = std::error::Error::source(&error)
        .and_then(|source| source.downcast_ref::<Box<ConfigError>>())
        .map(Box::as_ref);
    assert!(matches!(source, Some(ConfigError::WorkersTriesZero)), "{error:?}");
    assert!(error.to_string().contains("rules/a.toml"), "{error}");
}

#[test]
fn an_empty_key_in_a_project_section_is_refused_as_an_unknown_key() {
    let error = Config::for_repos(BASE, &rules(&[("a", "[review]\n\"\" = 1\n")])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains("unknown key")),
        "{error:?}"
    );
}

#[test]
fn splitting_the_release_table_across_both_files_merges_key_by_key() {
    let base = r#"
[repos.a]
base_branch = "main"
gate = ["true"]

[repos.a.release]
whatsnew = "WhatsNew.md"
"#;
    let configs = Config::for_repos(
        base,
        &rules(&[(
            "a",
            "[repo.release]\nfragment = \"changes/next.md\"\ntags = [\"agent\"]\n",
        )]),
    )
    .unwrap();
    let repo = configs.get(&repo_name("a")).repo(&repo_name("a")).unwrap();
    let release = repo.release.as_ref().expect("release table");

    assert_eq!(release.whatsnew.to_string(), "WhatsNew.md");
    assert_eq!(release.fragment.to_string(), "changes/next.md");
    assert_eq!(release.tags, vec!["agent".to_owned()]);
}

#[test]
fn a_repo_release_fills_a_missing_release_table() {
    let configs = Config::for_repos(
        BASE,
        &rules(&[(
            "a",
            "[repo.release]\nwhatsnew = \"WhatsNew.md\"\nfragment = \"changes/next.md\"\ntags = [\"agent\"]\n",
        )]),
    )
    .unwrap();
    let repo = configs.get(&repo_name("a")).repo(&repo_name("a")).unwrap();
    let release = repo.release.as_ref().expect("release table");

    assert_eq!(release.whatsnew.to_string(), "WhatsNew.md");
    assert_eq!(release.fragment.to_string(), "changes/next.md");
    assert_eq!(release.tags, vec!["agent".to_owned()]);
}

#[test]
fn a_missing_gate_or_base_branch_with_a_rules_file_is_still_refused() {
    for (base, missing) in [
        ("[repos.a]\nbase_branch = \"main\"\n", "gate"),
        ("[repos.a]\ngate = [\"true\"]\n", "base_branch"),
    ] {
        let error = Config::for_repos(base, &rules(&[("a", "[limits]\nround_minutes = 30\n")])).unwrap_err();

        let ConfigError::Parse(source) = &error else {
            panic!("expected a parse refusal, got {error:?}");
        };
        assert!(source.message().contains(missing), "{}", source.message());
        assert!(source.message().contains("[repos.a]"), "{}", source.message());
    }
}

#[test]
fn a_missing_repo_key_error_names_the_repository() {
    let base = r#"
[repos.a]
base_branch = "main"
gate = ["true"]

[repos.b]
base_branch = "main"
"#;
    let error = Config::from_toml_str(base).unwrap_err();

    let ConfigError::Parse(source) = &error else {
        panic!("expected a parse refusal, got {error:?}");
    };
    assert!(source.message().contains("[repos.b]"), "{}", source.message());
    assert!(!source.message().contains("[repos.a]"), "{}", source.message());
}

#[test]
fn duplicate_nested_repo_keys_in_both_files_are_refused() {
    let base = r#"
[repos.a]
base_branch = "main"
gate = ["true"]

[repos.a.checks]
commit_guard = false

[repos.a.release]
whatsnew = "WhatsNew.md"
fragment = "changes/next.md"
tags = ["agent"]
"#;
    for (text, expected) in [
        ("[repo.checks]\ncommit_guard = true\n", "checks.commit_guard"),
        ("[repo.release]\nwhatsnew = \"Other.md\"\n", "release.whatsnew"),
    ] {
        let error = Config::for_repos(base, &rules(&[("a", text)])).unwrap_err();

        assert!(
            matches!(&error, ConfigError::RulesTwice { repo, key } if *repo == repo_name("a") && key == expected),
            "{text}: {error:?}"
        );
    }
}

#[test]
fn unknown_keys_in_repo_checks_and_release_are_refused() {
    for text in [
        "[repo.checks]\nunknown = true\n",
        "[repo.release]\nunknown = \"value\"\n",
    ] {
        let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();

        assert!(
            matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains("unknown key")),
            "{text}: {error:?}"
        );
    }
}

#[test]
fn non_table_repo_checks_and_release_are_refused() {
    for (text, section) in [
        ("[repo]\nchecks = 1\n", "[repo.checks]"),
        ("[repo]\nrelease = \"value\"\n", "[repo.release]"),
    ] {
        let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();

        assert!(
            matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains(section)),
            "{text}: {error:?}"
        );
    }
}

#[test]
fn a_non_table_project_section_is_refused() {
    let error = Config::for_repos(BASE, &rules(&[("a", "limits = 5\n")])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains("limits")),
        "{error:?}"
    );
}

#[test]
fn an_invalid_repo_release_value_is_refused_naming_the_rules_file() {
    let error = Config::for_repos(
        BASE,
        &rules(&[(
            "a",
            "[repo.release]\nwhatsnew = \"../WhatsNew.md\"\nfragment = \"changes/next.md\"\ntags = []\n",
        )]),
    )
    .unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesParse { repo, .. } if *repo == repo_name("a")),
        "{error:?}"
    );
    assert!(error.to_string().contains("rules/a.toml"), "{error}");
}

#[test]
fn a_partial_repo_release_with_no_base_release_table_is_refused_for_the_rules_file() {
    let error = Config::for_repos(BASE, &rules(&[("a", "[repo.release]\nwhatsnew = \"WhatsNew.md\"\n")])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesParse { repo, .. } if *repo == repo_name("a")),
        "{error:?}"
    );
    assert!(error.to_string().contains("rules/a.toml"), "{error}");
}

#[test]
fn an_oversized_rules_file_is_refused_with_the_too_large_cause() {
    let oversized = "#".repeat(MAX_CONFIG_BYTES + 1);
    let error = Config::for_repos(BASE, &rules(&[("a", &oversized)])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesInvalid { repo, source } if *repo == repo_name("a") && matches!(source.as_ref(), ConfigError::TooLarge { len, max } if *len == MAX_CONFIG_BYTES + 1 && *max == MAX_CONFIG_BYTES)),
        "{error:?}"
    );
    assert!(error.to_string().contains("rules/a.toml"), "{error}");
}

#[test]
fn an_oversized_agents_toml_with_rules_is_refused_as_too_large() {
    let oversized = format!("{BASE}\n{}", "#".repeat(MAX_CONFIG_BYTES));
    let error = Config::for_repos(&oversized, &rules(&[("a", "[limits]\nround_minutes = 30\n")])).unwrap_err();

    assert!(
        matches!(error, ConfigError::TooLarge { len, max } if len == oversized.len() && max == MAX_CONFIG_BYTES),
        "{error:?}"
    );
}

fn repo_path(path: &str) -> RepoPath {
    path.parse().expect("valid repository path")
}

#[test]
fn size_exclude_defaults_to_the_pr1_patterns() {
    let config = Config::from_toml_str(BASE).unwrap();
    let patterns = &config.repo(&repo_name("a")).unwrap().size_exclude;
    for path in [
        "Cargo.lock",
        "sub/Cargo.lock",
        "snapshot.snap",
        "sub/snapshot.snap",
        "tests/a.rs",
        "tests/deep/a.rs",
        "sub/tests/a.rs",
        "sub/deep/tests/a.rs",
        "tests.rs",
        "sub/tests.rs",
        "sub/deep/tests.rs",
        "benches/a.rs",
        "benches/deep/a.rs",
        "sub/benches/a.rs",
        "sub/deep/benches/a.rs",
    ] {
        assert!(patterns.matches(&repo_path(path)), "{path}");
    }
    for path in ["src/a.rs", "docs/a.md", "src/tests.rs.bak"] {
        assert!(!patterns.matches(&repo_path(path)), "{path}");
    }
}

#[test]
fn size_exclude_in_the_repos_table_is_parsed() {
    let base = r#"
[repos.a]
base_branch = "main"
gate = ["true"]
size_exclude = ["docs/", "*.md"]
"#;
    let config = Config::from_toml_str(base).unwrap();
    let patterns = &config.repo(&repo_name("a")).unwrap().size_exclude;
    assert!(patterns.matches(&repo_path("docs/guide.md")));
    assert!(patterns.matches(&repo_path("notes.md")));
    assert!(patterns.matches(&repo_path("sub/notes.md")));
    assert!(!patterns.matches(&repo_path("src/a.rs")));
    assert!(!patterns.matches(&repo_path("tests/a.rs")));
}

#[test]
fn size_exclude_from_repo_rules_applies_to_that_repository_and_the_global_config() {
    let configs = Config::for_repos(BASE, &rules(&[("a", "[repo]\nsize_exclude = [\"docs/\"]\n")])).unwrap();
    let a = configs.get(&repo_name("a")).repo(&repo_name("a")).unwrap();
    assert!(a.size_exclude.matches(&repo_path("docs/guide.md")));
    assert!(!a.size_exclude.matches(&repo_path("tests/a.rs")));
    let b = configs.get(&repo_name("b")).repo(&repo_name("b")).unwrap();
    assert!(b.size_exclude.matches(&repo_path("tests/a.rs")));
    let global_a = configs.global().repo(&repo_name("a")).unwrap();
    assert!(global_a.size_exclude.matches(&repo_path("docs/guide.md")));
}

#[test]
fn project_prompts_in_a_rules_file_are_accepted() {
    let configs = Config::for_repos(
        BASE,
        &rules(&[(
            "a",
            "[repo.prompts]\ndeveloper_rules = \"dev.md\"\nreviewer_rules = \"review.md\"\n",
        )]),
    )
    .unwrap();

    assert!(configs.get(&repo_name("a")).repo(&repo_name("a")).is_some());
}

#[test]
fn unknown_keys_and_non_tables_in_repo_prompts_are_refused() {
    for text in [
        "[repo.prompts]\nunknown = \"dev.md\"\n",
        "[repo]\nprompts = \"dev.md\"\n",
    ] {
        let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();

        assert!(
            matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains("repo.prompts")),
            "{text}: {error:?}"
        );
    }
}

#[test]
fn invalid_prompt_rule_file_names_are_refused() {
    for name in ["../secret.md", "a/b.md", "bad name.md", "."] {
        let text = format!("[repo.prompts]\ndeveloper_rules = \"{name}\"\n");
        let error = Config::for_repos(BASE, &rules(&[("a", &text)])).unwrap_err();

        assert!(
            matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && (source.message().contains("developer_rules") || source.message().contains("rules text file name"))),
            "{text}: {error:?}"
        );
        assert!(error.to_string().contains("rules/a.toml"), "{error}");
    }
}

#[test]
fn prompt_rule_files_set_in_both_files_are_refused() {
    let base = r#"
[repos.a]
base_branch = "main"
gate = ["true"]

[repos.a.prompts]
developer_rules = "one.md"
"#;
    let error =
        Config::for_repos(base, &rules(&[("a", "[repo.prompts]\ndeveloper_rules = \"two.md\"\n")])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesTwice { repo, key } if *repo == repo_name("a") && key == "prompts.developer_rules"),
        "{error:?}"
    );
}

#[test]
fn repo_build_dirs_defaults_to_target_and_an_empty_list_is_allowed() {
    use crate::repo_path::RepoPath;

    let base = "[repos.a]\nbase_branch = \"main\"\ngate = [\"true\"]\n";
    let target = "target".parse::<RepoPath>().unwrap();
    let config = Config::from_toml_str(base).unwrap();
    assert_eq!(config.repo(&repo_name("a")).unwrap().build_dirs, vec![target]);

    let empty = Config::from_toml_str(&format!("{base}build_dirs = []\n")).unwrap();
    assert_eq!(empty.repo(&repo_name("a")).unwrap().build_dirs, Vec::<RepoPath>::new());
}

#[test]
fn repo_build_dirs_are_set_for_their_repository_only() {
    use crate::repo_path::RepoPath;

    let configs = Config::for_repos(
        BASE,
        &rules(&[("a", "[repo]\nbuild_dirs = [\"dist\", \"node_modules\"]\n")]),
    )
    .unwrap();
    let a = configs.get(&repo_name("a")).repo(&repo_name("a")).unwrap();
    let b = configs.get(&repo_name("b")).repo(&repo_name("b")).unwrap();

    assert_eq!(
        a.build_dirs,
        vec![
            "dist".parse::<RepoPath>().unwrap(),
            "node_modules".parse::<RepoPath>().unwrap()
        ]
    );
    assert_eq!(b.build_dirs, vec!["target".parse::<RepoPath>().unwrap()]);
    assert_eq!(configs.global().repo(&repo_name("a")).unwrap().build_dirs, a.build_dirs);
}

#[test]
fn invalid_repo_build_dirs_are_refused_naming_the_rules_file() {
    for dir in ["../outside", "/absolute", "a/../b", ".", "", "target/"] {
        let text = format!("[repo]\nbuild_dirs = [\"{dir}\"]\n");
        let error = Config::for_repos(BASE, &rules(&[("a", &text)])).unwrap_err();

        assert!(
            matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains("invalid repository path")),
            "{dir:?}: {error:?}"
        );
        assert!(error.to_string().contains("rules/a.toml"), "{dir:?}: {error}");
    }

    let non_array = Config::for_repos(BASE, &rules(&[("a", "[repo]\nbuild_dirs = \"target\"\n")])).unwrap_err();
    assert!(
        matches!(&non_array, ConfigError::RulesParse { repo, .. } if *repo == repo_name("a")),
        "{non_array:?}"
    );
    assert!(non_array.to_string().contains("rules/a.toml"), "{non_array}");
}

#[test]
fn repo_build_dirs_set_in_both_files_are_refused() {
    let base = r#"
[repos.a]
base_branch = "main"
gate = ["true"]
build_dirs = ["target"]
"#;
    let error = Config::for_repos(base, &rules(&[("a", "[repo]\nbuild_dirs = [\"dist\"]\n")])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesTwice { repo, key } if *repo == repo_name("a") && key == "build_dirs"),
        "{error:?}"
    );
    assert!(error.to_string().contains("rules/a.toml"), "{error}");
}

const STAGES_EXAMPLE: &str = r#"
[repo.stages]
before_pr_published = [{ name = "spell", run = ["sh", "tools/spell.sh"], timeout_minutes = 5 }]
after_pr_published = [{ name = "links", run = ["sh", "tools/links.sh"] }]
before_pr_merged = [{ name = "build-pdf", run = ["make", "pdf"], timeout_minutes = 20 }]
after_pr_merged = [{ name = "publish-check", run = ["sh", "tools/after-merge.sh"] }]
"#;

fn command(words: &[&str]) -> CommandLine {
    CommandLine::try_from(words.iter().map(|word| (*word).to_owned()).collect::<Vec<_>>()).expect("valid command")
}

fn minutes(count: u64) -> Duration {
    Duration::from_secs(count * 60)
}

#[test]
fn the_four_stages_are_read_with_their_checks_in_order() {
    let configs = Config::for_repos(BASE, &rules(&[("a", STAGES_EXAMPLE)])).unwrap();
    let stages = configs
        .get(&repo_name("a"))
        .repo(&repo_name("a"))
        .expect("repository a")
        .stages();

    let before_published = stages.checks(StageName::BeforePrPublished);
    assert_eq!(before_published.len(), 1);
    assert_eq!(before_published[0].name().as_str(), "spell");
    assert_eq!(
        before_published[0].run().expect("a command check"),
        &command(&["sh", "tools/spell.sh"])
    );
    assert_eq!(before_published[0].timeout().as_duration(), minutes(5));

    let after_published = stages.checks(StageName::AfterPrPublished);
    assert_eq!(after_published.len(), 1);
    assert_eq!(after_published[0].name().as_str(), "links");
    assert_eq!(
        after_published[0].run().expect("a command check"),
        &command(&["sh", "tools/links.sh"])
    );
    assert_eq!(after_published[0].timeout().as_duration(), minutes(10));

    let before_merged = stages.checks(StageName::BeforePrMerged);
    assert_eq!(before_merged.len(), 1);
    assert_eq!(before_merged[0].name().as_str(), "build-pdf");
    assert_eq!(
        before_merged[0].run().expect("a command check"),
        &command(&["make", "pdf"])
    );
    assert_eq!(before_merged[0].timeout().as_duration(), minutes(20));

    let after_merged = stages.checks(StageName::AfterPrMerged);
    assert_eq!(after_merged.len(), 1);
    assert_eq!(after_merged[0].name().as_str(), "publish-check");
    assert_eq!(
        after_merged[0].run().expect("a command check"),
        &command(&["sh", "tools/after-merge.sh"])
    );
    assert_eq!(after_merged[0].timeout().as_duration(), minutes(10));

    assert_eq!(
        stages.iter().map(|(stage, _)| stage).collect::<Vec<_>>(),
        StageName::ALL.to_vec()
    );
}

#[test]
fn a_repository_without_stages_has_four_empty_lists() {
    let configs = Config::for_repos(BASE, &rules(&[("a", "[limits]\nround_minutes = 30\n")])).unwrap();
    let with_rules = configs
        .get(&repo_name("a"))
        .repo(&repo_name("a"))
        .expect("repository a")
        .stages();
    let base = Config::from_toml_str(BASE).unwrap();
    let without_rules = base.repo(&repo_name("a")).expect("repository a").stages();

    for stages in [with_rules, without_rules] {
        for stage in StageName::ALL {
            assert!(stages.checks(stage).is_empty(), "{stage:?}");
        }
        assert_eq!(
            stages.iter().map(|(stage, _)| stage).collect::<Vec<_>>(),
            StageName::ALL.to_vec()
        );
    }
}

#[test]
fn a_check_with_a_bad_name_is_refused() {
    let long = "a".repeat(41);
    for name in ["Spell", "-x", long.as_str(), "a b"] {
        let text = format!("[repo.stages]\nbefore_pr_published = [{{ name = \"{name}\", run = [\"true\"] }}]\n");
        let error = Config::for_repos(BASE, &rules(&[("a", &text)])).unwrap_err();

        assert!(
            matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains("`name`")),
            "{name:?}: {error:?}"
        );
        assert!(error.to_string().contains("rules/a.toml"), "{name:?}: {error}");
    }
}

#[test]
fn two_checks_of_one_name_in_a_stage_are_refused() {
    let text = r#"
[repo.stages]
before_pr_published = [
  { name = "spell", run = ["true"] },
  { name = "spell", run = ["false"] },
]
"#;
    let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains("`name`")),
        "{error:?}"
    );
    assert!(error.to_string().contains("rules/a.toml"), "{error}");
}

#[test]
fn the_same_name_in_two_stages_is_allowed() {
    let text = r#"
[repo.stages]
before_pr_published = [{ name = "spell", run = ["true"] }]
after_pr_published = [{ name = "spell", run = ["true"] }]
"#;
    let configs = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap();
    let stages = configs
        .get(&repo_name("a"))
        .repo(&repo_name("a"))
        .expect("repository a")
        .stages();

    assert_eq!(stages.checks(StageName::BeforePrPublished).len(), 1);
    assert_eq!(stages.checks(StageName::AfterPrPublished).len(), 1);
}

#[test]
fn a_timeout_outside_1_to_240_is_refused() {
    for timeout in [0, 241] {
        let text = format!(
            "[repo.stages]\nbefore_pr_published = [{{ name = \"spell\", run = [\"true\"], timeout_minutes = {timeout} }}]\n"
        );
        let error = Config::for_repos(BASE, &rules(&[("a", &text)])).unwrap_err();

        assert!(
            matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains("timeout_minutes")),
            "{timeout}: {error:?}"
        );
        assert!(error.to_string().contains("rules/a.toml"), "{timeout}: {error}");
    }
}

#[test]
fn an_unknown_key_of_a_check_or_of_the_stages_is_refused() {
    for (text, key) in [
        (
            "[repo.stages]\nbefore_pr_published = [{ name = \"spell\", command = [\"true\"] }]\n",
            "command",
        ),
        ("[repo.stages]\nbefore_merge = []\n", "before_merge"),
    ] {
        let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();

        assert!(
            matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains("unknown key") && source.message().contains(key)),
            "{text}: {error:?}"
        );
        assert!(error.to_string().contains("rules/a.toml"), "{text}: {error}");
    }
}

#[test]
fn eleven_checks_in_a_stage_are_refused() {
    let checks = (0..11)
        .map(|index| format!("{{ name = \"c{index}\", run = [\"true\"] }}"))
        .collect::<Vec<_>>()
        .join(", ");
    let text = format!("[repo.stages]\nbefore_pr_published = [{checks}]\n");
    let error = Config::for_repos(BASE, &rules(&[("a", &text)])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains("before_pr_published") && source.message().contains("10")),
        "{error:?}"
    );
    assert!(error.to_string().contains("rules/a.toml"), "{error}");
}

#[test]
fn stages_in_agents_toml_are_refused() {
    let base = r#"
[repos.a]
base_branch = "main"
gate = ["true"]

[repos.a.stages]
before_pr_published = [{ name = "spell", run = ["true"] }]
"#;

    for error in [
        Config::from_toml_str(base).unwrap_err(),
        Config::for_repos(base, &rules(&[("a", "[limits]\nround_minutes = 30\n")])).unwrap_err(),
    ] {
        assert!(matches!(error, ConfigError::Parse(_)), "{error:?}");
        let message = std::error::Error::source(&error)
            .map(ToString::to_string)
            .unwrap_or_default();
        assert!(
            message.contains("the checks of the stages are set only in rules/a.toml"),
            "{message}"
        );
    }
}

#[test]
fn a_negative_timeout_is_refused_and_the_boundaries_are_accepted() {
    let refused =
        "[repo.stages]\nbefore_pr_published = [{ name = \"spell\", run = [\"true\"], timeout_minutes = -1 }]\n";
    let error = Config::for_repos(BASE, &rules(&[("a", refused)])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains("timeout_minutes")),
        "{error:?}"
    );
    assert!(error.to_string().contains("rules/a.toml"), "{error}");

    let accepted = r#"
[repo.stages]
before_pr_published = [
  { name = "one", run = ["true"], timeout_minutes = 1 },
  { name = "max", run = ["true"], timeout_minutes = 240 },
]
"#;
    let configs = Config::for_repos(BASE, &rules(&[("a", accepted)])).unwrap();
    let checks = configs
        .get(&repo_name("a"))
        .repo(&repo_name("a"))
        .expect("repository a")
        .stages()
        .checks(StageName::BeforePrPublished);

    assert_eq!(checks.len(), 2);
    assert_eq!(checks[0].timeout().as_duration(), minutes(1));
    assert_eq!(checks[1].timeout().as_duration(), minutes(240));
}

#[test]
fn invalid_check_fields_are_refused_naming_the_file_stage_and_key() {
    for (text, key) in [
        (
            "[repo.stages]\nbefore_pr_published = [{ name = \"spell\", run = [] }]\n",
            "run",
        ),
        (
            "[repo.stages]\nbefore_pr_published = [{ name = \"spell\", run = \"sh\" }]\n",
            "run",
        ),
        (
            "[repo.stages]\nbefore_pr_published = [{ name = \"spell\", run = [\"true\"], timeout_minutes = \"5\" }]\n",
            "timeout_minutes",
        ),
        (
            "[repo.stages]\nbefore_pr_published = [{ name = 123, run = [\"true\"] }]\n",
            "name",
        ),
    ] {
        let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();
        let ConfigError::RulesParse { repo, source } = &error else {
            panic!("{key}: expected RulesParse, got {error:?}");
        };
        assert_eq!(*repo, repo_name("a"), "{key}");
        let message = source.to_string();
        assert!(message.contains("before_pr_published"), "{key}: {message}");
        assert!(message.contains(key), "{key}: {message}");
        assert!(error.to_string().contains("rules/a.toml"), "{key}: {error}");
    }
}

#[test]
fn ten_checks_and_a_forty_character_digit_leading_name_are_accepted() {
    let forty = "a".repeat(40);
    let mut checks = vec![
        format!("{{ name = \"{forty}\", run = [\"true\"] }}"),
        "{ name = \"0a\", run = [\"true\"] }".to_owned(),
    ];
    for index in 2..10 {
        checks.push(format!("{{ name = \"c{index}\", run = [\"true\"] }}"));
    }
    let text = format!("[repo.stages]\nbefore_pr_published = [{}]\n", checks.join(", "));
    let configs = Config::for_repos(BASE, &rules(&[("a", &text)])).unwrap();
    let read = configs
        .get(&repo_name("a"))
        .repo(&repo_name("a"))
        .expect("repository a")
        .stages()
        .checks(StageName::BeforePrPublished);

    assert_eq!(read.len(), 10);
    assert_eq!(read[0].name().as_str(), forty);
    assert_eq!(read[1].name().as_str(), "0a");
}

#[test]
fn an_empty_check_name_is_refused() {
    let text = "[repo.stages]\nbefore_pr_published = [{ name = \"\", run = [\"true\"] }]\n";
    let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains("`name`")),
        "{error:?}"
    );
    assert!(error.to_string().contains("rules/a.toml"), "{error}");
}

#[test]
fn malformed_stage_shapes_are_refused() {
    for (text, key) in [
        ("[repo]\nstages = []\n", "[repo.stages]"),
        ("[repo.stages]\nbefore_pr_published = \"sh\"\n", "before_pr_published"),
        (
            "[repo.stages]\nbefore_pr_published = [\"true\"]\n",
            "before_pr_published",
        ),
    ] {
        let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();

        assert!(
            matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains(key)),
            "{text}: {error:?}"
        );
        assert!(error.to_string().contains("rules/a.toml"), "{text}: {error}");
    }
}

#[test]
fn invalid_stages_in_agents_toml_are_refused_as_rules_only() {
    let base = r#"
[repos.a]
base_branch = "main"
gate = ["true"]

[repos.a.stages]
before_pr_published = [{ name = "Spell", run = [] }]
"#;

    for error in [
        Config::from_toml_str(base).unwrap_err(),
        Config::for_repos(base, &rules(&[("a", "[limits]\nround_minutes = 30\n")])).unwrap_err(),
    ] {
        assert!(matches!(error, ConfigError::Parse(_)), "{error:?}");
        let message = std::error::Error::source(&error)
            .map(ToString::to_string)
            .unwrap_or_default();
        assert!(
            message.contains("the checks of the stages are set only in rules/a.toml"),
            "{message}"
        );
    }
}

const SIX_STAGES: &str = r#"
[repo.stages]
retry_minutes = 10
task_checks = true
before_task_starts = [
  { name = "board", run = ["sh", "tools/board-free.sh"], wait = true },
]
before_pr_published = [{ name = "spell", run = ["sh", "tools/spell.sh"], timeout_minutes = 5 }]
after_pr_published = [{ name = "links", run = ["sh", "tools/links.sh"] }]
before_pr_merged = [{ name = "merge-check", run = ["sh", "tools/merge.sh"] }]
after_pr_merged = [{ name = "publish-check", run = ["sh", "tools/after-merge.sh"], on_fail = "notify" }]
before_task_closes = [
  { name = "build-pdf", run = ["make", "pdf"], timeout_minutes = 20 },
  { name = "site", run = ["sh", "tools/site-up.sh"], on_fail = "follow_up_task", follow_up = "fix-site.md" },
]
"#;

#[test]
fn the_six_stages_are_read_with_their_checks_in_order() {
    use crate::config::OnFail;

    let configs = Config::for_repos(BASE, &rules(&[("a", SIX_STAGES)])).unwrap();
    let stages = configs
        .get(&repo_name("a"))
        .repo(&repo_name("a"))
        .expect("repository a")
        .stages();

    assert_eq!(
        stages.iter().map(|(stage, _)| stage).collect::<Vec<_>>(),
        vec![
            StageName::BeforeTaskStarts,
            StageName::BeforePrPublished,
            StageName::AfterPrPublished,
            StageName::BeforePrMerged,
            StageName::AfterPrMerged,
            StageName::BeforeTaskCloses,
        ]
    );

    let starts = stages.checks(StageName::BeforeTaskStarts);
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0].name().as_str(), "board");
    assert_eq!(
        starts[0].run().expect("a command check"),
        &command(&["sh", "tools/board-free.sh"])
    );
    assert_eq!(starts[0].timeout().as_duration(), minutes(10));
    assert!(starts[0].wait());
    assert_eq!(starts[0].on_fail(), OnFail::Notify);
    assert_eq!(starts[0].follow_up(), None);

    let before_published = stages.checks(StageName::BeforePrPublished);
    assert_eq!(before_published.len(), 1);
    assert_eq!(before_published[0].name().as_str(), "spell");
    assert_eq!(before_published[0].timeout().as_duration(), minutes(5));
    assert!(!before_published[0].wait());
    assert_eq!(before_published[0].on_fail(), OnFail::Notify);

    let after_published = stages.checks(StageName::AfterPrPublished);
    assert_eq!(after_published.len(), 1);
    assert_eq!(after_published[0].name().as_str(), "links");
    assert!(!after_published[0].wait());
    assert_eq!(after_published[0].on_fail(), OnFail::Notify);

    let before_merged = stages.checks(StageName::BeforePrMerged);
    assert_eq!(before_merged.len(), 1);
    assert_eq!(before_merged[0].name().as_str(), "merge-check");
    assert!(!before_merged[0].wait());
    assert_eq!(before_merged[0].on_fail(), OnFail::Notify);

    let after_merged = stages.checks(StageName::AfterPrMerged);
    assert_eq!(after_merged.len(), 1);
    assert_eq!(after_merged[0].name().as_str(), "publish-check");
    assert!(!after_merged[0].wait());
    assert_eq!(after_merged[0].on_fail(), OnFail::Notify);
    assert_eq!(after_merged[0].follow_up(), None);

    let closes = stages.checks(StageName::BeforeTaskCloses);
    assert_eq!(closes.len(), 2);
    assert_eq!(closes[0].name().as_str(), "build-pdf");
    assert_eq!(closes[0].timeout().as_duration(), minutes(20));
    assert!(!closes[0].wait());
    assert_eq!(closes[0].on_fail(), OnFail::AskHuman);
    assert_eq!(closes[0].follow_up(), None);
    assert_eq!(closes[1].name().as_str(), "site");
    assert_eq!(closes[1].on_fail(), OnFail::FollowUpTask);
    assert_eq!(
        closes[1].follow_up().map(crate::config::RulesFileName::as_str),
        Some("fix-site.md")
    );

    assert_eq!(stages.retry().as_duration(), minutes(10));
    assert!(stages.task_checks());
}

#[test]
fn a_repository_without_the_new_keys_reads_as_before() {
    use crate::config::OnFail;

    let configs = Config::for_repos(BASE, &rules(&[("a", STAGES_EXAMPLE)])).unwrap();
    let stages = configs
        .get(&repo_name("a"))
        .repo(&repo_name("a"))
        .expect("repository a")
        .stages();

    assert!(
        stages.checks(StageName::BeforeTaskStarts).is_empty(),
        "before_task_starts"
    );
    assert!(
        stages.checks(StageName::BeforeTaskCloses).is_empty(),
        "before_task_closes"
    );
    assert_eq!(stages.retry().as_duration(), minutes(10));
    assert!(stages.task_checks());
    for (stage, checks) in stages.iter() {
        for check in checks {
            assert!(!check.wait(), "{stage:?} {}", check.name().as_str());
            assert_eq!(check.on_fail(), OnFail::Notify, "{stage:?} {}", check.name().as_str());
            assert_eq!(check.follow_up(), None, "{stage:?} {}", check.name().as_str());
        }
    }
}

#[test]
fn a_key_in_the_wrong_stage_is_refused() {
    for (text, stage, key) in [
        (
            "[repo.stages]\nbefore_pr_merged = [{ name = \"spell\", run = [\"true\"], wait = true }]\n",
            "before_pr_merged",
            "wait",
        ),
        (
            "[repo.stages]\nafter_pr_published = [{ name = \"spell\", run = [\"true\"], wait = false }]\n",
            "after_pr_published",
            "wait",
        ),
        (
            "[repo.stages]\nbefore_pr_published = [{ name = \"spell\", run = [\"true\"], on_fail = \"notify\" }]\n",
            "before_pr_published",
            "on_fail",
        ),
    ] {
        let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();
        let ConfigError::RulesParse { repo, source } = &error else {
            panic!("{stage}/{key}: expected RulesParse, got {error:?}");
        };
        assert_eq!(*repo, repo_name("a"), "{stage}/{key}");
        let message = source.to_string();
        assert!(message.contains(stage), "{stage}/{key}: {message}");
        assert!(message.contains(key), "{stage}/{key}: {message}");
        assert!(error.to_string().contains("rules/a.toml"), "{stage}/{key}: {error}");
    }
}

#[test]
fn follow_up_and_on_fail_must_go_together() {
    for (text, stage, key) in [
        (
            "[repo.stages]\nbefore_task_closes = [{ name = \"pdf\", run = [\"true\"], follow_up = \"fix.md\" }]\n",
            "before_task_closes",
            "follow_up",
        ),
        (
            "[repo.stages]\nbefore_task_closes = [{ name = \"pdf\", run = [\"true\"], on_fail = \"follow_up_task\" }]\n",
            "before_task_closes",
            "follow_up",
        ),
        (
            "[repo.stages]\nafter_pr_merged = [{ name = \"pdf\", run = [\"true\"], on_fail = \"notify\", follow_up = \"fix.md\" }]\n",
            "after_pr_merged",
            "follow_up",
        ),
        (
            "[repo.stages]\nbefore_task_starts = [{ name = \"pdf\", run = [\"true\"], follow_up = \"fix.md\" }]\n",
            "before_task_starts",
            "follow_up",
        ),
        (
            "[repo.stages]\nbefore_task_closes = [{ name = \"pdf\", run = [\"true\"], on_fail = \"follow_up_task\", follow_up = \"a/fix.md\" }]\n",
            "before_task_closes",
            "follow_up",
        ),
        (
            "[repo.stages]\nbefore_task_closes = [{ name = \"pdf\", run = [\"true\"], on_fail = \"follow_up_task\", follow_up = \"../fix.md\" }]\n",
            "before_task_closes",
            "follow_up",
        ),
        (
            "[repo.stages]\nbefore_task_closes = [{ name = \"pdf\", run = [\"true\"], on_fail = \"follow_up_task\", follow_up = \"..\" }]\n",
            "before_task_closes",
            "follow_up",
        ),
        (
            "[repo.stages]\nbefore_task_closes = [{ name = \"pdf\", run = [\"true\"], on_fail = \"follow_up_task\", follow_up = \"\" }]\n",
            "before_task_closes",
            "follow_up",
        ),
    ] {
        let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();
        let ConfigError::RulesParse { repo, source } = &error else {
            panic!("{stage}/{key}: expected RulesParse, got {error:?}");
        };
        assert_eq!(*repo, repo_name("a"), "{stage}/{key}");
        let message = source.to_string();
        assert!(message.contains(stage), "{stage}/{key}: {message}");
        assert!(message.contains(key), "{stage}/{key}: {message}");
        assert!(error.to_string().contains("rules/a.toml"), "{stage}/{key}: {error}");
    }
}

#[test]
fn retry_minutes_outside_1_to_1440_is_refused() {
    for retry in [0, 1441] {
        let text = format!("[repo.stages]\nretry_minutes = {retry}\n");
        let error = Config::for_repos(BASE, &rules(&[("a", &text)])).unwrap_err();
        let ConfigError::RulesParse { repo, source } = &error else {
            panic!("{retry}: expected RulesParse, got {error:?}");
        };
        assert_eq!(*repo, repo_name("a"), "{retry}");
        assert!(source.message().contains("retry_minutes"), "{retry}: {error:?}");
        assert!(error.to_string().contains("rules/a.toml"), "{retry}: {error}");
    }
    for retry in [1_u64, 1440] {
        let text = format!("[repo.stages]\nretry_minutes = {retry}\n");
        let configs = Config::for_repos(BASE, &rules(&[("a", &text)])).unwrap();
        let stages = configs
            .get(&repo_name("a"))
            .repo(&repo_name("a"))
            .expect("repository a")
            .stages();
        assert_eq!(stages.retry().as_duration(), minutes(retry));
    }
}

#[test]
fn task_checks_false_and_explicit_ask_human_are_read() {
    use crate::config::OnFail;

    let text = r#"
[repo.stages]
task_checks = false
before_task_starts = [{ name = "board", run = ["true"] }]
before_task_closes = [{ name = "pdf", run = ["true"], on_fail = "ask_human" }]
"#;
    let configs = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap();
    let stages = configs
        .get(&repo_name("a"))
        .repo(&repo_name("a"))
        .expect("repository a")
        .stages();

    assert!(!stages.task_checks());
    let starts = stages.checks(StageName::BeforeTaskStarts);
    assert_eq!(starts.len(), 1);
    assert!(!starts[0].wait());
    let closes = stages.checks(StageName::BeforeTaskCloses);
    assert_eq!(closes.len(), 1);
    assert_eq!(closes[0].on_fail(), OnFail::AskHuman);
}

const RESOURCE_EXAMPLE: &str = r#"
[resources.rp2350]
devices = ["/dev/ttyACM0"]
"#;

fn resource_name(name: &str) -> CheckName {
    name.parse().expect("valid resource name")
}

#[test]
fn a_resource_is_read_with_its_defaults() {
    let configs = Config::for_repos(BASE, &rules(&[("a", RESOURCE_EXAMPLE)])).unwrap();

    let resource = configs
        .resources()
        .get(&resource_name("rp2350"))
        .expect("resource rp2350");
    assert_eq!(resource.devices().len(), 1);
    assert_eq!(resource.devices()[0].as_path(), std::path::Path::new("/dev/ttyACM0"));
    assert_eq!(resource.hold(), minutes(30));
    assert_eq!(resource.wait(), minutes(60));
}

#[test]
fn a_resource_keeps_its_hold_and_wait_minutes() {
    let text =
        "[resources.rp2350]\ndevices = [\"/dev/ttyACM0\", \"/dev/ttyACM1\"]\nhold_minutes = 5\nwait_minutes = 7\n";
    let configs = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap();

    let resource = configs
        .resources()
        .get(&resource_name("rp2350"))
        .expect("resource rp2350");
    assert_eq!(resource.devices().len(), 2);
    assert_eq!(resource.hold(), minutes(5));
    assert_eq!(resource.wait(), minutes(7));
}

#[test]
fn a_resource_with_a_relative_or_dotted_path_is_refused() {
    for devices in [r#"["dev/ttyACM0"]"#, r#"["/dev/../etc/passwd"]"#] {
        let text = format!("[resources.rp2350]\ndevices = {devices}\n");
        let error = Config::for_repos(BASE, &rules(&[("a", &text)])).unwrap_err();

        assert!(
            matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains("`devices`")),
            "{error:?}"
        );
    }
}

#[test]
fn a_resource_with_no_devices_or_more_than_eight_is_refused() {
    let nine = (0..9)
        .map(|n| format!("\"/dev/ttyUSB{n}\""))
        .collect::<Vec<_>>()
        .join(", ");
    for devices in ["[]".to_owned(), format!("[{nine}]")] {
        let text = format!("[resources.rp2350]\ndevices = {devices}\n");
        let error = Config::for_repos(BASE, &rules(&[("a", &text)])).unwrap_err();

        assert!(
            matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains("`devices`")),
            "{error:?}"
        );
    }
}

#[test]
fn a_resource_hold_or_wait_outside_its_bounds_is_refused() {
    for key in [
        "hold_minutes = 0",
        "hold_minutes = 241",
        "wait_minutes = 0",
        "wait_minutes = 1441",
    ] {
        let text = format!("[resources.rp2350]\ndevices = [\"/dev/ttyACM0\"]\n{key}\n");
        let error = Config::for_repos(BASE, &rules(&[("a", &text)])).unwrap_err();

        assert!(
            matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains("`[resources.rp2350]`")),
            "{key}: {error:?}"
        );
    }
}

#[test]
fn a_resource_with_an_unknown_key_is_refused_naming_it() {
    let text = "[resources.rp2350]\ndevices = [\"/dev/ttyACM0\"]\ncolour = \"red\"\n";
    let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::RulesParse { repo, source } if *repo == repo_name("a") && source.message().contains("colour")),
        "{error:?}"
    );
}

#[test]
fn resources_in_agents_toml_are_refused() {
    let text = format!("{BASE}{RESOURCE_EXAMPLE}");
    let error = Config::for_repos(&text, &rules(&[("a", "[review]\nfix_passes = 1\n")])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::Parse(source) if source.message().contains("only in rules")),
        "{error:?}"
    );
}

#[test]
fn the_same_resource_with_other_devices_in_two_rules_files_stops_the_start() {
    let other = "[resources.rp2350]\ndevices = [\"/dev/ttyACM1\"]\n";
    let error = Config::for_repos(BASE, &rules(&[("a", RESOURCE_EXAMPLE), ("b", other)])).unwrap_err();

    assert!(
        matches!(&error, ConfigError::ResourcesDiffer { name, first, second } if name.as_str() == "rp2350" && *first == repo_name("a") && *second == repo_name("b")),
        "{error:?}"
    );
}

#[test]
fn the_same_resource_with_the_same_devices_in_two_rules_files_is_merged() {
    let configs = Config::for_repos(BASE, &rules(&[("a", RESOURCE_EXAMPLE), ("b", RESOURCE_EXAMPLE)])).unwrap();

    let resource = configs
        .resources()
        .get(&resource_name("rp2350"))
        .expect("resource rp2350");
    assert_eq!(resource.devices()[0].as_path(), std::path::Path::new("/dev/ttyACM0"));
}

#[test]
fn the_same_devices_with_other_limits_in_two_rules_files_are_merged_with_the_longest_limits() {
    let short = "[resources.rp2350]\ndevices = [\"/dev/ttyACM0\"]\nhold_minutes = 5\nwait_minutes = 7\n";
    let long = "[resources.rp2350]\ndevices = [\"/dev/ttyACM0\"]\nhold_minutes = 20\n";
    let configs = Config::for_repos(BASE, &rules(&[("a", short), ("b", long)])).unwrap();

    let resource = configs
        .resources()
        .get(&resource_name("rp2350"))
        .expect("resource rp2350");
    assert_eq!(resource.devices()[0].as_path(), std::path::Path::new("/dev/ttyACM0"));
    assert_eq!(resource.hold(), minutes(20));
    assert_eq!(resource.wait(), minutes(60));
}

#[test]
fn a_resource_hold_and_wait_at_their_bounds_are_accepted() {
    for text in [
        "[resources.rp2350]\ndevices = [\"/dev/ttyACM0\"]\nhold_minutes = 1\nwait_minutes = 1\n",
        "[resources.rp2350]\ndevices = [\"/dev/ttyACM0\"]\nhold_minutes = 240\nwait_minutes = 1440\n",
    ] {
        let configs = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap();
        assert!(configs.resources().get(&resource_name("rp2350")).is_some(), "{text}");
    }
}

#[test]
fn a_resource_with_eight_devices_is_accepted() {
    let eight = (0..8)
        .map(|n| format!("\"/dev/ttyUSB{n}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let text = format!("[resources.rp2350]\ndevices = [{eight}]\n");
    let configs = Config::for_repos(BASE, &rules(&[("a", &text)])).unwrap();

    let resource = configs
        .resources()
        .get(&resource_name("rp2350"))
        .expect("resource rp2350");
    assert_eq!(resource.devices().len(), 8);
}

#[test]
fn a_rules_file_without_resources_reads_as_before() {
    let configs = Config::for_repos(BASE, &rules(&[("a", STAGES_EXAMPLE)])).unwrap();

    assert!(configs.resources().is_empty());
}

#[test]
fn an_agent_check_with_a_checklist_is_read() {
    use crate::config::OnFail;

    let text = "[repo.stages]\n\
        after_pr_merged = [{ name = \"changelog-reads\", kind = \"agent\", checklist = \"changelog-checklist.md\" }]\n";
    let configs = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap();
    let checks = configs
        .get(&repo_name("a"))
        .repo(&repo_name("a"))
        .expect("repository a")
        .stages()
        .checks(StageName::AfterPrMerged);

    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].name().as_str(), "changelog-reads");
    assert_eq!(
        checks[0].checklist().map(crate::config::RulesFileName::as_str),
        Some("changelog-checklist.md")
    );
    assert_eq!(checks[0].timeout().as_duration(), minutes(10));
    assert_eq!(checks[0].on_fail(), OnFail::Notify);
    assert_eq!(checks[0].follow_up(), None);
}

#[test]
fn an_agent_check_without_a_checklist_is_refused() {
    let text = "[repo.stages]\n\
        after_pr_merged = [{ name = \"changelog-reads\", kind = \"agent\" }]\n";
    let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();

    assert_refused_check(&error, "changelog-reads", "after_pr_merged", &["checklist"]);
}

#[test]
fn a_checklist_without_kind_agent_is_refused() {
    let text = "[repo.stages]\n\
        after_pr_merged = [{ name = \"docs\", checklist = \"docs.md\" }]\n";
    let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();

    assert_refused_check(&error, "docs", "after_pr_merged", &["checklist", "agent"]);
}

#[test]
fn an_agent_check_with_run_is_refused() {
    let text = "[repo.stages]\n\
        after_pr_merged = [{ name = \"changelog-reads\", kind = \"agent\", checklist = \"c.md\", run = [\"true\"] }]\n";
    let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();

    assert_refused_check(&error, "changelog-reads", "after_pr_merged", &["run"]);
}

#[test]
fn an_agent_check_with_wait_is_refused() {
    let text = "[repo.stages]\n\
        after_pr_merged = [{ name = \"changelog-reads\", kind = \"agent\", checklist = \"c.md\", wait = true }]\n";
    let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();

    assert_refused_check(&error, "changelog-reads", "after_pr_merged", &["wait"]);
}

#[test]
fn an_agent_check_before_task_starts_or_before_pr_published_is_refused() {
    for (stage, text) in [
        (
            "before_task_starts",
            "[repo.stages]\nbefore_task_starts = [{ name = \"early\", kind = \"agent\", checklist = \"c.md\" }]\n",
        ),
        (
            "before_pr_published",
            "[repo.stages]\nbefore_pr_published = [{ name = \"early\", kind = \"agent\", checklist = \"c.md\" }]\n",
        ),
    ] {
        let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();

        assert_refused_check(&error, "early", stage, &["agent"]);
    }
}

#[test]
fn an_unknown_check_kind_is_refused() {
    let text = "[repo.stages]\n\
        after_pr_merged = [{ name = \"odd\", kind = \"sunshine\" }]\n";
    let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();

    assert_refused_check(&error, "odd", "after_pr_merged", &["sunshine"]);
}

#[test]
fn a_command_check_without_run_is_refused() {
    let text = "[repo.stages]\n\
        after_pr_merged = [{ name = \"spell\" }]\n";
    let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();

    assert_refused_check(&error, "spell", "after_pr_merged", &["run"]);
}

#[test]
fn a_rules_file_without_kind_reads_as_before() {
    let configs = Config::for_repos(BASE, &rules(&[("a", STAGES_EXAMPLE)])).unwrap();
    let stages = configs
        .get(&repo_name("a"))
        .repo(&repo_name("a"))
        .expect("repository a")
        .stages();

    for (stage, checks) in stages.iter() {
        for check in checks {
            assert!(check.checklist().is_none(), "{stage:?} {}", check.name().as_str());
        }
    }
    assert_eq!(
        stages.checks(StageName::AfterPrMerged)[0].name().as_str(),
        "publish-check"
    );
}

/// Requires a rules refusal to name the rules file, the stage, the check and every `part` of the mistake.
fn assert_refused_check(error: &ConfigError, check: &str, stage: &str, parts: &[&str]) {
    let ConfigError::RulesParse { repo, source } = error else {
        panic!("{stage}/{check}: expected RulesParse, got {error:?}");
    };
    assert_eq!(*repo, repo_name("a"), "{stage}/{check}");
    let message = source.to_string();
    assert!(message.contains(stage), "{stage}/{check}: {message}");
    assert!(message.contains(check), "{stage}/{check}: {message}");
    for part in parts {
        assert!(message.contains(part), "{stage}/{check}/{part}: {message}");
    }
    assert!(error.to_string().contains("rules/a.toml"), "{stage}/{check}: {error}");
}

#[test]
fn a_token_on_a_branch_side_stage_is_refused() {
    for stage in [
        StageName::BeforeTaskStarts,
        StageName::BeforePrPublished,
        StageName::AfterPrPublished,
        StageName::BeforePrMerged,
    ] {
        let text = format!(
            "[repo.stages]\n{} = [{{ name = \"deploy\", run = [\"true\"], token = \"deploy\" }}]\n",
            stage.as_str()
        );
        let error = Config::for_repos(BASE, &rules(&[("a", &text)])).unwrap_err();
        let ConfigError::RulesParse { repo, source } = &error else {
            panic!("{}: expected RulesParse, got {error:?}", stage.as_str());
        };
        assert_eq!(*repo, repo_name("a"), "{}", stage.as_str());
        let message = source.to_string();
        assert!(message.contains("token"), "{}: {message}", stage.as_str());
        assert!(message.contains(stage.as_str()), "{}: {message}", stage.as_str());
        assert!(
            error.to_string().contains("rules/a.toml"),
            "{}: {error}",
            stage.as_str()
        );
    }
}

#[test]
fn a_token_on_an_agent_check_is_refused() {
    let text = r#"
[repo.stages]
after_pr_merged = [{ name = "judge", kind = "agent", checklist = "judge.md", token = "deploy" }]
"#;
    let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();
    let ConfigError::RulesParse { repo, source } = &error else {
        panic!("expected RulesParse, got {error:?}");
    };
    assert_eq!(*repo, repo_name("a"));
    let message = source.to_string();
    assert!(message.contains("token"), "{message}");
    assert!(message.contains("after_pr_merged"), "{message}");
    assert!(message.contains("judge"), "{message}");
    assert!(error.to_string().contains("rules/a.toml"), "{error}");
}

#[test]
fn a_token_is_read_on_after_merge_and_closing_command_checks() {
    let text = r#"
[repo.stages]
after_pr_merged = [{ name = "deploy", run = ["true"], token = "deploy" }]
before_task_closes = [{ name = "site", run = ["true"], token = "site-token" }]
"#;
    let configs = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap();
    let stages = configs
        .get(&repo_name("a"))
        .repo(&repo_name("a"))
        .expect("repository a")
        .stages();
    let after = stages.checks(StageName::AfterPrMerged);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].token(), Some(&"deploy".parse().unwrap()));
    let closes = stages.checks(StageName::BeforeTaskCloses);
    assert_eq!(closes.len(), 1);
    assert_eq!(closes[0].token(), Some(&"site-token".parse().unwrap()));
}

#[test]
fn needs_with_an_undeclared_name_is_refused() {
    let only_a = "[repo.stages]\n\
        before_task_closes = [{ name = \"flash\", run = [\"sh\", \"tools/flash.sh\"], needs = [\"rp2350\"] }]\n";
    let error = Config::for_repos(BASE, &rules(&[("a", only_a)])).unwrap_err();
    assert_refused_check(&error, "flash", "before_task_closes", &["rp2350"]);

    let declared_in_b = "[resources.rp2350]\ndevices = [\"/dev/ttyACM0\"]\n";
    let cross_repo = Config::for_repos(BASE, &rules(&[("a", only_a), ("b", declared_in_b)])).unwrap_err();
    assert_refused_check(&cross_repo, "flash", "before_task_closes", &["rp2350"]);
}

#[test]
fn needs_accepts_one_to_four_declared_resources_on_allowed_stages() {
    let text = "\
[resources.alpha]
devices = [\"/dev/ttyACM0\"]
[resources.beta]
devices = [\"/dev/ttyACM1\"]
[resources.delta]
devices = [\"/dev/ttyACM2\"]
[resources.gamma]
devices = [\"/dev/ttyACM3\"]

[repo.stages]
before_task_starts = [{ name = \"s1\", run = [\"true\"], needs = [\"beta\"] }]
after_pr_published = [{ name = \"s2\", run = [\"true\"], needs = [\"gamma\", \"alpha\"] }]
before_pr_merged = [{ name = \"s3\", run = [\"true\"], needs = [\"delta\", \"beta\", \"alpha\"] }]
after_pr_merged = [
  { name = \"s4\", run = [\"true\"], needs = [\"gamma\", \"beta\", \"delta\", \"alpha\"] },
  { name = \"plain\", run = [\"true\"] },
]
before_task_closes = [{ name = \"s5\", run = [\"true\"], needs = [\"alpha\"] }]
";
    let configs = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap();
    let stages = configs
        .get(&repo_name("a"))
        .repo(&repo_name("a"))
        .expect("repository a")
        .stages();

    let names = |stage: StageName, index: usize| -> Vec<&str> {
        stages.checks(stage)[index]
            .needs()
            .iter()
            .map(CheckName::as_str)
            .collect()
    };
    assert_eq!(names(StageName::BeforeTaskStarts, 0), vec!["beta"]);
    assert_eq!(names(StageName::AfterPrPublished, 0), vec!["alpha", "gamma"]);
    assert_eq!(names(StageName::BeforePrMerged, 0), vec!["alpha", "beta", "delta"]);
    assert_eq!(
        names(StageName::AfterPrMerged, 0),
        vec!["alpha", "beta", "delta", "gamma"]
    );
    assert_eq!(names(StageName::AfterPrMerged, 1), Vec::<&str>::new());
    assert_eq!(names(StageName::BeforeTaskCloses, 0), vec!["alpha"]);
}

#[test]
fn needs_on_before_pr_published_is_refused() {
    let text = "\
[resources.rp2350]
devices = [\"/dev/ttyACM0\"]

[repo.stages]
before_pr_published = [{ name = \"flash\", run = [\"true\"], needs = [\"rp2350\"] }]
";
    let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();
    assert_refused_check(&error, "flash", "before_pr_published", &["needs"]);
}

#[test]
fn needs_on_an_agent_check_is_refused() {
    let text = "\
[resources.rp2350]
devices = [\"/dev/ttyACM0\"]

[repo.stages]
after_pr_merged = [{ name = \"review\", kind = \"agent\", checklist = \"c.md\", needs = [\"rp2350\"] }]
";
    let error = Config::for_repos(BASE, &rules(&[("a", text)])).unwrap_err();
    assert_refused_check(&error, "review", "after_pr_merged", &["agent", "needs"]);
}

#[test]
fn needs_empty_or_over_four_or_duplicate_is_refused() {
    let resources = "\
[resources.a1]
devices = [\"/dev/ttyACM0\"]
[resources.a2]
devices = [\"/dev/ttyACM1\"]
[resources.a3]
devices = [\"/dev/ttyACM2\"]
[resources.a4]
devices = [\"/dev/ttyACM3\"]
[resources.a5]
devices = [\"/dev/ttyACM4\"]
";
    let empty = format!(
        "{resources}\n[repo.stages]\nbefore_task_closes = [{{ name = \"flash\", run = [\"true\"], needs = [] }}]\n"
    );
    let error = Config::for_repos(BASE, &rules(&[("a", &empty)])).unwrap_err();
    assert_refused_check(&error, "flash", "before_task_closes", &["needs"]);

    let five = format!(
        "{resources}\n[repo.stages]\nbefore_task_closes = [{{ name = \"flash\", run = [\"true\"], needs = [\"a1\", \"a2\", \"a3\", \"a4\", \"a5\"] }}]\n"
    );
    let error = Config::for_repos(BASE, &rules(&[("a", &five)])).unwrap_err();
    assert_refused_check(&error, "flash", "before_task_closes", &["needs"]);

    let duplicate = format!(
        "{resources}\n[repo.stages]\nbefore_task_closes = [{{ name = \"flash\", run = [\"true\"], needs = [\"a1\", \"a1\"] }}]\n"
    );
    let error = Config::for_repos(BASE, &rules(&[("a", &duplicate)])).unwrap_err();
    assert_refused_check(&error, "flash", "before_task_closes", &["a1"]);
}

#[test]
fn a_repo_rules_file_lists_supervisor_documents() {
    let configs = Config::for_repos(
        BASE,
        &rules(&[(
            "a",
            "[repo]\nsupervisor_documents = [\"Roadmap.md\", \"docs/goals.md\"]\n",
        )]),
    )
    .expect("rules with supervisor documents are valid");

    let repo = configs.global().repo(&repo_name("a")).expect("repository a");
    assert_eq!(
        repo.supervisor_documents
            .iter()
            .map(RepoPath::as_str)
            .collect::<Vec<_>>(),
        ["Roadmap.md", "docs/goals.md"]
    );
}

#[test]
fn agents_toml_lists_repository_supervisor_documents_and_refuses_escaping_paths() {
    let base = r#"
[repos.a]
base_branch = "main"
gate = ["true"]
"#;
    let valid = format!("{base}supervisor_documents = [\"Roadmap.md\"]\n");
    let config = Config::from_toml_str(&valid).expect("valid repository supervisor documents");
    let repo = config.repo(&repo_name("a")).expect("repository a");
    assert_eq!(
        repo.supervisor_documents
            .iter()
            .map(RepoPath::as_str)
            .collect::<Vec<_>>(),
        ["Roadmap.md"]
    );

    for bad in ["../secret.md", "/etc/passwd", "docs/../secret.md"] {
        let invalid = format!("{base}supervisor_documents = [{bad:?}]\n");
        let error = Config::from_toml_str(&invalid).expect_err("escaping document path must be refused");
        let ConfigError::Parse(parse) = &error else {
            panic!("{bad}: expected a parse error, got {error:?}");
        };
        assert!(parse.message().contains(bad), "{bad}: {error}");
    }
}

#[test]
fn security_confinement_keys_are_refused_as_machine_wide_in_project_rules() {
    for (key, value) in [("level", "\"strict\""), ("reader_programs", "[\"git\"]")] {
        let text = format!("[security]\n{key} = {value}\n");
        let error = Config::for_repos(BASE, &rules(&[("a", &text)])).unwrap_err();

        assert!(
            matches!(&error, ConfigError::RulesMachineWide { repo, key: refused }
                if *repo == repo_name("a") && *refused == format!("[security] {key}")),
            "{error:?}"
        );
    }
}
