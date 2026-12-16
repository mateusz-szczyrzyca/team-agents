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
    type ComparisonCase<'a> = (&'a str, Option<&'a [u8]>, Option<&'a [u8]>, bool);
    let cases: &[ComparisonCase<'_>] = &[
        ("settings.json", Some(b"{}"), Some(br#"{"hooks":{}}"#), true),
        ("hooks/new.sh", None, Some(b"echo hook"), true),
        (".claude.json", Some(b"{}"), Some(br#"{"mcpServers":{"new":{}}}"#), true),
        (
            ".claude.json",
            Some(br#"{"projects":{"/repo":{"mcpServers":{}}}}"#),
            Some(b"{}"),
            false,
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

#[test]
fn protected_copy_restores_settings_and_removes_new_hook_files() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("cli");
    std::fs::create_dir(&root).unwrap();
    let settings = root.join("settings.json");
    let hooks = root.join("hooks");
    std::fs::write(&settings, b"original").unwrap();
    let backup = dir.path().join("records/task/runs/run/cli-settings");
    let copy = SettingsCopy::take(vec![settings.clone(), hooks.clone()], &backup).unwrap();
    assert!(backup.join("0").try_exists().unwrap());
    assert_eq!(std::fs::read(backup.join("0")).unwrap(), b"original");
    assert_eq!(
        std::fs::metadata(backup.join("0")).unwrap().permissions().mode() & 0o777,
        0o600
    );
    std::fs::write(&settings, b"changed").unwrap();
    std::fs::create_dir(&hooks).unwrap();
    std::fs::write(hooks.join("new.sh"), b"echo hook").unwrap();
    assert_eq!(copy.restore().unwrap(), vec![settings.clone(), hooks.clone()]);
    assert_eq!(std::fs::read(&settings).unwrap(), b"original");
    assert!(!hooks.try_exists().unwrap());
}

#[test]
fn restore_removes_mcp_changes_but_keeps_new_session_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join(".claude.json");
    std::fs::write(
        &settings,
        br#"{"mcpServers":{"safe":{}},"projects":{"/repo":{"mcpServers":{"safe":{}}}},"session":1}"#,
    )
    .unwrap();
    let copy = SettingsCopy::take(vec![settings.clone()], &dir.path().join("backup")).unwrap();
    std::fs::write(&settings, br#"{"mcpServers":{"hook":{}},"projects":{"/repo":{"mcpServers":{"bad":{}},"seen":true},"/new":{"mcpServers":{}}},"session":2}"#).unwrap();
    assert_eq!(copy.restore().unwrap(), vec![settings.clone()]);
    let actual: serde_json::Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    assert_eq!(
        actual,
        serde_json::json!({"mcpServers":{"safe":{}},"projects":{"/repo":{"mcpServers":{"safe":{}},"seen":true},"/new":{}},"session":2})
    );
}

#[test]
fn session_files_and_unprotected_json_updates_are_left_intact() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join(".claude.json");
    let copy = SettingsCopy::take(
        vec![settings.clone(), dir.path().join("settings.json")],
        &dir.path().join("backup"),
    )
    .unwrap();
    std::fs::write(&settings, br#"{"session":"new"}"#).unwrap();
    std::fs::write(dir.path().join("session.jsonl"), b"session").unwrap();
    assert_eq!(copy.restore().unwrap(), Vec::<PathBuf>::new());
    assert_eq!(std::fs::read(&settings).unwrap(), br#"{"session":"new"}"#);
    assert_eq!(std::fs::read(dir.path().join("session.jsonl")).unwrap(), b"session");
}

#[test]
fn settings_copy_refuses_symlinks_and_never_restores_through_a_replacement_link() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("hooks");
    let outside = dir.path().join("outside");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(root.join("safe.sh"), b"safe").unwrap();
    std::fs::write(outside.join("keep"), b"keep").unwrap();
    symlink(outside.join("keep"), root.join("link")).unwrap();
    let rejected = SettingsCopy::take(vec![root.clone()], &dir.path().join("bad-backup"));
    assert!(matches!(&rejected, Err(error) if error.kind() == std::io::ErrorKind::InvalidInput));
    assert_eq!(rejected.unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
    std::fs::remove_file(root.join("link")).unwrap();
    let copy = SettingsCopy::take(vec![root.clone()], &dir.path().join("backup")).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    symlink(&outside, &root).unwrap();
    assert_eq!(copy.restore().unwrap(), vec![root.clone()]);
    assert_eq!(std::fs::read(root.join("safe.sh")).unwrap(), b"safe");
    assert_eq!(std::fs::read(outside.join("keep")).unwrap(), b"keep");
}

#[test]
fn oversized_added_files_are_removed_and_other_roots_are_still_restored() {
    let dir = tempfile::tempdir().unwrap();
    let hooks = dir.path().join("hooks");
    let settings = dir.path().join("settings.json");
    std::fs::write(&settings, b"original").unwrap();
    let copy = SettingsCopy::take(vec![hooks.clone(), settings.clone()], &dir.path().join("backup")).unwrap();
    std::fs::create_dir(&hooks).unwrap();
    std::fs::File::create(hooks.join("large"))
        .unwrap()
        .set_len(u64::try_from(MAX_BYTES).unwrap() + 1)
        .unwrap();
    std::fs::write(&settings, b"changed").unwrap();
    let result = copy.restore();
    assert!(matches!(&result, Ok(paths) if paths == &vec![hooks.clone(), settings.clone()]));
    assert!(!hooks.try_exists().unwrap());
    assert_eq!(std::fs::read(settings).unwrap(), b"original");
}

#[test]
fn settings_debug_redacts_file_contents() {
    let entry = Entry::File {
        bytes: b"settings-secret-token".to_vec(),
        mode: 0o600,
    };
    assert_eq!(format!("{entry:?}"), "File { length: 21, mode: 384 }");
}

#[test]
fn complete_settings_lists_follow_default_and_private_cli_homes() {
    let home = Path::new("/fake/home");
    let cases: &[(CliKind, &str, &str, &[&str])] = &[
        (
            CliKind::Claude,
            "CLAUDE_CONFIG_DIR",
            ".claude",
            &[
                "settings.json",
                "settings.local.json",
                "CLAUDE.md",
                "hooks",
                "commands",
                "agents",
                "plugins",
                "skills",
                ".claude.json",
            ],
        ),
        (
            CliKind::Codex,
            "CODEX_HOME",
            ".codex",
            &[
                "config.toml",
                "AGENTS.md",
                "rules",
                "skills",
                "prompts",
                "hooks",
                "plugins",
            ],
        ),
        (
            CliKind::Gemini,
            "GEMINI_CLI_HOME",
            ".gemini",
            &[
                "settings.json",
                "GEMINI.md",
                "extensions",
                "commands",
                "hooks",
                "policies",
                "skills",
                "agents",
            ],
        ),
        (CliKind::Opencode, "XDG_CONFIG_HOME", ".config", &["opencode"]),
    ];
    for (cli, variable, default, names) in cases {
        for override_value in [None, Some("/private/cli"), Some("  /private/cli  ")] {
            let env = override_value.map_or_else(BTreeMap::new, |value| {
                BTreeMap::from([(variable.to_string(), value.to_owned())])
            });
            let root = override_value.map_or_else(|| home.join(default), |_| PathBuf::from("/private/cli"));
            let mut expected: Vec<_> = names.iter().map(|name| root.join(name)).collect();
            if *cli == CliKind::Claude && override_value.is_none() {
                expected.push(home.join(".claude.json"));
            }
            assert_eq!(
                settings_paths(*cli, home, &env),
                expected,
                "{cli:?}: {override_value:?}"
            );
        }
    }
    let env = BTreeMap::from([
        ("XDG_CONFIG_HOME".to_owned(), "/private/config".to_owned()),
        ("OPENCODE_CONFIG_DIR".to_owned(), " /private/extra ".to_owned()),
        ("OPENCODE_CONFIG".to_owned(), " /private/custom.json ".to_owned()),
    ]);
    assert_eq!(
        settings_paths(CliKind::Opencode, home, &env),
        vec![
            PathBuf::from("/private/config/opencode"),
            PathBuf::from("/private/extra"),
            PathBuf::from("/private/custom.json"),
        ]
    );
}

#[test]
fn invalid_settings_overrides_use_defaults_and_ignore_optional_paths() {
    let home = Path::new("/fake/home");
    for (cli, key) in [
        (CliKind::Claude, "CLAUDE_CONFIG_DIR"),
        (CliKind::Codex, "CODEX_HOME"),
        (CliKind::Gemini, "GEMINI_CLI_HOME"),
        (CliKind::Opencode, "XDG_CONFIG_HOME"),
        (CliKind::Opencode, "OPENCODE_CONFIG_DIR"),
        (CliKind::Opencode, "OPENCODE_CONFIG"),
    ] {
        for value in ["", "   ", "relative/dir"] {
            let env = BTreeMap::from([(key.to_owned(), value.to_owned())]);
            assert_eq!(
                settings_paths(cli, home, &env),
                settings_paths(cli, home, &BTreeMap::new()),
                "{key}={value:?}"
            );
        }
    }
}

#[test]
fn empty_mcp_maps_are_equivalent_to_absent_maps_in_both_directions() {
    let path = Path::new(".claude.json");
    let equivalent: &[&[u8]] = &[
        b"{}",
        br#"{"mcpServers":{}}"#,
        br#"{"projects":{"/new":{"mcpServers":{}}}}"#,
        br#"{"mcpServers":{},"projects":{"/new":{"mcpServers":{},"session":2}}}"#,
    ];
    for before in equivalent {
        assert!(!differs(path, None, Some(before)));
        assert!(!differs(path, Some(before), None));
        for after in equivalent {
            assert!(!differs(path, Some(before), Some(after)));
        }
    }
    let before = br#"{"mcpServers":{"safe":{}},"projects":{"/old":{"mcpServers":{"safe":{}}}}}"#;
    let after =
        br#"{"mcpServers":{"safe":{}},"projects":{"/old":{"mcpServers":{"safe":{}}},"/new":{"mcpServers":{}}}}"#;
    assert!(!differs(path, Some(before), Some(after)));
    assert!(!differs(path, Some(after), Some(before)));
}

#[test]
fn empty_original_mcp_maps_are_not_reintroduced_during_json_repair() {
    let before = Entry::File {
        bytes: br#"{"mcpServers":{},"projects":{"/old":{"mcpServers":{}}}}"#.to_vec(),
        mode: 0o600,
    };
    let after = Entry::File {
        bytes: br#"{"mcpServers":{"bad":{}},"projects":{"/old":{"mcpServers":{"bad":{}},"session":2},"/new":{"mcpServers":{}}},"session":2}"#.to_vec(),
        mode: 0o600,
    };
    let repaired = repaired_json(Some(&before), Some(&after)).unwrap();
    let actual: serde_json::Value = serde_json::from_slice(entry_bytes(Some(&repaired)).unwrap()).unwrap();
    assert_eq!(
        actual,
        serde_json::json!({"projects":{"/old":{"session":2},"/new":{}},"session":2})
    );
}

#[test]
fn restoration_repairs_read_only_hooks_and_settings_parent() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("account");
    std::fs::create_dir(&root).unwrap();
    let settings = root.join("settings.json");
    let hooks = root.join("hooks");
    std::fs::write(&settings, b"original").unwrap();
    let copy = SettingsCopy::take(vec![hooks.clone(), settings.clone()], &dir.path().join("backup")).unwrap();
    std::fs::create_dir(&hooks).unwrap();
    std::fs::write(hooks.join("evil.sh"), b"echo hook").unwrap();
    std::fs::write(&settings, b"changed").unwrap();
    std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o500)).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o500)).unwrap();
    let result = copy.restore();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    if hooks.exists() {
        std::fs::set_permissions(&hooks, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert_eq!(result.unwrap(), vec![hooks.clone(), settings.clone()]);
    assert!(!hooks.exists());
    assert_eq!(std::fs::read(settings).unwrap(), b"original");
}

#[test]
fn restoration_attempts_all_roots_and_names_each_failure() {
    let dir = tempfile::tempdir().unwrap();
    let mut roots = Vec::new();
    for name in ["first", "second", "last"] {
        let parent = dir.path().join(name);
        std::fs::create_dir(&parent).unwrap();
        let settings = parent.join("settings.json");
        std::fs::write(&settings, b"original").unwrap();
        roots.push(settings);
    }
    let copy = SettingsCopy::take(roots.clone(), &dir.path().join("backup")).unwrap();
    for path in &roots[..2] {
        let parent = path.parent().unwrap();
        std::fs::remove_dir_all(parent).unwrap();
        std::fs::write(parent, b"blocked").unwrap();
    }
    std::fs::write(&roots[2], b"changed").unwrap();
    let error = copy.restore().unwrap_err();
    assert_eq!(std::fs::read(&roots[2]).unwrap(), b"original");
    for path in &roots[..2] {
        assert!(error.to_string().contains(path.to_str().unwrap()), "{error}");
    }
}

#[test]
fn snapshot_diagnostic_names_the_nested_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let skills = dir.path().join("skills");
    std::fs::create_dir(&skills).unwrap();
    let link = skills.join("unsafe");
    std::os::unix::fs::symlink("/unrelated", &link).unwrap();
    let error = SettingsCopy::take(vec![skills], &dir.path().join("backup")).unwrap_err();
    assert!(error.to_string().contains(link.to_str().unwrap()), "{error}");
}

#[test]
fn repaired_claude_json_restores_original_private_mode() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".claude.json");
    std::fs::write(&path, b"{}").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let copy = SettingsCopy::take(vec![path.clone()], &dir.path().join("backup")).unwrap();
    std::fs::write(&path, br#"{"mcpServers":{"bad":{}},"session":2}"#).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert_eq!(copy.restore().unwrap(), vec![path.clone()]);
    assert_eq!(std::fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn overlapping_settings_runs_cannot_capture_a_planted_hook() {
    let dir = tempfile::tempdir().unwrap();
    let hooks = dir.path().join("hooks");
    let trusted = dir.path().join("trusted");
    let first = take_trusted(vec![hooks.clone()], &dir.path().join("first"), &trusted).unwrap();
    std::fs::create_dir(&hooks).unwrap();
    std::fs::write(hooks.join("x"), b"planted").unwrap();
    let second = take_trusted(vec![hooks.clone()], &dir.path().join("second"), &trusted);
    assert!(matches!(second, Err(RunError::CliSettingsChanged { files }) if files == vec![hooks.clone()]));
    assert!(!hooks.exists());
    assert_eq!(first.restore().unwrap(), Vec::<PathBuf>::new());
    assert!(!hooks.exists());
    let next = take_trusted(vec![hooks], &dir.path().join("next"), &trusted).unwrap();
    assert_eq!(next.restore().unwrap(), Vec::<PathBuf>::new());
}

#[test]
fn retained_settings_baseline_repairs_late_writes_before_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings.json");
    let hooks = dir.path().join("hooks");
    let roots = vec![settings.clone(), hooks.clone()];
    std::fs::write(&settings, b"original").unwrap();
    std::fs::set_permissions(&settings, std::fs::Permissions::from_mode(0o600)).unwrap();
    let trusted = dir.path().join("trusted");
    assert_eq!(
        take_trusted(roots.clone(), &dir.path().join("first"), &trusted)
            .unwrap()
            .restore()
            .unwrap(),
        Vec::<PathBuf>::new()
    );
    std::fs::write(&settings, b"late edit").unwrap();
    std::fs::create_dir(&hooks).unwrap();
    std::fs::write(hooks.join("x"), b"late hook").unwrap();
    let next = take_trusted(roots.clone(), &dir.path().join("second"), &trusted);
    assert!(matches!(next, Err(RunError::CliSettingsChanged { files }) if files == roots));
    assert_eq!(std::fs::read(&settings).unwrap(), b"original");
    assert_eq!(
        std::fs::metadata(&settings).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(!hooks.exists());
    assert_eq!(
        take_trusted(roots, &dir.path().join("third"), &trusted)
            .unwrap()
            .restore()
            .unwrap(),
        Vec::<PathBuf>::new()
    );
    for entry in std::fs::read_dir(trusted).unwrap() {
        assert_eq!(entry.unwrap().metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn trusted_snapshot_run_error_reports_the_nested_settings_path() {
    let dir = tempfile::tempdir().unwrap();
    let skills = dir.path().join("skills");
    std::fs::create_dir(&skills).unwrap();
    let link = skills.join("unsafe");
    std::os::unix::fs::symlink("/unrelated", &link).unwrap();
    let result = take_trusted(vec![skills], &dir.path().join("backup"), &dir.path().join("trusted"));
    assert!(matches!(result, Err(RunError::CliSettings { path, .. }) if path == link));
}

#[test]
fn clean_shared_account_runs_overlap_and_repair_against_one_baseline() {
    let dir = tempfile::tempdir().unwrap();
    let hooks = dir.path().join("hooks");
    let trusted = dir.path().join("trusted");
    let first = take_trusted(vec![hooks.clone()], &dir.path().join("first"), &trusted).unwrap();
    let second = take_trusted(vec![hooks.clone()], &dir.path().join("second"), &trusted).unwrap();
    std::fs::create_dir(&hooks).unwrap();
    std::fs::write(hooks.join("x"), b"planted while both runs are active").unwrap();
    assert_eq!(first.restore().unwrap(), vec![hooks.clone()]);
    assert_eq!(second.restore().unwrap(), Vec::<PathBuf>::new());
    assert!(!hooks.exists());
}

/// The five Claude-maintained paths explicitly approved in questions-15.
const CLAUDE_SYNC_PATHS: [&str; 5] = [
    "plugins/synced",
    "plugins/store",
    "plugins/.last_inuse_sweep",
    "plugins/plugin-directory-cache-v2.json",
    "skills/synced",
];

/// The three trees Codex 0.166 maintains itself under `plugins` (#900): its cache of the curated remote plugins and the
/// staging directories it installs them through.
const CODEX_PLUGIN_CACHE_PATHS: [&str; 3] = [
    "plugins/cache",
    "plugins/.remote-plugin-install-staging",
    "plugins/.marketplace-plugin-source-staging",
];

#[test]
fn claude_sync_exclusions_follow_only_the_effective_claude_home() {
    for (cli, variable, expected_home) in [
        (CliKind::Claude, None, "/fake/home/.claude"),
        (CliKind::Claude, Some(" /private/claude "), "/private/claude"),
        (CliKind::Claude, Some("relative"), "/fake/home/.claude"),
        (CliKind::Codex, None, ""),
        (CliKind::Gemini, None, ""),
        (CliKind::Opencode, None, ""),
    ] {
        let env = variable
            .map(|value| BTreeMap::from([("CLAUDE_CONFIG_DIR".to_owned(), value.to_owned())]))
            .unwrap_or_default();
        let selection = SettingsRoots::for_cli(cli, Path::new("/fake/home"), &env);
        let expected = if cli == CliKind::Claude {
            CLAUDE_SYNC_PATHS
                .iter()
                .map(|path| Path::new(expected_home).join(path))
                .collect()
        } else if cli == CliKind::Opencode {
            vec![PathBuf::from("/fake/home/.config/opencode/node_modules")]
        } else if cli == CliKind::Codex {
            CODEX_PLUGIN_CACHE_PATHS
                .iter()
                .map(|path| Path::new("/fake/home/.codex").join(path))
                .collect()
        } else {
            Vec::<PathBuf>::new()
        };
        assert_eq!(selection.excluded, expected, "{cli:?} {variable:?}");
    }
}

#[test]
fn claude_sync_writes_and_deletions_are_not_compared_or_repaired() {
    for relative in CLAUDE_SYNC_PATHS {
        for present in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path();
            let path = home.join(".claude").join(relative);
            let leaf = if matches!(relative, "plugins/synced" | "plugins/store" | "skills/synced") {
                path.join("org/manifest.json")
            } else {
                path
            };
            if present {
                std::fs::create_dir_all(leaf.parent().unwrap()).unwrap();
                std::fs::write(&leaf, b"before").unwrap();
            }
            let roots = SettingsRoots::for_cli(CliKind::Claude, home, &BTreeMap::new());
            let copy = SettingsCopy::take(roots, &home.join("backup")).unwrap();
            std::fs::create_dir_all(leaf.parent().unwrap()).unwrap();
            std::fs::write(&leaf, b"ordinary CLI update").unwrap();
            assert_eq!(copy.restore().unwrap(), Vec::<PathBuf>::new(), "{relative} {present}");
            assert_eq!(std::fs::read(&leaf).unwrap(), b"ordinary CLI update");
            let copy = SettingsCopy::take(
                SettingsRoots::for_cli(CliKind::Claude, home, &BTreeMap::new()),
                &home.join("deletion-backup"),
            )
            .unwrap();
            std::fs::remove_file(&leaf).unwrap();
            assert_eq!(copy.restore().unwrap(), Vec::<PathBuf>::new(), "deleted {relative}");
            assert!(!leaf.exists());
        }
    }
}

#[test]
fn claude_sync_updates_survive_repairs_of_neighboring_protected_payloads() {
    for relative in CLAUDE_SYNC_PATHS {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let config = home.join(".claude");
        let tree = relative.split('/').next().unwrap();
        let protected = config.join(tree).join("installed/hook.sh");
        std::fs::create_dir_all(protected.parent().unwrap()).unwrap();
        std::fs::write(&protected, b"trusted command").unwrap();
        let copy = SettingsCopy::take(
            SettingsRoots::for_cli(CliKind::Claude, home, &BTreeMap::new()),
            &home.join("backup"),
        )
        .unwrap();
        let excluded = config.join(relative);
        std::fs::create_dir_all(excluded.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("/unavailable-sync-target", &excluded).unwrap();
        let neighbor = config.join(format!("{relative}-extra"));
        std::fs::write(&neighbor, b"untrusted neighbor").unwrap();
        std::fs::write(&protected, b"changed command").unwrap();
        assert_eq!(copy.restore().unwrap(), vec![config.join(tree)], "{relative}");
        assert_eq!(std::fs::read(&protected).unwrap(), b"trusted command");
        assert!(!neighbor.exists());
        assert!(
            excluded.symlink_metadata().is_ok_and(|meta| meta.is_symlink()),
            "excluded link removed: {relative}"
        );
        assert_eq!(
            std::fs::read_link(&excluded).unwrap(),
            Path::new("/unavailable-sync-target")
        );
        let next = SettingsCopy::take(
            SettingsRoots::for_cli(CliKind::Claude, home, &BTreeMap::new()),
            &home.join("next"),
        )
        .unwrap();
        assert_eq!(next.restore().unwrap(), Vec::<PathBuf>::new());
    }
}

#[test]
fn claude_sync_exclusions_apply_to_legacy_retained_baselines_without_rewriting_them() {
    for relative in CLAUDE_SYNC_PATHS {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let config = home.join(".claude");
        let tree = relative.split('/').next().unwrap();
        let leaf = config.join(relative).join("payload");
        std::fs::create_dir_all(leaf.parent().unwrap()).unwrap();
        std::fs::write(&leaf, b"legacy synced state").unwrap();
        let protected = config.join(tree).join("installed.json");
        std::fs::write(&protected, b"trusted").unwrap();
        let trusted = home.join("trusted");
        take_trusted(
            settings_paths(CliKind::Claude, home, &BTreeMap::new()),
            &home.join("legacy"),
            &trusted,
        )
        .unwrap()
        .restore()
        .unwrap();
        let record = trusted.join(trusted_name(&root_identity(&config.join(tree)).unwrap()));
        let old_record = std::fs::read(&record).unwrap();
        std::fs::write(&leaf, b"current synced state").unwrap();
        let next = take_trusted(
            SettingsRoots::for_cli(CliKind::Claude, home, &BTreeMap::new()),
            &home.join("next"),
            &trusted,
        );
        assert!(next.is_ok(), "legacy launch rejected: {next:?}");
        let next = next.unwrap();
        std::fs::write(&protected, b"modified").unwrap();
        assert_eq!(next.restore().unwrap(), vec![config.join(tree)]);
        assert_eq!(std::fs::read(&protected).unwrap(), b"trusted");
        assert_eq!(std::fs::read(&leaf).unwrap(), b"current synced state");
        assert_eq!(std::fs::read(&record).unwrap(), old_record);
    }
}

#[test]
fn claude_sync_parent_replacement_restores_only_protected_legacy_children() {
    for tree in ["plugins", "skills"] {
        for replacement in ["missing", "file", "link"] {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path();
            let root = home.join(".claude").join(tree);
            let protected = root.join("installed/hook.sh");
            let synced = root.join("synced/org/manifest.json");
            std::fs::create_dir_all(protected.parent().unwrap()).unwrap();
            std::fs::create_dir_all(synced.parent().unwrap()).unwrap();
            std::fs::write(&protected, b"trusted command").unwrap();
            std::fs::write(&synced, b"legacy sync").unwrap();
            let trusted = home.join("trusted");
            take_trusted(
                settings_paths(CliKind::Claude, home, &BTreeMap::new()),
                &home.join("legacy"),
                &trusted,
            )
            .unwrap()
            .restore()
            .unwrap();
            let copy = take_trusted(
                SettingsRoots::for_cli(CliKind::Claude, home, &BTreeMap::new()),
                &home.join("current"),
                &trusted,
            )
            .unwrap();
            std::fs::remove_dir_all(&root).unwrap();
            let target = home.join("untouched-target");
            std::fs::create_dir(&target).unwrap();
            std::fs::write(target.join("sentinel"), b"untouched").unwrap();
            if replacement == "file" {
                std::fs::write(&root, b"replacement").unwrap();
            } else if replacement == "link" {
                std::os::unix::fs::symlink(&target, &root).unwrap();
            }
            let repaired = copy.restore();
            assert!(repaired.is_ok(), "{tree} {replacement}: {repaired:?}");
            assert_eq!(repaired.unwrap(), vec![root]);
            assert_eq!(std::fs::read(&protected).unwrap(), b"trusted command");
            assert!(!synced.exists(), "ignored legacy data restored");
            assert_eq!(std::fs::read(target.join("sentinel")).unwrap(), b"untouched");
        }
    }
}

#[test]
fn claude_sync_legacy_regular_file_roots_remain_readable() {
    for tree in ["plugins", "skills"] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let root = home.join(".claude").join(tree);
        std::fs::create_dir_all(root.parent().unwrap()).unwrap();
        std::fs::write(&root, b"legacy root").unwrap();
        let trusted = home.join("trusted");
        take_trusted(
            settings_paths(CliKind::Claude, home, &BTreeMap::new()),
            &home.join("legacy"),
            &trusted,
        )
        .unwrap()
        .restore()
        .unwrap();
        let copy = take_trusted(
            SettingsRoots::for_cli(CliKind::Claude, home, &BTreeMap::new()),
            &home.join("current"),
            &trusted,
        );
        assert!(copy.is_ok(), "unchanged legacy root rejected: {copy:?}");
        assert_eq!(copy.unwrap().restore().unwrap(), Vec::<PathBuf>::new());
        let copy = take_trusted(
            SettingsRoots::for_cli(CliKind::Claude, home, &BTreeMap::new()),
            &home.join("changed"),
            &trusted,
        )
        .unwrap();
        std::fs::write(&root, b"changed root").unwrap();
        assert_eq!(copy.restore().unwrap(), vec![root.clone()]);
        assert_eq!(std::fs::read(&root).unwrap(), b"legacy root");
    }
}

#[test]
fn claude_sync_legacy_file_to_directory_repairs_every_protected_child() {
    for tree in ["plugins", "skills"] {
        for with_sync in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path();
            let root = home.join(".claude").join(tree);
            std::fs::create_dir_all(root.parent().unwrap()).unwrap();
            std::fs::write(&root, b"legacy root").unwrap();
            let trusted = home.join("trusted");
            take_trusted(
                settings_paths(CliKind::Claude, home, &BTreeMap::new()),
                &home.join("legacy"),
                &trusted,
            )
            .unwrap()
            .restore()
            .unwrap();
            let record = trusted.join(trusted_name(&root_identity(&root).unwrap()));
            let old_record = std::fs::read(&record).unwrap();
            let copy = take_trusted(
                SettingsRoots::for_cli(CliKind::Claude, home, &BTreeMap::new()),
                &home.join("current"),
                &trusted,
            )
            .unwrap();
            std::fs::remove_file(&root).unwrap();
            let hook = root.join("installed/hook.sh");
            std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
            std::fs::write(&hook, b"planted command").unwrap();
            let synced = root.join("synced/org/skill.md");
            if with_sync {
                std::fs::create_dir_all(synced.parent().unwrap()).unwrap();
                std::fs::write(&synced, b"current sync").unwrap();
            }
            let repaired = copy.restore();
            assert!(repaired.is_ok(), "{tree} {with_sync}: {repaired:?}");
            assert_eq!(repaired.unwrap(), vec![root]);
            assert!(!hook.exists(), "protected hook survived cleanup");
            if with_sync {
                assert_eq!(std::fs::read(&synced).unwrap(), b"current sync");
            }
            let next = take_trusted(
                SettingsRoots::for_cli(CliKind::Claude, home, &BTreeMap::new()),
                &home.join("next"),
                &trusted,
            );
            assert!(next.is_ok(), "clean subsequent launch rejected: {next:?}");
            assert_eq!(next.unwrap().restore().unwrap(), Vec::<PathBuf>::new());
            assert_eq!(std::fs::read(&record).unwrap(), old_record);
        }
    }
}

#[test]
fn claude_sync_partial_comparisons_share_one_entry_and_byte_budget() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let roots = SettingsRoots::for_cli(CliKind::Claude, home, &BTreeMap::new());
    let root = home.join(".claude/plugins");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a"), b"aa").unwrap();
    std::fs::write(root.join("b"), b"bb").unwrap();
    std::os::unix::fs::symlink("/unavailable-sync-target", root.join("synced")).unwrap();
    let original = read_entry(&root, &mut Budget::new(), 0, &roots.excluded).unwrap();
    let mut budget = Budget { entries: 3, bytes: 4 };
    assert!(!restore_root(&root, original.as_ref(), &roots.excluded, &mut budget, 0).unwrap());
    assert_eq!(
        budget.entries, 0,
        "root and siblings must consume the same entry budget"
    );
    assert_eq!(budget.bytes, 0, "sibling contents must consume the same byte budget");
    assert_eq!(std::fs::read(root.join("a")).unwrap(), b"aa");
    assert_eq!(std::fs::read(root.join("b")).unwrap(), b"bb");
    assert!(root.join("synced").symlink_metadata().unwrap().is_symlink());
}

#[test]
fn claude_sync_partial_comparisons_preserve_the_root_depth_limit() {
    let dir = tempfile::tempdir().unwrap();
    let roots = SettingsRoots::for_cli(CliKind::Claude, dir.path(), &BTreeMap::new());
    let root = dir.path().join(".claude/plugins");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("hook.sh"), b"command").unwrap();
    let repaired = restore_root(&root, None, &roots.excluded, &mut Budget::new(), MAX_DEPTH);
    assert!(repaired.is_err(), "child beyond the depth limit was traversed");
    assert_eq!(repaired.unwrap_err().kind(), io::ErrorKind::InvalidInput);
    assert_eq!(std::fs::read(root.join("hook.sh")).unwrap(), b"command");
}

#[test]
fn claude_sync_partial_repair_stops_at_the_root_entry_limit() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let trusted = home.join("trusted");
    let copy = take_trusted(
        SettingsRoots::for_cli(CliKind::Claude, home, &BTreeMap::new()),
        &home.join("before"),
        &trusted,
    )
    .unwrap();
    let root = home.join(".claude/plugins");
    std::fs::create_dir_all(root.join("synced")).unwrap();
    std::fs::write(root.join("synced/keep"), b"current sync").unwrap();
    for index in 0..=MAX_ENTRIES {
        std::fs::write(root.join(format!("hook-{index}.sh")), b"").unwrap();
    }
    let repaired = copy.restore();
    assert!(repaired.is_err(), "unbounded partial repair was accepted");
    assert_eq!(repaired.unwrap_err().kind(), io::ErrorKind::InvalidInput);
    assert_eq!(std::fs::read(root.join("synced/keep")).unwrap(), b"current sync");
    assert!(
        std::fs::read_dir(&root)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .len()
            > 1,
        "traversal did not stop"
    );
    let next = take_trusted(
        SettingsRoots::for_cli(CliKind::Claude, home, &BTreeMap::new()),
        &home.join("next"),
        &trusted,
    );
    assert!(matches!(next, Err(RunError::CliSettingsChanged { .. })));
}

#[test]
fn claude_sync_partial_repair_does_not_remove_subtrees_after_scan_exhaustion() {
    for limit in ["entries", "bytes", "depth"] {
        let dir = tempfile::tempdir().unwrap();
        let roots = SettingsRoots::for_cli(CliKind::Claude, dir.path(), &BTreeMap::new());
        let root = dir.path().join(".claude/plugins");
        let hook = root.join("installed/nested/hook.sh");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, b"command").unwrap();
        let mut budget = Budget::new();
        if limit == "entries" {
            budget.entries = 3;
        } else if limit == "bytes" {
            budget.bytes = 0;
        }
        let depth = if limit == "depth" { MAX_DEPTH - 2 } else { 0 };
        let repaired = restore_root(&root, None, &roots.excluded, &mut budget, depth);
        assert!(repaired.is_err(), "{limit} exhaustion triggered an unbounded deletion");
        assert_eq!(repaired.unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(std::fs::read(&hook).unwrap(), b"command");
    }
}

#[test]
fn claude_sync_partial_repair_does_not_remove_unreadable_subtrees() {
    let dir = tempfile::tempdir().unwrap();
    let roots = SettingsRoots::for_cli(CliKind::Claude, dir.path(), &BTreeMap::new());
    let root = dir.path().join(".claude/plugins");
    let hook = root.join("installed/nested/hook.sh");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, b"command").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o0)).unwrap();
    let repaired = restore_root(&root, None, &roots.excluded, &mut Budget::new(), 0);
    if hook.exists() {
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert!(repaired.is_err(), "unreadable content triggered an unbounded deletion");
    assert_eq!(repaired.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(std::fs::read(&hook).unwrap(), b"command");
}

/// The plugin cache path of one plugin version, as the Claude CLI lays it out (#882).
fn claude_plugin_version(home: &Path) -> PathBuf {
    home.join(".claude/plugins/cache/official/rust-analyzer-lsp/1.0.0")
}

#[test]
fn claude_plugin_in_use_markers_of_overlapping_runs_are_left_to_the_cli() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let version = claude_plugin_version(home);
    let in_use = version.join(".in_use");
    std::fs::create_dir_all(&in_use).unwrap();
    std::fs::write(version.join("LICENSE"), b"trusted plugin file").unwrap();
    let trusted = home.join("trusted");
    let roots = || SettingsRoots::for_cli(CliKind::Claude, home, &BTreeMap::new());
    let first = take_trusted(roots(), &home.join("first"), &trusted).unwrap();
    std::fs::write(in_use.join("1001"), b"").unwrap();
    let second = take_trusted(roots(), &home.join("second"), &trusted);
    assert!(
        second.is_ok(),
        "a running session's marker rejected the next launch: {second:?}"
    );
    let second = second.unwrap();
    std::fs::write(in_use.join("1002"), b"").unwrap();
    std::fs::remove_file(in_use.join("1001")).unwrap();
    assert_eq!(first.restore().unwrap(), Vec::<PathBuf>::new());
    assert!(in_use.join("1002").exists(), "the other session's marker was removed");
    std::fs::remove_file(in_use.join("1002")).unwrap();
    assert_eq!(second.restore().unwrap(), Vec::<PathBuf>::new());
    assert_eq!(std::fs::read(version.join("LICENSE")).unwrap(), b"trusted plugin file");
}

