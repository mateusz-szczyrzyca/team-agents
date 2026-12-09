//! Unit tests for `[sandbox]` configuration keys, per-agent overrides, and extra-path validation.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::str::FromStr;

use crate::config::{AbsolutePath, Config, ConfigError, SandboxMode, SandboxPath, SandboxPathError, SandboxPathKey};
use crate::ids::AgentName;

fn base_agents() -> &'static str {
    r#"
[agents.claude-1]
cli = "claude"

[agents.codex-1]
cli = "codex"

[investigators.inv-1]
cli = "gemini"

[tiers]
normal = ["claude-1", "codex-1"]
"#
}

#[test]
fn absent_sandbox_section_uses_defaults() {
    let config = Config::from_toml_str(base_agents()).expect("valid config without [sandbox]");
    assert_eq!(config.sandbox().mode(), SandboxMode::Off);
    assert_eq!(config.sandbox().extra_writable(), []);
    assert_eq!(config.sandbox().extra_readable(), []);

    let claude = AgentName::from_str("claude-1").expect("agent name");
    let inv = AgentName::from_str("inv-1").expect("investigator name");
    assert_eq!(config.sandbox_mode_of(&claude), SandboxMode::Off);
    assert_eq!(config.sandbox_mode_of(&inv), SandboxMode::Off);
}

#[test]
fn sandbox_modes_read_all_valid_values() {
    for (raw, expected) in [
        ("off", SandboxMode::Off),
        ("writes", SandboxMode::Writes),
        ("full", SandboxMode::Full),
    ] {
        let toml = format!("{}\n[sandbox]\nmode = \"{raw}\"\n", base_agents());
        let config = Config::from_toml_str(&toml).expect("valid mode");
        assert_eq!(config.sandbox().mode(), expected, "mode {raw}");
    }
}

#[test]
fn unknown_global_sandbox_mode_is_refused_naming_the_key() {
    let toml = format!("{}\n[sandbox]\nmode = \"strict\"\n", base_agents());
    let err = Config::from_toml_str(&toml).expect_err("unknown mode must be refused");
    match &err {
        ConfigError::Parse(parse_err) => {
            let msg = parse_err.to_string();
            assert!(
                msg.contains("sandbox.mode") || msg.contains("mode"),
                "expected key name in error, got: {msg}"
            );
            assert!(msg.contains("strict"), "expected bad value in error, got: {msg}");
        }
        other => panic!("expected ConfigError::Parse, got: {other:?}"),
    }
}

#[test]
fn unknown_agent_and_investigator_sandbox_modes_are_refused_naming_the_key() {
    let bad_agent = r#"
[agents.claude-1]
cli = "claude"
sandbox = "partial"

[tiers]
normal = ["claude-1"]
"#;
    let err = Config::from_toml_str(bad_agent).expect_err("unknown agent sandbox mode must fail");
    match &err {
        ConfigError::Parse(parse_err) => {
            let msg = parse_err.to_string();
            assert!(msg.contains("sandbox"), "expected key name in error, got: {msg}");
            assert!(msg.contains("partial"), "expected bad value in error, got: {msg}");
        }
        other => panic!("expected ConfigError::Parse, got: {other:?}"),
    }

    let bad_inv = r#"
[agents.claude-1]
cli = "claude"

[investigators.inv-1]
cli = "gemini"
sandbox = "none"

[tiers]
normal = ["claude-1"]
"#;
    let err = Config::from_toml_str(bad_inv).expect_err("unknown investigator sandbox mode must fail");
    match &err {
        ConfigError::Parse(parse_err) => {
            let msg = parse_err.to_string();
            assert!(msg.contains("sandbox"), "expected key name in error, got: {msg}");
            assert!(msg.contains("none"), "expected bad value in error, got: {msg}");
        }
        other => panic!("expected ConfigError::Parse, got: {other:?}"),
    }
}

#[test]
fn per_agent_and_investigator_sandbox_wins_over_global_mode() {
    let toml = r#"
[sandbox]
mode = "writes"

[agents.claude-1]
cli = "claude"
sandbox = "full"

[agents.codex-1]
cli = "codex"

[agents.off-1]
cli = "opencode"
sandbox = "off"

[investigators.inv-1]
cli = "gemini"
sandbox = "full"

[investigators.inv-2]
cli = "claude"

[tiers]
normal = ["claude-1", "codex-1", "off-1"]
"#;
    let config = Config::from_toml_str(toml).expect("valid config");
    assert_eq!(
        config.sandbox_mode_of(&AgentName::from_str("claude-1").unwrap()),
        SandboxMode::Full
    );
    assert_eq!(
        config.sandbox_mode_of(&AgentName::from_str("codex-1").unwrap()),
        SandboxMode::Writes
    );
    assert_eq!(
        config.sandbox_mode_of(&AgentName::from_str("off-1").unwrap()),
        SandboxMode::Off
    );
    assert_eq!(
        config.sandbox_mode_of(&AgentName::from_str("inv-1").unwrap()),
        SandboxMode::Full
    );
    assert_eq!(
        config.sandbox_mode_of(&AgentName::from_str("inv-2").unwrap()),
        SandboxMode::Writes
    );
    // An unknown name falls back to the global `[sandbox] mode`.
    assert_eq!(
        config.sandbox_mode_of(&AgentName::from_str("unknown-agent").unwrap()),
        SandboxMode::Writes
    );
}

