//! Verification configuration defaults and explicit policies.

use super::Census;
use crate::config::{Config, ConfigError};

const AGENTS: &str = "[agents.codex]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex\"]\n";

#[test]
fn verification_defaults_and_explicit_cache_policies() {
    for (section, expected) in [
        ("", (true, false)),
        ("[verify]\nsandbox = false\n", (false, false)),
        ("[verify]\nkeep_target = true\n", (true, true)),
        ("[verify]\nsandbox = false\nkeep_target = true\n", (false, true)),
    ] {
        let config = Config::from_toml_str(&format!("{AGENTS}{section}")).expect("valid policy");
        assert_eq!(
            (config.verify().sandbox(), config.verify().keep_target()),
            expected,
            "{section}"
        );
    }
}

#[test]
fn verification_rejects_unknown_keys_and_non_boolean_values() {
    for section in [
        "[verify]\nunknown = true\n",
        "[verify]\nsandbox = \"yes\"\n",
        "[verify]\nkeep_target = 1\n",
    ] {
        let error = Config::from_toml_str(&format!("{AGENTS}{section}")).expect_err("invalid policy");
        assert!(matches!(error, ConfigError::Parse(_)));
    }
}

#[test]
fn census_defaults_to_off_and_accepts_only_known_modes() {
    for (section, expected) in [
        ("", Census::Off),
        ("[verify]\ncensus = \"off\"\n", Census::Off),
        ("[verify]\ncensus = \"nextest\"\n", Census::Nextest),
    ] {
        let config = Config::from_toml_str(&format!("{AGENTS}{section}")).expect("valid census policy");
        assert_eq!(config.verify().census(), expected);
    }
    for value in ["\"all\"", "true", "1"] {
        let error =
            Config::from_toml_str(&format!("{AGENTS}[verify]\ncensus = {value}\n")).expect_err("invalid census mode");
        assert!(matches!(error, ConfigError::Parse(_)));
    }
}

#[test]
fn fresh_target_disables_retention_and_preserves_sandbox_and_census() {
    for sandbox in [false, true] {
        let config = Config::from_toml_str(&format!(
            "{AGENTS}[verify]\nsandbox = {sandbox}\nkeep_target = true\ncensus = \"nextest\"\n"
        ))
        .unwrap();
        let fresh = config.verify().fresh_target();
        assert_eq!(
            (fresh.sandbox(), fresh.keep_target(), fresh.census()),
            (sandbox, false, Census::Nextest)
        );
    }
}

#[test]
fn gates_at_once_defaults_to_one_when_absent() {
    let config = Config::from_toml_str(AGENTS).expect("valid policy");
    assert_eq!(config.verify().gates_at_once(), 1);
}

#[test]
fn gates_at_once_accepts_three() {
    let config =
        Config::from_toml_str(&format!("{AGENTS}[verify]\ngates_at_once = 3\n")).expect("valid policy");
    assert_eq!(config.verify().gates_at_once(), 3);
}

#[test]
fn gates_at_once_rejects_zero() {
    let error =
        Config::from_toml_str(&format!("{AGENTS}[verify]\ngates_at_once = 0\n")).expect_err("invalid policy");
    assert!(matches!(error, ConfigError::Parse(_)));
}

#[test]
fn gates_at_once_rejects_four() {
    let error =
        Config::from_toml_str(&format!("{AGENTS}[verify]\ngates_at_once = 4\n")).expect_err("invalid policy");
    assert!(matches!(error, ConfigError::Parse(_)));
}