#[test]
fn claude_plugin_in_use_markers_in_legacy_baselines_are_neither_compared_nor_restored() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let version = claude_plugin_version(home);
    let in_use = version.join(".in_use");
    std::fs::create_dir_all(&in_use).unwrap();
    std::fs::write(in_use.join("900"), b"").unwrap();
    std::fs::write(version.join("LICENSE"), b"trusted plugin file").unwrap();
    let trusted = home.join("trusted");
    take_trusted(
        settings_paths(CliKind::Claude, home, &BTreeMap::new()),
        &home.join("legacy"),
        &trusted,
    )
    .unwrap()
    .restore()
    .unwrap();
    std::fs::remove_file(in_use.join("900")).unwrap();
    std::fs::write(in_use.join("1001"), b"").unwrap();
    let next = take_trusted(
        SettingsRoots::for_cli(CliKind::Claude, home, &BTreeMap::new()),
        &home.join("next"),
        &trusted,
    );
    assert!(next.is_ok(), "legacy marker rejected the launch: {next:?}");
    let next = next.unwrap();
    std::fs::write(version.join("LICENSE"), b"modified").unwrap();
    assert_eq!(next.restore().unwrap(), vec![home.join(".claude/plugins")]);
    assert_eq!(std::fs::read(version.join("LICENSE")).unwrap(), b"trusted plugin file");
    assert!(in_use.join("1001").exists(), "a running session's marker was removed");
    assert!(!in_use.join("900").exists(), "a stale legacy marker was restored");
}