#[test]
fn extra_paths_accept_absolute_and_tilde_and_refuse_relative_or_invalid() {
    let toml = format!(
        "{}\n[sandbox]\nmode = \"full\"\nextra_writable = [\"/opt/work\", \"~/scratch\"]\nextra_readable = [\"/srv/docs\", \"~/shared\", \"~\"]\n",
        base_agents()
    );
    let config = Config::from_toml_str(&toml).expect("valid extra paths");
    let writable: Vec<&str> = config
        .sandbox()
        .extra_writable()
        .iter()
        .map(SandboxPath::as_str)
        .collect();
    let readable: Vec<&str> = config
        .sandbox()
        .extra_readable()
        .iter()
        .map(SandboxPath::as_str)
        .collect();
    assert_eq!(writable, vec!["/opt/work", "~/scratch"]);
    assert_eq!(readable, vec!["/srv/docs", "~/shared", "~"]);

    for bad in ["relative/path", "./local", "../parent", "~other/dir", "", "/bad\0path"] {
        assert!(
            SandboxPath::from_str(bad).is_err(),
            "expected SandboxPath to refuse {bad:?}"
        );
    }
}

#[test]
fn sandbox_path_resolves_tilde_against_home_and_keeps_absolute() {
    let home = AbsolutePath::from_str("/home/dev").expect("home");

    let abs = SandboxPath::from_str("/opt/shared").expect("abs");
    assert_eq!(
        abs.resolve(&home).expect("resolve abs").as_path(),
        PathBuf::from("/opt/shared")
    );

    let tilde_sub = SandboxPath::from_str("~/tools/bin").expect("tilde sub");
    assert_eq!(
        tilde_sub.resolve(&home).expect("resolve tilde sub").as_path(),
        PathBuf::from("/home/dev/tools/bin")
    );

    let tilde_only = SandboxPath::from_str("~").expect("tilde only");
    assert_eq!(
        tilde_only.resolve(&home).expect("resolve tilde").as_path(),
        PathBuf::from("/home/dev")
    );
}

#[test]
fn check_sandbox_paths_passes_when_all_exist_and_refuses_missing_naming_path() {
    let toml = format!(
        "{}\n[sandbox]\nextra_writable = [\"/opt/write\", \"~/w\"]\nextra_readable = [\"/opt/read\", \"~/r\"]\n",
        base_agents()
    );
    let config = Config::from_toml_str(&toml).expect("valid config");
    let home = AbsolutePath::from_str("/home/dev").expect("home");

    let all: BTreeSet<PathBuf> = ["/opt/write", "/home/dev/w", "/opt/read", "/home/dev/r"]
        .into_iter()
        .map(PathBuf::from)
        .collect();
    assert_eq!(config.check_sandbox_paths(&home, |p| all.contains(p)), Ok(()));

    // Missing tilde extra_writable path.
    let mut without_w = all.clone();
    without_w.remove(&PathBuf::from("/home/dev/w"));
    let err = config
        .check_sandbox_paths(&home, |p| without_w.contains(p))
        .expect_err("missing writable path must fail");
    assert_eq!(
        err,
        SandboxPathError::Missing {
            key: SandboxPathKey::ExtraWritable,
            path: PathBuf::from("/home/dev/w"),
            configured: SandboxPath::from_str("~/w").unwrap(),
        }
    );
    assert!(err.to_string().contains("/home/dev/w"));

    // Missing absolute extra_readable path.
    let mut without_r = all;
    without_r.remove(&PathBuf::from("/opt/read"));
    let err = config
        .check_sandbox_paths(&home, |p| without_r.contains(p))
        .expect_err("missing readable path must fail");
    assert_eq!(
        err,
        SandboxPathError::Missing {
            key: SandboxPathKey::ExtraReadable,
            path: PathBuf::from("/opt/read"),
            configured: SandboxPath::from_str("/opt/read").unwrap(),
        }
    );
    assert!(err.to_string().contains("/opt/read"));
}

#[test]
fn check_sandbox_paths_refuses_tilde_expansion_exceeding_max_path_len() {
    let suffix = "a".repeat(4090);
    let raw = format!("~/{suffix}");
    let toml = format!("{}\n[sandbox]\nextra_writable = [{raw:?}]\n", base_agents());
    let config = Config::from_toml_str(&toml).expect("raw path is within 4096 bytes");
    let home = AbsolutePath::from_str("/home/developer").expect("home");

    let err = config
        .check_sandbox_paths(&home, |_| true)
        .expect_err("expanded path exceeds MAX_PATH_LEN");
    assert!(
        matches!(
            &err,
            SandboxPathError::Resolve {
                key: SandboxPathKey::ExtraWritable,
                configured,
                ..
            } if configured.as_str() == raw
        ),
        "expected SandboxPathError::Resolve, got {err:?}"
    );
}
