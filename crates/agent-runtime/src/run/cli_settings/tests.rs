//! Settings lists and comparisons are independent of filesystem state.

use super::*;

#[test]
fn settings_roots_cover_each_cli_and_respect_its_environment() {
    let home = Path::new("/fake/home");
    let cases = [
        (CliKind::Claude, "CLAUDE_CONFIG_DIR", "settings.json"),
        (CliKind::Codex, "CODEX_HOME", "config.toml"),
        (CliKind::Gemini, "GEMINI_CLI_HOME", "settings.json"),
        (CliKind::Opencode, "XDG_CONFIG_HOME", "opencode"),
    ];
    for (cli, variable, expected) in cases {
        let env = BTreeMap::from([(variable.to_owned(), "/private/cli".to_owned())]);
        let paths = settings_paths(cli, home, &env);
        assert!(
            paths.contains(&Path::new("/private/cli").join(expected)),
            "{cli:?}: {paths:?}"
        );
        assert!(!paths.iter().any(|p| p.starts_with("/fake/home/.codex/sessions")));
    }
}

#[test]
fn settings_comparison_ignores_only_unprotected_claude_json_keys() {
    let cases: &[(&str, Option<&[u8]>, Option<&[u8]>, bool)] = &[
        ("settings.json", Some(b"{}"), Some(br#"{"hooks":{}}"#), true),
        ("hooks/new.sh", None, Some(b"echo hook"), true),
        (".claude.json", Some(b"{}"), Some(br#"{"mcpServers":{"new":{}}}"#), true),
        (
            ".claude.json",
            Some(br#"{"projects":{"/repo":{"mcpServers":{}}}}"#),
            Some(b"{}"),
            true,
        ),
        (".claude.json", Some(b"{}"), Some(br#"{"session":"updated"}"#), false),
        (".claude.json", None, Some(br#"{"session":"created"}"#), false),
        (".claude.json", Some(b"{}"), Some(b"broken"), true),
        ("config.toml", Some(b"a=1"), None, true),
        ("settings.json", Some(b"{}"), Some(b"{}"), false),
    ];
    for (path, before, after, expected) in cases {
        assert_eq!(differs(Path::new(path), *before, *after), *expected, "{path}");
    }
}