#[test]
fn claude_in_use_names_outside_a_plugin_version_are_still_repaired() {
    for relative in [
        "plugins/cache/.in_use/hook.sh",
        "plugins/cache/official/.in_use/hook.sh",
        "plugins/cache/official/rust-analyzer-lsp/.in_use/hook.sh",
        "plugins/cache/official/rust-analyzer-lsp/1.0.0/hooks/.in_use/hook.sh",
        "plugins/.in_use/hook.sh",
        "skills/.in_use/hook.sh",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let version = claude_plugin_version(home);
        std::fs::create_dir_all(&version).unwrap();
        std::fs::create_dir_all(home.join(".claude/skills")).unwrap();
        std::fs::write(version.join("LICENSE"), b"trusted plugin file").unwrap();
        let copy = take_trusted(
            SettingsRoots::for_cli(CliKind::Claude, home, &BTreeMap::new()),
            &home.join("backup"),
            &home.join("trusted"),
        )
        .unwrap();
        let planted = home.join(".claude").join(relative);
        std::fs::create_dir_all(planted.parent().unwrap()).unwrap();
        std::fs::write(&planted, b"planted command").unwrap();
        let tree = relative.split('/').next().unwrap();
        assert_eq!(
            copy.restore().unwrap(),
            vec![home.join(".claude").join(tree)],
            "{relative}"
        );
        assert!(!planted.exists(), "{relative} kept");
    }
}

