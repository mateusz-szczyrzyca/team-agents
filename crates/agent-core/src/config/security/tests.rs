//! Security configuration defaults and parsing boundaries.

use super::*;
use crate::config::{Config, ConfigError};

/// One normal agent and one eligible investigator.
const CONFIG: &str = r#"
[agents.normal]
cli = "codex"
[tiers]
normal = ["normal"]
workers = []
[investigators.audit]
cli = "claude"
"#;

/// The default prefixes, expressed using the repository's glob syntax.
const PATHS: &[&str] = &[
    "crates/agent-core/src/sandbox*",
    "crates/agent-core/src/sandbox*/",
    "crates/agent-runtime/src/sandbox*",
    "crates/agent-runtime/src/sandbox*/",
    "crates/agent-runtime/src/run/launch*",
    "crates/agent-runtime/src/run/launch*/",
    "crates/agent/src/commands/sandbox_exec.rs",
    "crates/agent-runtime/src/contained_file.rs",
    "config/quadlet/",
    "config/systemd/",
    "Containerfile",
    "crates/agent-core/src/cgroup*",
    "crates/agent-core/src/cgroup*/",
    "crates/agent-runtime/src/cgroup*",
    "crates/agent-runtime/src/cgroup*/",
    "crates/agent-core/src/decide/control.rs",
    "crates/agent/src/daemon/access.rs",
    "crates/agent/src/daemon/control*",
    "crates/agent/src/daemon/control*/",
    "crates/agent-runtime/src/control_tokens*",
    "crates/agent-runtime/src/control_tokens*/",
    "crates/agent-runtime/src/cli_socket*",
    "crates/agent-runtime/src/cli_socket*/",
    "crates/agent-runtime/src/github*",
    "crates/agent-runtime/src/github*/",
    "crates/agent/src/daemon/merge*",
    "crates/agent/src/daemon/merge*/",
    "crates/agent/src/daemon/pr*",
    "crates/agent/src/daemon/pr*/",
    "crates/agent/src/daemon/review*",
    "crates/agent/src/daemon/review*/",
    "crates/agent-runtime/src/settings*",
    "crates/agent-runtime/src/settings*/",
    "crates/agent-runtime/src/debug_redaction*",
    "crates/agent-runtime/src/debug_redaction*/",
    "crates/agent-runtime/src/git*",
    "crates/agent-runtime/src/git*/",
    "crates/agent-runtime/src/commit_guard*",
    "crates/agent-runtime/src/commit_guard*/",
    "crates/agent-core/src/decide/checks*",
    "crates/agent-core/src/decide/checks*/",
    "crates/agent-core/src/decide/commit_guard*",
    "crates/agent-core/src/decide/commit_guard*/",
    "crates/agent-core/src/config/security*",
    "crates/agent-core/src/config/security*/",
    "tools/",
    "Makefile",
    ".github/",
    "AGENTS.md",
    "CLAUDE.md",
    "crates/agent/src/daemon/bus_host*",
    "crates/agent/src/daemon/bus_host*/",
    "crates/agent/src/daemon/bus_security.rs",
    "agentbus/",
    "prompts/",
    "build.rs",
    ".cargo/",
    "rust-toolchain.toml",
    "Cargo.toml",
    "Cargo.lock",
];

/// Appends a security table to a minimal valid configuration.
fn config(table: &str) -> Result<Config, ConfigError> {
    Config::from_toml_str(&format!("{CONFIG}\n[security]\n{table}\n"))
}

#[test]
fn security_defaults_to_off_with_the_default_paths_and_document() {
    let configured = Config::from_toml_str(CONFIG).unwrap();
    let defaults = configured.security();
    assert_eq!(defaults.check(), SecurityCheck::Off);
    assert_eq!(defaults.agents(), &[]);
    assert_eq!(defaults.document(), Path::new("security/security-threats.md"));
    assert_eq!(
        defaults
            .paths()
            .as_slice()
            .iter()
            .map(crate::repo_path::PathPattern::as_str)
            .collect::<Vec<_>>(),
        PATHS
    );
    assert_eq!(&Security::default(), defaults);
    assert_eq!(config("").unwrap().security(), defaults);
    for path in [
        "crates/agent-core/src/sandbox.rs",
        "crates/agent-core/src/sandbox/tests.rs",
        "crates/agent/src/daemon/review.rs",
        "crates/agent/src/daemon/review/tests.rs",
        "config/quadlet/agent.container",
        ".github/workflows/test.yml",
        "crates/agent-core/src/config/security/tests.rs",
    ] {
        assert!(defaults.paths().matches(&path.parse().unwrap()), "{path}");
    }
    assert!(!defaults.paths().matches(&"docs/guide.md".parse().unwrap()));
}

