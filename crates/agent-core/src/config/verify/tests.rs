//! Verification configuration defaults and explicit policies.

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