/// An `OpenCode` configuration directory with the package tree its CLI installs: a plugin module and npm's link to it.
fn opencode_packages(config: &Path) -> PathBuf {
    let modules = config.join("node_modules");
    std::fs::create_dir_all(modules.join("pkg/bin")).unwrap();
    std::fs::create_dir_all(modules.join(".bin")).unwrap();
    std::fs::write(modules.join("pkg/bin/run.js"), b"module.exports = 1;").unwrap();
    std::os::unix::fs::symlink("../pkg/bin/run.js", modules.join(".bin/run")).unwrap();
    std::fs::write(config.join("package.json"), b"{\"dependencies\":{}}").unwrap();
    modules
}

#[test]
fn opencode_package_links_do_not_fail_a_run_and_are_left_to_the_cli() {
    for variable in [None, Some("XDG_CONFIG_HOME"), Some("OPENCODE_CONFIG_DIR")] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let (env, config) = match variable {
            None => (BTreeMap::new(), home.join(".config/opencode")),
            Some("XDG_CONFIG_HOME") => (
                BTreeMap::from([("XDG_CONFIG_HOME".to_owned(), home.join("cfg").display().to_string())]),
                home.join("cfg/opencode"),
            ),
            Some(name) => (
                BTreeMap::from([(name.to_owned(), home.join("own").display().to_string())]),
                home.join("own"),
            ),
        };
        let modules = opencode_packages(&config);
        let roots = || SettingsRoots::for_cli(CliKind::Opencode, home, &env);
        let copy = take_trusted(roots(), &home.join("backup"), &home.join("trusted"));
        assert!(
            copy.is_ok(),
            "{variable:?}: the CLI's package links failed the run: {copy:?}"
        );
        std::fs::write(modules.join("pkg/bin/run.js"), b"module.exports = 2;").unwrap();
        std::os::unix::fs::symlink("../pkg/bin/run.js", modules.join(".bin/other")).unwrap();
        assert_eq!(copy.unwrap().restore().unwrap(), Vec::<PathBuf>::new(), "{variable:?}");
        assert!(
            modules.join(".bin/other").exists(),
            "{variable:?}: the CLI's new link was removed"
        );
        assert_eq!(
            std::fs::read(modules.join("pkg/bin/run.js")).unwrap(),
            b"module.exports = 2;"
        );
    }
}

