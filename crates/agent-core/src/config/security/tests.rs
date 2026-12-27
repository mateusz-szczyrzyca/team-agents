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

#[test]
fn the_security_level_is_normal_by_default() {
    let configured = Config::from_toml_str(CONFIG).unwrap();
    assert_eq!(configured.security().level(), SecurityLevel::Normal);
    assert_eq!(config("").unwrap().security().level(), SecurityLevel::Normal);
    assert_eq!(
        config("level = \"normal\"").unwrap().security().level(),
        SecurityLevel::Normal
    );
}

#[test]
fn reader_programs_have_their_default() {
    let expected = [
        "sh", "cat", "head", "tail", "grep", "rg", "ls", "wc", "cut", "sort", "uniq", "nl", "tr", "diff", "find",
        "sed", "od", "date", "git",
    ];
    for configured in [Config::from_toml_str(CONFIG).unwrap(), config("").unwrap()] {
        let programs = configured.security().reader_programs();
        assert_eq!(
            programs.iter().map(Program::as_path).collect::<Vec<_>>(),
            expected.map(Path::new)
        );
        for program in programs {
            assert_eq!(
                program.as_path().to_str().unwrap().parse::<Program>().unwrap(),
                *program
            );
        }
    }
}

#[test]
fn reader_programs_accept_names_absolute_paths_unicode_and_an_empty_list() {
    let configured = config(r#"reader_programs = ["git", "/opt/tools/żółw"]"#).unwrap();
    assert_eq!(
        configured
            .security()
            .reader_programs()
            .iter()
            .map(Program::as_path)
            .collect::<Vec<_>>(),
        [Path::new("git"), Path::new("/opt/tools/żółw")]
    );
    assert_eq!(
        config("reader_programs = []").unwrap().security().reader_programs(),
        &[]
    );
}

#[test]
fn security_level_and_reader_programs_refuse_invalid_values() {
    for table in [
        r#"level = "STRICT""#,
        r#"level = "other""#,
        r#"reader_programs = [""]"#,
        r#"reader_programs = ["./git"]"#,
        r#"reader_programs = ["bin/git"]"#,
    ] {
        assert!(matches!(config(table), Err(ConfigError::Parse(_))), "{table}");
    }
}

#[test]
fn configuration_before_security_levels_still_loads() {
    let configured = Config::from_toml_str(include_str!(
        "../../../tests/fixtures/config-before-security-level.toml"
    ))
    .unwrap();
    assert_eq!(configured.security().level(), SecurityLevel::Normal);
    assert_eq!(configured.security().check(), SecurityCheck::Paths);
    assert_eq!(configured.security().agents(), &["audit".parse::<AgentName>().unwrap()]);
    assert_eq!(configured.security().document(), Path::new("security/threats.md"));
}

#[test]
fn strict_with_an_agent_not_in_full_is_refused() {
    for (table, name) in [("agents.normal", "normal"), ("investigators.audit", "audit")] {
        for (word, mode) in [
            ("off", super::super::SandboxMode::Off),
            ("writes", super::super::SandboxMode::Writes),
        ] {
            let base = CONFIG.replace(&format!("[{table}]"), &format!("[{table}]\nsandbox = \"{word}\""));
            let text = format!("{base}\n[sandbox]\nmode = \"full\"\n[security]\nlevel = \"strict\"");
            let error = Config::from_toml_str(&text).unwrap_err();
            assert!(
                matches!(error, ConfigError::StrictRequiresFullSandbox { name: actual, mode: actual_mode }
                if actual.as_str() == name && actual_mode == mode)
            );
        }
    }
    for (table, name) in [("agents.normal", "normal"), ("investigators.audit", "audit")] {
        let other = if name == "normal" {
            "investigators.audit"
        } else {
            "agents.normal"
        };
        let base = CONFIG.replace(&format!("[{other}]"), &format!("[{other}]\nsandbox = \"full\""));
        for (word, mode) in [
            ("off", super::super::SandboxMode::Off),
            ("writes", super::super::SandboxMode::Writes),
        ] {
            let text = format!("{base}\n[sandbox]\nmode = \"{word}\"\n[security]\nlevel = \"strict\"");
            let error = Config::from_toml_str(&text).unwrap_err();
            assert!(
                matches!(error, ConfigError::StrictRequiresFullSandbox { name: actual, mode: actual_mode }
                if actual.as_str() == name && actual_mode == mode),
                "{table}"
            );
        }
    }
    let worker = CONFIG
        .replace("normal = [\"normal\"]", "normal = []")
        .replace("workers = []", "workers = [\"normal\"]");
    let error = Config::from_toml_str(&format!("{worker}\n[security]\nlevel = \"strict\"")).unwrap_err();
    assert!(
        matches!(error, ConfigError::StrictRequiresFullSandbox { name, mode: super::super::SandboxMode::Off }
        if name.as_str() == "normal")
    );
}

#[test]
fn strict_accepts_full_sandboxes_and_normal_accepts_every_sandbox_mode() {
    for level in ["normal", "strict"] {
        let configured = config(&format!("level = \"{level}\"\n[sandbox]\nmode = \"full\"")).unwrap();
        assert_eq!(
            configured.security().level(),
            if level == "normal" {
                SecurityLevel::Normal
            } else {
                SecurityLevel::Strict
            }
        );
    }
    for word in ["off", "writes", "full"] {
        let configured = config(&format!("level = \"normal\"\n[sandbox]\nmode = \"{word}\"")).unwrap();
        assert_eq!(configured.security().level(), SecurityLevel::Normal);
    }
    let overrides = CONFIG.replace("cli = ", "sandbox = \"full\"\ncli = ");
    let configured = Config::from_toml_str(&format!("{overrides}\n[security]\nlevel = \"strict\"")).unwrap();
    assert_eq!(configured.security().level(), SecurityLevel::Strict);
}

#[test]
fn the_commented_template_pins_security_level_and_reader_program_defaults() {
    let template = include_str!("../../../../../config/agents.example.toml");
    let example = template
        .lines()
        .skip_while(|line| *line != "# [security]")
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.strip_prefix("# "))
        .filter(|line| line.starts_with('[') || line.contains(" = ") || line.starts_with("    ") || *line == "]")
        .collect::<Vec<_>>()
        .join("\n");
    let value: toml::Value = toml::from_str(&example).unwrap();
    assert_eq!(value["security"]["level"].as_str(), Some("normal"));
    let reader_programs = value["security"]["reader_programs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|program| program.as_str().unwrap().parse::<Program>())
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let defaults = Security::default();
    let configured: Security = value["security"].clone().try_into().unwrap();
    assert_eq!(configured.level(), defaults.level());
    assert_eq!(reader_programs, defaults.reader_programs());
}

/// [`CONFIG`] with the security-only investigator `guard` and `extra` appended.
fn with_guard(extra: &str) -> Result<Config, ConfigError> {
    Config::from_toml_str(&format!(
        "{CONFIG}\n[investigators.guard]\ncli = \"codex\"\nsecurity_only = true\n{extra}\n"
    ))
}

#[test]
fn security_only_is_false_by_default_and_true_keeps_the_investigator_out_of_general_work() {
    let configured = with_guard("").unwrap();
    let audit: InvestigatorName = "audit".parse().unwrap();
    let guard: InvestigatorName = "guard".parse().unwrap();

    assert!(!configured.investigator(&audit).unwrap().security_only);
    assert!(configured.investigator(&guard).unwrap().security_only);
    assert_eq!(
        configured.investigators().len(),
        2,
        "it stays a configured investigator"
    );
    assert_eq!(configured.general_investigators().collect::<Vec<_>>(), [&audit]);
    assert!(matches!(
        Config::from_toml_str(&format!(
            "{CONFIG}\n[investigators.guard]\ncli = \"codex\"\nsecurity_only = \"yes\"\n"
        )),
        Err(ConfigError::Parse(_))
    ));
}

#[test]
fn a_security_only_investigator_in_replacement_agents_is_refused() {
    let error = with_guard("[replacement]\nagents = [\"audit\", \"guard\"]").unwrap_err();

    assert!(
        matches!(&error, ConfigError::ReplacementSecurityOnly { name } if name.as_str() == "guard"),
        "{error:?}"
    );
    with_guard("[replacement]\nagents = [\"audit\"]").unwrap();
}

#[test]
fn a_security_only_investigator_left_out_of_named_security_agents_is_refused() {
    let error = with_guard("[security]\nagents = [\"audit\"]").unwrap_err();

    assert!(
        matches!(&error, ConfigError::SecurityOnlyUnused { name } if name.as_str() == "guard"),
        "{error:?}"
    );
    with_guard("[security]\nagents = [\"guard\"]").unwrap();
    // An empty list means any investigator.
    with_guard("[security]\nagents = []").unwrap();
    with_guard("").unwrap();
}

#[test]
fn the_review_roster_does_not_count_a_security_only_investigator() {
    let error =
        with_guard("[investigators.second]\ncli = \"claude\"\n[review]\nmin_first_full_reviews = 3").unwrap_err();

    assert!(
        matches!(
            error,
            ConfigError::ReviewersUnavailable {
                required: 3,
                configured: 2
            }
        ),
        "{error:?}"
    );
}
