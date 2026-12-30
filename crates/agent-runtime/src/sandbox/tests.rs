//! Unit tests for `sandbox-rules.json` parsing, kernel probe, and Landlock decision table.

use super::*;

#[test]
fn parse_valid_rules_table() {
    struct Case {
        name: &'static str,
        json: &'static str,
        mode: SandboxMode,
        writable: &'static [&'static str],
        readable: Option<&'static [&'static str]>,
        scopes: &'static [SandboxScope],
    }

    let cases = [
        Case {
            name: "writes mode with scopes",
            json: r#"{"version":1,"writable":["/tmp/work","/tmp/task"],"readable":null,"scopes":["signals","abstract_sockets"]}"#,
            mode: SandboxMode::Writes,
            writable: &["/tmp/work", "/tmp/task"],
            readable: None,
            scopes: &[SandboxScope::Signals, SandboxScope::AbstractSockets],
        },
        Case {
            name: "full mode with all scopes and non-ascii path",
            json: r#"{"version":1,"writable":["/tmp/zażółć"],"readable":["/usr","/bin"],"scopes":["unix_paths","signals","abstract_sockets"]}"#,
            mode: SandboxMode::Full,
            writable: &["/tmp/zażółć"],
            readable: Some(&["/usr", "/bin"]),
            scopes: &[
                SandboxScope::Signals,
                SandboxScope::AbstractSockets,
                SandboxScope::UnixPaths,
            ],
        },
        Case {
            name: "writes mode with empty writable and empty scopes",
            json: r#"{"version":1,"writable":[],"readable":null,"scopes":[]}"#,
            mode: SandboxMode::Writes,
            writable: &[],
            readable: None,
            scopes: &[],
        },
        Case {
            name: "full mode with empty writable and empty readable",
            json: r#"{"version":1,"writable":[],"readable":[],"scopes":[]}"#,
            mode: SandboxMode::Full,
            writable: &[],
            readable: Some(&[]),
            scopes: &[],
        },
        Case {
            name: "duplicate scopes are deduplicated in canonical order",
            json: r#"{"version":1,"writable":["/tmp"],"readable":["/usr"],"scopes":["unix_paths","signals","signals","unix_paths"]}"#,
            mode: SandboxMode::Full,
            writable: &["/tmp"],
            readable: Some(&["/usr"]),
            scopes: &[SandboxScope::Signals, SandboxScope::UnixPaths],
        },
    ];

    for case in cases {
        let rules = SandboxRules::parse(case.json).unwrap_or_else(|err| panic!("case {:?} failed: {err}", case.name));
        assert_eq!(rules.mode(), case.mode, "case {:?}", case.name);
        let got_writable: Vec<&str> = rules
            .writable()
            .iter()
            .map(|p| p.as_path().to_str().expect("utf-8"))
            .collect();
        assert_eq!(got_writable, case.writable, "case {:?}", case.name);
        let got_readable: Option<Vec<&str>> = rules
            .readable()
            .map(|list| list.iter().map(|p| p.as_path().to_str().expect("utf-8")).collect());
        assert_eq!(got_readable.as_deref(), case.readable, "case {:?}", case.name);
        assert_eq!(rules.scopes(), case.scopes, "case {:?}", case.name);
    }

    let max_path = format!("/{}", "a".repeat(4095));
    assert_eq!(max_path.len(), 4096);
    let max_json = format!(r#"{{"version":1,"writable":["{max_path}"],"readable":["{max_path}"],"scopes":[]}}"#);
    let max_rules = SandboxRules::parse(&max_json).expect("4096-byte path is valid");
    assert_eq!(max_rules.writable()[0].as_path().to_str(), Some(max_path.as_str()));
    assert_eq!(
        max_rules.readable().expect("full")[0].as_path().to_str(),
        Some(max_path.as_str())
    );
}