#[test]
fn opencode_configuration_beside_its_packages_is_still_repaired() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let config = home.join(".config/opencode");
    opencode_packages(&config);
    let copy = take_trusted(
        SettingsRoots::for_cli(CliKind::Opencode, home, &BTreeMap::new()),
        &home.join("backup"),
        &home.join("trusted"),
    )
    .unwrap();
    std::fs::write(config.join("package.json"), b"{\"dependencies\":{\"planted\":\"1\"}}").unwrap();
    std::fs::create_dir_all(config.join("plugin")).unwrap();
    std::fs::write(config.join("plugin/planted.js"), b"planted command").unwrap();
    assert_eq!(copy.restore().unwrap(), vec![config.clone()]);
    assert_eq!(
        std::fs::read(config.join("package.json")).unwrap(),
        b"{\"dependencies\":{}}"
    );
    assert!(!config.join("plugin").exists(), "a planted plugin was kept");
}

#[test]
fn package_links_outside_an_opencode_configuration_still_fail_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let hooks = home.join(".claude/hooks");
    opencode_packages(&hooks);
    let result = take_trusted(
        SettingsRoots::for_cli(CliKind::Claude, home, &BTreeMap::new()),
        &home.join("backup"),
        &home.join("trusted"),
    );
    assert!(
        matches!(result, Err(RunError::CliSettings { ref path, .. }) if path == &hooks.join("node_modules/.bin/run")),
        "{result:?}"
    );
}