#[test]
fn security_check_reads_off_always_and_paths_and_refuses_another_word() {
    for (word, expected) in [
        ("off", SecurityCheck::Off),
        ("always", SecurityCheck::Always),
        ("paths", SecurityCheck::Paths),
    ] {
        assert_eq!(
            config(&format!("check = \"{word}\"")).unwrap().security().check(),
            expected
        );
    }
    assert!(matches!(config("check = \"sometimes\""), Err(ConfigError::Parse(_))));
}

#[test]
fn security_agents_refuses_an_unknown_agent() {
    let err = config("agents = [\"missing\"]").unwrap_err();
    assert!(matches!(err, ConfigError::SecurityAgentUnknown { name } if name.as_str() == "missing"));
}

#[test]
fn security_agents_refuses_an_agent_twice() {
    let err = config("agents = [\"audit\", \"audit\"]").unwrap_err();
    assert!(matches!(err, ConfigError::SecurityAgentTwice { name } if name.as_str() == "audit"));
}

#[test]
fn security_agents_refuses_an_agent_that_is_not_an_investigator() {
    let err = config("agents = [\"normal\"]").unwrap_err();
    assert!(matches!(err, ConfigError::SecurityAgentNotInvestigator { name } if name.as_str() == "normal"));
}

#[test]
fn security_refuses_an_unknown_key() {
    assert_eq!(
        config("check = \"off\"").unwrap().security().check(),
        SecurityCheck::Off
    );
    assert!(matches!(config("checks = \"off\""), Err(ConfigError::Parse(_))));
}

#[test]
fn security_accepts_custom_paths_investigators_and_unicode_document() {
    let configured = config(
        r#"check = "paths"
paths = ["private/", "*.token"]
agents = ["audit"]
document = "sécurité/threats.md""#,
    )
    .unwrap();
    let security = configured.security();
    assert_eq!(security.agents(), &["audit".parse::<AgentName>().unwrap()]);
    assert_eq!(security.document(), Path::new("sécurité/threats.md"));
    assert!(security.paths().matches(&"private/file.rs".parse().unwrap()));
    assert!(security.paths().matches(&"dir/secret.token".parse().unwrap()));
    assert!(!security.paths().matches(&"src/lib.rs".parse().unwrap()));
    assert_eq!(config("paths = []").unwrap().security().paths().as_slice(), &[]);
    assert_eq!(
        config("document = \"/opt/security/threats.md\"")
            .unwrap()
            .security()
            .document(),
        Path::new("/opt/security/threats.md")
    );
}

#[test]
fn security_refuses_an_empty_document_even_when_off() {
    assert_eq!(
        config("check = \"off\"").unwrap().security().check(),
        SecurityCheck::Off
    );
    assert!(matches!(
        config("document = \"\""),
        Err(ConfigError::SecurityDocumentEmpty)
    ));
}

#[test]
fn the_template_has_the_security_section_at_its_defaults() {
    let template = include_str!("../../../../../config/agents.example.toml");
    assert!(template.contains("[security]"));
    let example = template
        .lines()
        .skip_while(|line| *line != "# [security]")
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.strip_prefix("# "))
        .filter(|line| line.starts_with('[') || line.contains(" = ") || line.starts_with("    ") || *line == "]")
        .collect::<Vec<_>>()
        .join("\n");
    let value: toml::Value = toml::from_str(&example).unwrap();
    assert_eq!(value["security"]["check"].as_str(), Some("off"));
    assert_eq!(value["security"]["agents"].as_array().unwrap().len(), 0);
    assert_eq!(
        value["security"]["document"].as_str(),
        Some("security/security-threats.md")
    );
    assert_eq!(
        value["security"]["paths"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect::<Vec<_>>(),
        PATHS
    );
    assert_eq!(
        Config::from_toml_str(template).unwrap().security(),
        &Security::default()
    );
}