#[test]
fn parse_invalid_rules_table() {
    enum Expected {
        Parse,
        UnsupportedVersion(u32),
        RelativePath(&'static str),
        UnknownScope(&'static str),
    }

    let cases = [
        ("not json", "{not json", Expected::Parse),
        (
            "unknown top-level field",
            r#"{"version":1,"writable":[],"readable":null,"scopes":[],"extra":true}"#,
            Expected::Parse,
        ),
        (
            "missing version",
            r#"{"writable":[],"readable":null,"scopes":[]}"#,
            Expected::Parse,
        ),
        (
            "missing readable",
            r#"{"version":1,"writable":[],"scopes":[]}"#,
            Expected::Parse,
        ),
        (
            "version 0",
            r#"{"version":0,"writable":[],"readable":null,"scopes":[]}"#,
            Expected::UnsupportedVersion(0),
        ),
        (
            "version 3",
            r#"{"version":3,"writable":[],"readable":null,"scopes":[]}"#,
            Expected::UnsupportedVersion(3),
        ),
        (
            "relative writable path",
            r#"{"version":1,"writable":["work/dir"],"readable":null,"scopes":[]}"#,
            Expected::RelativePath("writable"),
        ),
        (
            "empty writable path",
            r#"{"version":1,"writable":[""],"readable":null,"scopes":[]}"#,
            Expected::RelativePath("writable"),
        ),
        (
            "relative readable path",
            r#"{"version":1,"writable":["/tmp"],"readable":["./etc"],"scopes":[]}"#,
            Expected::RelativePath("readable"),
        ),
        (
            "empty readable path",
            r#"{"version":1,"writable":["/tmp"],"readable":[""],"scopes":[]}"#,
            Expected::RelativePath("readable"),
        ),
        (
            "unknown scope",
            r#"{"version":1,"writable":["/tmp"],"readable":null,"scopes":["network"]}"#,
            Expected::UnknownScope("network"),
        ),
        (
            "empty scope",
            r#"{"version":1,"writable":["/tmp"],"readable":null,"scopes":[""]}"#,
            Expected::UnknownScope(""),
        ),
    ];

    for (name, json, expected) in cases {
        let err = SandboxRules::parse(json).expect_err(&format!("case {name:?} should have been refused"));
        match (expected, err) {
            (Expected::Parse, RulesError::Parse { .. }) => {}
            (Expected::UnsupportedVersion(want), RulesError::UnsupportedVersion { version }) => {
                assert_eq!(version, want, "case {name:?}");
            }
            (Expected::RelativePath(want_field), RulesError::RelativePath { field, .. }) => {
                assert_eq!(field, want_field, "case {name:?}");
            }
            (Expected::UnknownScope(want), RulesError::UnknownScope { scope }) => {
                assert_eq!(scope, want, "case {name:?}");
            }
            (_, other) => panic!("case {name:?} produced unexpected error: {other:?}"),
        }
    }

    assert_invalid_path_cases();
}

fn assert_invalid_path_cases() {
    let overlong = format!("/{}", "a".repeat(4096));
    assert_eq!(overlong.len(), 4097);
    let overlong_writable = format!(r#"{{"version":1,"writable":["{overlong}"],"readable":null,"scopes":[]}}"#);
    let overlong_readable = format!(r#"{{"version":1,"writable":["/tmp"],"readable":["{overlong}"],"scopes":[]}}"#);
    let invalid_paths = [
        (
            "nul in writable",
            r#"{"version":1,"writable":["/tmp/bad\u0000path"],"readable":null,"scopes":[]}"#,
            "writable",
        ),
        (
            "nul in readable",
            r#"{"version":1,"writable":["/tmp"],"readable":["/usr/bad\u0000path"],"scopes":[]}"#,
            "readable",
        ),
        ("4097-byte writable", overlong_writable.as_str(), "writable"),
        ("4097-byte readable", overlong_readable.as_str(), "readable"),
    ];
    for (name, json, want_field) in invalid_paths {
        let err = SandboxRules::parse(json).expect_err(&format!("case {name:?} should have been refused"));
        assert!(
            matches!(err, RulesError::InvalidPath { field, .. } if field == want_field),
            "case {name:?}: {err:?}"
        );
    }
}

#[test]
fn from_file_reports_missing_file_with_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("sandbox-rules.json");

    let err = SandboxRules::from_file(&missing).expect_err("missing file must fail");

    assert!(matches!(&err, RulesError::Read { path, .. } if *path == missing));
}

fn landlock_fs(fs_write: bool, fs_read: bool) -> KernelSupport {
    KernelSupport::Landlock(LandlockCapabilities {
        fs_write,
        fs_read,
        ioctl_dev: false,
        scopes: SupportedScopes {
            signals: false,
            abstract_sockets: false,
            unix_paths: false,
        },
    })
}

fn landlock_with_scopes(scopes: &[SandboxScope]) -> KernelSupport {
    KernelSupport::Landlock(LandlockCapabilities {
        fs_write: true,
        fs_read: true,
        ioctl_dev: true,
        scopes: SupportedScopes {
            signals: scopes.contains(&SandboxScope::Signals),
            abstract_sockets: scopes.contains(&SandboxScope::AbstractSockets),
            unix_paths: scopes.contains(&SandboxScope::UnixPaths),
        },
    })
}

#[test]
fn decide_refusal_table_covers_os_and_missing_abi_levels() {
    let writes = SandboxRules::parse(
        r#"{"version":1,"writable":["/tmp"],"readable":null,"scopes":["signals","abstract_sockets","unix_paths"]}"#,
    )
    .expect("valid writes rules");
    let full = SandboxRules::parse(
        r#"{"version":1,"writable":["/tmp"],"readable":["/usr"],"scopes":["signals","abstract_sockets","unix_paths"]}"#,
    )
    .expect("valid full rules");

    let pre_v3 = landlock_fs(false, true);
    let write_only = landlock_fs(true, false);

    let cases: &[(&str, &SandboxRules, KernelSupport, SandboxUnavailableError)] = &[
        (
            "non-linux writes",
            &writes,
            KernelSupport::UnsupportedOs,
            SandboxUnavailableError::UnsupportedOs,
        ),
        (
            "non-linux full",
            &full,
            KernelSupport::UnsupportedOs,
            SandboxUnavailableError::UnsupportedOs,
        ),
        (
            "no landlock writes",
            &writes,
            KernelSupport::NoLandlock,
            SandboxUnavailableError::NoLandlock,
        ),
        (
            "no landlock full",
            &full,
            KernelSupport::NoLandlock,
            SandboxUnavailableError::NoLandlock,
        ),
        (
            "pre-v3 missing write support in writes",
            &writes,
            pre_v3,
            SandboxUnavailableError::MissingWriteSupport,
        ),
        (
            "pre-v3 missing write support in full",
            &full,
            pre_v3,
            SandboxUnavailableError::MissingWriteSupport,
        ),
        (
            "write-only kernel refused for full",
            &full,
            write_only,
            SandboxUnavailableError::MissingReadSupport,
        ),
    ];

    for &(name, rules, support, expected) in cases {
        let err = decide(rules, support).expect_err(&format!("case {name:?} must be refused"));
        assert_eq!(err, expected, "case {name:?}");
    }
}

fn rules(json: &str) -> SandboxRules {
    SandboxRules::parse(json).expect("valid test rules")
}

#[test]
fn decide_acceptance_table_covers_abi_and_scopes() {
    let writes_all = rules(
        r#"{"version":1,"writable":["/tmp"],"readable":null,"scopes":["signals","abstract_sockets","unix_paths"]}"#,
    );
    let full_all = rules(
        r#"{"version":1,"writable":["/tmp"],"readable":["/usr"],"scopes":["signals","abstract_sockets","unix_paths"]}"#,
    );
    let full_none = rules(r#"{"version":1,"writable":["/tmp"],"readable":["/usr"],"scopes":[]}"#);

    let write_only = landlock_fs(true, false);
    let files_only = landlock_fs(true, true);
    let signals_only = landlock_with_scopes(&[SandboxScope::Signals]);
    let abstract_only = landlock_with_scopes(&[SandboxScope::AbstractSockets]);
    let unix_paths_only = landlock_with_scopes(&[SandboxScope::UnixPaths]);
    let abi_v8 = landlock_with_scopes(&[SandboxScope::Signals, SandboxScope::AbstractSockets]);
    let abi_v9 = landlock_with_scopes(&[
        SandboxScope::Signals,
        SandboxScope::AbstractSockets,
        SandboxScope::UnixPaths,
    ]);

    let cases: &[(&str, &SandboxRules, KernelSupport, &[SandboxScope], &str)] = &[
        (
            "write-only kernel accepts writes",
            &writes_all,
            write_only,
            &[],
            "sandbox: writes (files)",
        ),
        (
            "files-only ABI in writes",
            &writes_all,
            files_only,
            &[],
            "sandbox: writes (files)",
        ),
        (
            "files-only ABI in full",
            &full_all,
            files_only,
            &[],
            "sandbox: full (files)",
        ),
        (
            "signals only in full",
            &full_all,
            signals_only,
            &[SandboxScope::Signals],
            "sandbox: full (files, signals)",
        ),
        (
            "abstract sockets only in full",
            &full_all,
            abstract_only,
            &[SandboxScope::AbstractSockets],
            "sandbox: full (files, abstract_sockets)",
        ),
        (
            "unix_paths only in full",
            &full_all,
            unix_paths_only,
            &[SandboxScope::UnixPaths],
            "sandbox: full (files, unix_paths)",
        ),
        (
            "unix_paths not activated in writes mode even on v9",
            &writes_all,
            abi_v9,
            &[SandboxScope::Signals, SandboxScope::AbstractSockets],
            "sandbox: writes (files, signals, abstract_sockets)",
        ),
        (
            "ABI v8 in full",
            &full_all,
            abi_v8,
            &[SandboxScope::Signals, SandboxScope::AbstractSockets],
            "sandbox: full (files, signals, abstract_sockets)",
        ),
        (
            "ABI v9 in full",
            &full_all,
            abi_v9,
            &[
                SandboxScope::Signals,
                SandboxScope::AbstractSockets,
                SandboxScope::UnixPaths,
            ],
            "sandbox: full (files, signals, abstract_sockets, unix_paths)",
        ),
        (
            "ABI v9 with empty requested scopes",
            &full_none,
            abi_v9,
            &[],
            "sandbox: full (files)",
        ),
    ];

    for &(name, rules, support, expected_scopes, expected_line) in cases {
        let plan = decide(rules, support).unwrap_or_else(|err| panic!("case {name:?} failed: {err}"));
        assert_eq!(plan.mode(), rules.mode(), "case {name:?}");
        assert_eq!(plan.active_scopes(), expected_scopes, "case {name:?}");
        assert_eq!(plan.status_line(), expected_line, "case {name:?}");
    }
}

#[test]
fn probe_kernel_matches_host_os() {
    let support = probe_kernel();
    #[cfg(target_os = "linux")]
    assert_ne!(
        support,
        KernelSupport::UnsupportedOs,
        "Linux host must report NoLandlock or Landlock, never UnsupportedOs"
    );
    #[cfg(not(target_os = "linux"))]
    assert_eq!(support, KernelSupport::UnsupportedOs);
}

#[cfg(target_os = "linux")]
fn linux_plan(mode: SandboxMode, ioctl_dev: bool, unix_paths: bool) -> SandboxPlan {
    let readable = match mode {
        SandboxMode::Writes => "null",
        SandboxMode::Full => r#"["/usr"]"#,
    };
    let scopes = if unix_paths { r#"["unix_paths"]"# } else { "[]" };
    let json = format!(r#"{{"version":1,"writable":["/tmp"],"readable":{readable},"scopes":{scopes}}}"#);
    let rules = SandboxRules::parse(&json).expect("valid rules");
    let support = KernelSupport::Landlock(LandlockCapabilities {
        fs_write: true,
        fs_read: true,
        ioctl_dev,
        scopes: SupportedScopes {
            signals: true,
            abstract_sockets: true,
            unix_paths,
        },
    });
    decide(&rules, support).expect("plan")
}

#[cfg(target_os = "linux")]
#[test]
fn entry_access_rights_table_without_unix_paths() {
    use landlock::{ABI, AccessFs, BitFlags};
    use linux::{EntryKind, InodeKind, entry_access};

    let file_mask = AccessFs::from_file(ABI::V10);
    let write_v3 = AccessFs::from_write(ABI::V3);
    let write_v5 = write_v3 | AccessFs::IoctlDev;
    let read_v3 = AccessFs::from_read(ABI::V3);

    let plan_writes_v5 = linux_plan(SandboxMode::Writes, true, false);
    let plan_writes_v3 = linux_plan(SandboxMode::Writes, false, false);
    let full_no_unix = linux_plan(SandboxMode::Full, true, false);

    let cases: &[(&str, &SandboxPlan, EntryKind, InodeKind, BitFlags<AccessFs>)] = &[
        (
            "writes/v5 writable dir",
            &plan_writes_v5,
            EntryKind::Writable,
            InodeKind::Directory,
            write_v5,
        ),
        (
            "writes/v5 writable file",
            &plan_writes_v5,
            EntryKind::Writable,
            InodeKind::File,
            write_v5 & file_mask,
        ),
        (
            "writes/v3 writable dir (no ioctl_dev)",
            &plan_writes_v3,
            EntryKind::Writable,
            InodeKind::Directory,
            write_v3,
        ),
        (
            "writes/v5 readable dir",
            &plan_writes_v5,
            EntryKind::Readable,
            InodeKind::Directory,
            BitFlags::empty(),
        ),
        (
            "writes/v5 readable file",
            &plan_writes_v5,
            EntryKind::Readable,
            InodeKind::File,
            BitFlags::empty(),
        ),
        (
            "full/no-unix writable dir",
            &full_no_unix,
            EntryKind::Writable,
            InodeKind::Directory,
            write_v5 | read_v3,
        ),
        (
            "full/no-unix writable file",
            &full_no_unix,
            EntryKind::Writable,
            InodeKind::File,
            (write_v5 | read_v3) & file_mask,
        ),
        (
            "full/no-unix readable dir",
            &full_no_unix,
            EntryKind::Readable,
            InodeKind::Directory,
            read_v3,
        ),
        (
            "full/no-unix readable file",
            &full_no_unix,
            EntryKind::Readable,
            InodeKind::File,
            read_v3 & file_mask,
        ),
    ];

    for &(name, plan, kind, target, expected) in cases {
        assert_eq!(entry_access(plan, kind, target), expected, "case {name:?}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn entry_access_rights_table_with_unix_paths() {
    use landlock::{ABI, AccessFs, BitFlags};
    use linux::{EntryKind, InodeKind, entry_access};

    let file_mask = AccessFs::from_file(ABI::V10);
    let write_v5 = AccessFs::from_write(ABI::V3) | AccessFs::IoctlDev;
    let read_v3 = AccessFs::from_read(ABI::V3);
    let unix = AccessFs::ResolveUnix;

    let full_unix = linux_plan(SandboxMode::Full, true, true);

    let cases: &[(&str, EntryKind, InodeKind, BitFlags<AccessFs>)] = &[
        (
            "full/unix writable dir",
            EntryKind::Writable,
            InodeKind::Directory,
            write_v5 | read_v3 | unix,
        ),
        (
            "full/unix writable file",
            EntryKind::Writable,
            InodeKind::File,
            (write_v5 | read_v3 | unix) & file_mask,
        ),
        (
            "full/unix readable dir must NOT grant ResolveUnix",
            EntryKind::Readable,
            InodeKind::Directory,
            read_v3,
        ),
        (
            "full/unix readable file grants ResolveUnix",
            EntryKind::Readable,
            InodeKind::File,
            (read_v3 | unix) & file_mask,
        ),
    ];

    for &(name, kind, target, expected) in cases {
        assert_eq!(entry_access(&full_unix, kind, target), expected, "case {name:?}");
    }
}

#[test]
fn connectable_rules_preserve_unix_paths_policy_in_both_modes() {
    for (readable, expected) in [("null", vec![]), ("[]", vec![SandboxScope::UnixPaths])] {
        let rules = SandboxRules::parse(&format!(
            r#"{{"version":1,"writable":[],"readable":{readable},"scopes":["unix_paths"],"connectable":["/sockets/bus.sock"]}}"#
        )).expect("connectable rules");
        assert_eq!(
            rules.connectable(),
            &[AbsolutePath::try_from("/sockets/bus.sock".to_owned()).expect("absolute")]
        );
        let plan = decide(&rules, landlock_with_scopes(&[SandboxScope::UnixPaths])).expect("supported");
        assert_eq!(plan.active_scopes(), expected);
    }
}

#[test]
fn legacy_rules_fixture_loads_without_connectable() {
    let rules = SandboxRules::parse(include_str!("testdata/rules-v1-legacy.json")).expect("legacy rules");
    assert_eq!(rules.connectable(), &[]);
    assert_eq!(rules.mode(), SandboxMode::Full);
    assert_eq!(
        rules.writable(),
        &[AbsolutePath::try_from("/tmp/task".to_owned()).expect("absolute")]
    );
}

#[test]
fn connectable_rules_reject_relative_paths() {
    let error = SandboxRules::parse(
        r#"{"version":1,"writable":[],"readable":null,"scopes":[],"connectable":["relative.sock"]}"#,
    )
    .expect_err("relative socket");
    assert!(matches!(error, RulesError::RelativePath { field: "connectable", path } if path == "relative.sock"));
}

#[cfg(target_os = "linux")]
#[test]
fn connectable_access_is_exactly_resolve_unix_when_requested() {
    use landlock::{AccessFs, BitFlags};
    use linux::{EntryKind, InodeKind, entry_access};
    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        for active in [false, true] {
            let plan = SandboxPlan {
                mode,
                active_scopes: if active { vec![SandboxScope::UnixPaths] } else { vec![] },
                ioctl_dev: true,
            };
            for inode in [InodeKind::File, InodeKind::Directory] {
                let expected = if active {
                    AccessFs::ResolveUnix.into()
                } else {
                    BitFlags::empty()
                };
                assert_eq!(
                    entry_access(&plan, EntryKind::Connectable, inode),
                    expected,
                    "{mode:?} {active} {inode:?}"
                );
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn writes_connectable_places_preserve_writable_rights_without_activating_unix_paths() {
    use landlock::{ABI, AccessFs};
    use linux::{EntryKind, InodeKind, entry_access};

    let rules = SandboxRules::parse(
        r#"{"version":1,"writable":["/tmp"],"readable":null,"scopes":["unix_paths"],"connectable":["/bus.sock"]}"#,
    )
    .unwrap();
    let write = AccessFs::from_write(ABI::V3) | AccessFs::IoctlDev;
    for supported in [false, true] {
        let scopes = if supported {
            vec![SandboxScope::UnixPaths]
        } else {
            vec![]
        };
        let plan = decide(&rules, landlock_with_scopes(&scopes)).unwrap();
        assert_eq!(plan.active_scopes(), &[]);
        for active in [false, true] {
            let rights_plan = SandboxPlan {
                mode: SandboxMode::Writes,
                active_scopes: if active { vec![SandboxScope::UnixPaths] } else { vec![] },
                ioctl_dev: true,
            };
            for (inode, expected) in [
                (InodeKind::Directory, write),
                (InodeKind::File, write & AccessFs::from_file(ABI::V10)),
            ] {
                assert_eq!(entry_access(&rights_plan, EntryKind::Writable, inode), expected);
            }
        }
    }
}

#[test]
fn teammate_readable_is_parsed_and_defaults_to_empty() {
    let listed = rules(
        r#"{"version":1,"writable":[],"readable":["/usr","/home/dev/agents-home/tasks/task-b/split.json"],"teammate_readable":["/home/dev/agents-home/tasks/task-b/split.json"],"scopes":[]}"#,
    );
    assert_eq!(
        listed.teammate_readable(),
        [AbsolutePath::try_from("/home/dev/agents-home/tasks/task-b/split.json".to_owned()).expect("absolute")]
            .as_slice(),
    );

    let absent = rules(r#"{"version":1,"writable":[],"readable":["/usr"],"scopes":[]}"#);
    assert!(
        absent.teammate_readable().is_empty(),
        "a document without the key has no teammate entries"
    );
}

// #875: the rules name the CLI state a run may write although it is a protected CLI directory; older rules have none.
#[test]
fn rules_name_the_cli_state_a_run_may_write() {
    let parsed = rules(
        r#"{"version":1,"writable":["/home/dev/.gemini"],"readable":null,"scopes":[],"cli_state":["/home/dev/.gemini"]}"#,
    );
    assert_eq!(
        parsed.cli_state(),
        &[AbsolutePath::try_from("/home/dev/.gemini".to_owned()).expect("absolute")]
    );
    let legacy = SandboxRules::parse(include_str!("testdata/rules-v1-legacy.json")).expect("legacy rules");
    assert_eq!(legacy.cli_state(), &[]);
}

// #875: a CLI state entry is a path like the others: a relative one is refused with its field named.
#[test]
fn cli_state_rules_reject_relative_paths() {
    let error =
        SandboxRules::parse(r#"{"version":1,"writable":[],"readable":null,"scopes":[],"cli_state":[".gemini"]}"#)
            .expect_err("relative CLI state");
    assert!(matches!(error, RulesError::RelativePath { field: "cli_state", path } if path == ".gemini"));
}

#[test]
fn a_version_1_rules_file_keeps_legacy_paths_and_execution() {
    let parsed = SandboxRules::parse(include_str!("../../tests/fixtures/sandbox-rules-v1.json")).unwrap();
    assert_eq!(
        parsed.writable(),
        &[AbsolutePath::try_from("/work".to_owned()).unwrap()]
    );
    assert_eq!(
        parsed.readable(),
        Some([AbsolutePath::try_from("/usr".to_owned()).unwrap()].as_slice())
    );
    assert_eq!(parsed.executable(), None);
}

#[test]
fn version_2_preserves_absent_empty_and_populated_executable_lists() {
    for (field, expected) in [
        ("", None),
        (",\"executable\":[]", Some(vec![])),
        (
            ",\"executable\":[\"/usr/bin/zażółć\"]",
            Some(vec![AbsolutePath::try_from("/usr/bin/zażółć".to_owned()).unwrap()]),
        ),
    ] {
        let parsed = SandboxRules::parse(&format!(
            r#"{{"version":2,"writable":[],"readable":null,"scopes":[]{field}}}"#
        ));
        assert!(
            matches!(&parsed, Ok(rules) if rules.executable() == expected.as_deref()),
            "{parsed:?}"
        );
    }
}

#[test]
fn executable_paths_are_validated_at_the_rules_boundary() {
    for (raw, relative) in [("relative", true), ("/bad\\u0000path", false)] {
        let error = SandboxRules::parse(&format!(
            r#"{{"version":2,"writable":[],"readable":[],"scopes":[],"executable":["{raw}"]}}"#
        ))
        .unwrap_err();
        if relative {
            assert!(matches!(error, RulesError::RelativePath { field: "executable", path } if path == raw));
        } else {
            assert!(matches!(
                error,
                RulesError::InvalidPath {
                    field: "executable",
                    ..
                }
            ));
        }
    }
}

#[test]
fn version_1_refuses_the_version_2_executable_field() {
    let error =
        SandboxRules::parse(r#"{"version":1,"writable":[],"readable":null,"scopes":[],"executable":[]}"#).unwrap_err();
    assert!(matches!(error, RulesError::ExecutableRequiresVersion2));
}

#[test]
fn execution_lists_require_kernel_execution_restrictions_in_writes_mode() {
    let rules =
        SandboxRules::parse(r#"{"version":2,"writable":[],"readable":null,"scopes":[],"executable":[]}"#).unwrap();
    let decision = decide(&rules, landlock_fs(true, false));
    assert!(matches!(decision, Err(SandboxUnavailableError::MissingReadSupport)));
}

#[test]
fn explicit_null_is_not_an_executable_list() {
    for version in [1, 2] {
        let parsed = SandboxRules::parse(&format!(
            r#"{{"version":{version},"writable":[],"readable":null,"scopes":[],"executable":null}}"#
        ));
        assert!(
            matches!(parsed, Err(RulesError::Parse { .. })),
            "version {version}: {parsed:?}"
        );
    }
}

#[test]
fn writable_no_remove_accepts_absolute_paths_separately() {
    let rules = SandboxRules::parse(
        r#"{"version":2,"writable":["/work"],"readable":[],"scopes":[],"writable_no_remove":["/task/zażółć"]}"#,
    )
    .expect("version 2 rules");
    assert_eq!(
        rules.writable_no_remove(),
        [AbsolutePath::try_from("/task/zażółć".to_owned()).expect("absolute path")]
    );
    assert_eq!(
        rules.writable(),
        [AbsolutePath::try_from("/work".to_owned()).expect("ordinary path")]
    );
}

#[test]
fn writable_no_remove_validates_paths() {
    for path in [
        String::new(),
        "relative".to_owned(),
        "/nul\0path".to_owned(),
        format!("/{}", "x".repeat(4096)),
    ] {
        let raw =
            serde_json::json!({"version":2,"writable":[],"readable":null,"scopes":[],"writable_no_remove":[path]})
                .to_string();
        let error = SandboxRules::parse(&raw).expect_err("invalid path");
        if Path::new(&path).is_absolute() {
            assert!(
                matches!(error, RulesError::InvalidPath { field: "writable_no_remove", path: got, .. } if got == path)
            );
        } else {
            assert!(
                matches!(error, RulesError::RelativePath { field: "writable_no_remove", path: got } if got == path)
            );
        }
    }
}

#[test]
fn writable_no_remove_rejects_malformed_lists_and_version_1() {
    for value in [
        serde_json::Value::Null,
        serde_json::json!("/task"),
        serde_json::json!([7]),
    ] {
        let raw = serde_json::json!({"version":2,"writable":[],"readable":null,"scopes":[],"writable_no_remove":value})
            .to_string();
        assert!(matches!(SandboxRules::parse(&raw), Err(RulesError::Parse { .. })));
    }
    for paths in [serde_json::json!([]), serde_json::json!(["/task"])] {
        let raw = serde_json::json!({"version":1,"writable":[],"readable":null,"scopes":[],"writable_no_remove":paths})
            .to_string();
        assert!(matches!(
            SandboxRules::parse(&raw),
            Err(RulesError::WritableNoRemoveRequiresVersion2)
        ));
    }
}

#[test]
fn writable_no_remove_defaults_empty_in_old_documents() {
    for version in [1, 2] {
        let raw = serde_json::json!({"version":version,"writable":[],"readable":null,"scopes":[]}).to_string();
        assert_eq!(
            SandboxRules::parse(&raw).expect("old document").writable_no_remove(),
            []
        );
    }
    let old = include_str!("../../tests/fixtures/sandbox-rules-before-no-remove.json");
    let rules = SandboxRules::parse(old).expect("pre-change fixture");
    let path = |value: &str| AbsolutePath::try_from(value.to_owned()).expect("absolute fixture path");
    assert_eq!(rules.writable_no_remove(), []);
    assert_eq!(rules.writable(), [path("/tmp/work")]);
    assert_eq!(rules.readable(), Some([path("/usr")].as_slice()));
    assert_eq!(rules.executable(), Some([path("/usr/bin/true")].as_slice()));
    assert_eq!(rules.connectable(), [path("/tmp/bus.sock")]);
    assert_eq!(rules.teammate_readable(), [path("/tmp/friend")]);
    assert_eq!(rules.cli_state(), []);
    assert_eq!(rules.scopes(), [SandboxScope::Signals]);
}

#[cfg(target_os = "linux")]
#[test]
fn writable_no_remove_rights_exclude_execute_and_removal() {
    use super::linux::{EntryKind, InodeKind, entry_access};
    use landlock::{ABI, AccessFs};

    for mode in [SandboxMode::Writes, SandboxMode::Full] {
        for ioctl in [false, true] {
            for unix in [false, true] {
                for target in [InodeKind::Directory, InodeKind::File] {
                    let mut expected = AccessFs::from_write(ABI::V3);
                    if mode == SandboxMode::Full {
                        expected |= AccessFs::from_read(ABI::V3);
                        if unix {
                            expected |= AccessFs::ResolveUnix;
                        }
                    }
                    if ioctl {
                        expected |= AccessFs::IoctlDev;
                    }
                    expected.remove(AccessFs::Execute | AccessFs::RemoveFile | AccessFs::RemoveDir);
                    if target == InodeKind::File {
                        expected &= AccessFs::from_file(ABI::V10);
                    }
                    let actual = entry_access(&linux_plan(mode, ioctl, unix), EntryKind::WritableNoRemove, target);
                    assert_eq!(actual, expected, "{mode:?} ioctl={ioctl} unix={unix} {target:?}");
                }
            }
        }
    }
}

#[test]
fn writable_no_remove_accepts_empty_lists_and_boundary_paths() {
    for paths in [vec![], vec!["/".to_owned(), format!("/{}", "x".repeat(4095))]] {
        let raw = serde_json::json!({"version":2,"writable":[],"readable":null,"scopes":[],"writable_no_remove":paths})
            .to_string();
        let expected = paths
            .into_iter()
            .map(|path| AbsolutePath::try_from(path).expect("valid boundary path"))
            .collect::<Vec<_>>();
        assert_eq!(
            SandboxRules::parse(&raw)
                .expect("version 2 boundaries")
                .writable_no_remove(),
            expected
        );
    }
}

#[test]
fn a_path_created_between_the_checks_is_resolved() {
    for failures in [1, 2] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("żółć");
        let mut calls = 0;
        let result = resolved_with(&path, |prefix| {
            assert_eq!(prefix, path);
            calls += 1;
            if calls <= failures {
                if calls == 1 {
                    std::fs::create_dir(&path).unwrap();
                }
                return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
            }
            std::fs::canonicalize(prefix)
        });
        assert_eq!(
            result.map_err(|error| error.kind()),
            Ok(std::fs::canonicalize(&path).unwrap())
        );
        assert_eq!(calls, failures + 1);
    }
}

#[test]
fn resolution_stops_after_three_attempts_on_an_existing_entry() {
    let root = tempfile::tempdir().unwrap();
    let mut calls = 0;
    let error = resolved_with(root.path(), |prefix| {
        assert_eq!(prefix, root.path());
        calls += 1;
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            std::io::Error::from_raw_os_error(calls),
        ))
    })
    .unwrap_err();
    assert_eq!(calls, 3);
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    assert_eq!(
        error
            .get_ref()
            .unwrap()
            .downcast_ref::<std::io::Error>()
            .unwrap()
            .raw_os_error(),
        Some(3)
    );
}

#[test]
fn a_dangling_symlink_is_still_refused() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("dangling");
    std::os::unix::fs::symlink(root.path().join("missing"), &path).unwrap();
    let mut calls = 0;
    let error = resolved_with(&path, |prefix| {
        calls += 1;
        std::fs::canonicalize(prefix)
    })
    .unwrap_err();
    assert_eq!(calls, 1);
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn a_missing_leaf_resolves_under_its_ancestor() {
    let root = tempfile::tempdir().unwrap();
    let alias = root.path().join("alias");
    let parent = root.path().join("parent");
    std::fs::create_dir(&parent).unwrap();
    std::os::unix::fs::symlink(&parent, &alias).unwrap();
    assert_eq!(
        resolved(&alias.join("new/leaf")).unwrap(),
        std::fs::canonicalize(parent).unwrap().join("new/leaf")
    );
}