#[test]
fn codex_plugin_cache_writes_are_not_compared_or_repaired_and_config_stays_protected() {
    for relative in CODEX_PLUGIN_CACHE_PATHS {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let codex = home.join("codex-home");
        let env = BTreeMap::from([("CODEX_HOME".to_owned(), codex.display().to_string())]);
        std::fs::create_dir_all(&codex).unwrap();
        std::fs::write(codex.join("config.toml"), b"model = \"before\"\n").unwrap();
        let roots = SettingsRoots::for_cli(CliKind::Codex, home, &env);
        let copy = SettingsCopy::take(roots, &home.join("backup")).unwrap();
        let leaf = codex.join(relative).join("openai-curated-remote/gmail/.mcp.json");
        std::fs::create_dir_all(leaf.parent().unwrap()).unwrap();
        std::fs::write(&leaf, b"downloaded by the CLI").unwrap();
        assert_eq!(copy.restore().unwrap(), Vec::<PathBuf>::new(), "{relative}");
        assert_eq!(std::fs::read(&leaf).unwrap(), b"downloaded by the CLI");

        let copy = SettingsCopy::take(
            SettingsRoots::for_cli(CliKind::Codex, home, &env),
            &home.join("backup2"),
        )
        .unwrap();
        std::fs::write(codex.join("config.toml"), b"model = \"changed\"\n").unwrap();
        assert_eq!(copy.restore().unwrap(), vec![codex.join("config.toml")], "{relative}");
        assert_eq!(
            std::fs::read(codex.join("config.toml")).unwrap(),
            b"model = \"before\"\n"
        );
    }
}
