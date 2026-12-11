//! The `[control]` section: the default and the explicit values of `require_token`.

use crate::config::{Config, ConfigError};

const AGENTS: &str = "[agents.codex]\ncli = \"codex\"\n[tiers]\nnormal = [\"codex\"]\n";

#[test]
fn require_token_is_off_by_default_and_follows_the_explicit_value() {
    for (section, expected) in [
        ("", false),
        ("[control]\nrequire_token = false\n", false),
        ("[control]\nrequire_token = true\n", true),
    ] {
        let config = Config::from_toml_str(&format!("{AGENTS}{section}")).expect("valid control section");
        assert_eq!(config.control().require_token(), expected, "{section}");
    }
}

#[test]
fn control_rejects_unknown_keys_and_non_boolean_values() {
    for section in [
        "[control]\nunknown = true\n",
        "[control]\nrequire_token = \"yes\"\n",
        "[control]\nrequire_token = 1\n",
    ] {
        let error = Config::from_toml_str(&format!("{AGENTS}{section}")).expect_err("invalid control section");
        assert!(matches!(error, ConfigError::Parse(_)), "{section}");
    }
}
