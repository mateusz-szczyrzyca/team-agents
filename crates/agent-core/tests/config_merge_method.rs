//! Repository merge methods from either configuration source.

use agent_core::config::{Config, ConfigError, MergeMethod, RepoName};
use std::collections::BTreeMap;

/// One repository with optional explicit merge policy.
fn config(extra: &str) -> String {
    format!("[repos.example]\nbase_branch = \"main\"\ngate = [\"true\"]\n{extra}")
}

#[test]
fn merge_method_is_read_from_the_repo_and_the_rules_file() {
    let repo: RepoName = "example".parse().unwrap();
    let default = Config::from_toml_str(&config("")).unwrap();
    assert_eq!(default.repo(&repo).unwrap().merge_method, MergeMethod::Merge);
    for (value, expected) in [("merge", MergeMethod::Merge), ("squash", MergeMethod::Squash)] {
        let setting = format!("merge_method = {value:?}\n");
        let direct = Config::from_toml_str(&config(&setting)).unwrap();
        assert_eq!(direct.repo(&repo).unwrap().merge_method, expected);
        let rules = BTreeMap::from([(repo.clone(), format!("[repo]\n{setting}"))]);
        let overlaid = Config::for_repos(&config(""), &rules).unwrap();
        assert_eq!(overlaid.get(&repo).repo(&repo).unwrap().merge_method, expected);
        assert_eq!(overlaid.global().repo(&repo).unwrap().merge_method, expected);
    }
}

#[test]
fn merge_method_in_both_places_is_refused() {
    let repo: RepoName = "example".parse().unwrap();
    for second in ["merge", "squash"] {
        let rules = BTreeMap::from([(repo.clone(), format!("[repo]\nmerge_method = {second:?}\n"))]);
        let error = Config::for_repos(&config("merge_method = \"merge\"\n"), &rules).unwrap_err();
        assert!(
            matches!(error, ConfigError::RulesTwice { repo: actual, key } if actual == repo && key == "merge_method")
        );
    }
}

#[test]
fn an_unknown_merge_method_is_refused_with_its_value() {
    let repo: RepoName = "example".parse().unwrap();
    for value in ["rebase", "unknown", "żółw", ""] {
        let setting = format!("merge_method = {value:?}\n");
        let error = Config::from_toml_str(&config(&setting)).unwrap_err();
        let ConfigError::Parse(source) = error else {
            panic!("expected a TOML parse error")
        };
        assert!(
            source.message().contains(&format!("unknown variant `{value}`")),
            "{source}"
        );
        let rules = BTreeMap::from([(repo.clone(), format!("[repo]\n{setting}"))]);
        let error = Config::for_repos(&config(""), &rules).unwrap_err();
        let ConfigError::RulesParse {
            repo: invalid_repo,
            source,
        } = error
        else {
            panic!("expected a rules-file parse error")
        };
        assert_eq!(invalid_repo, repo);
        assert!(
            source.message().contains(&format!("unknown variant `{value}`")),
            "{source}"
        );
    }
}
