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
            "version 0",
            r#"{"version":0,"writable":[],"readable":null,"scopes":[]}"#,
            Expected::UnsupportedVersion(0),
        ),
        (
            "version 2",
            r#"{"version":2,"writable":[],"readable":null,"scopes":[]}"#,
            Expected::UnsupportedVersion(2),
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
}

#[test]
fn from_file_reports_missing_file_with_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("sandbox-rules.json");

    let err = SandboxRules::from_file(&missing).expect_err("missing file must fail");

    assert!(matches!(&err, RulesError::Read { path, .. } if *path == missing));
}

#[test]
fn decide_table_covers_os_abi_and_scopes() {
    let writes_all_scopes = SandboxRules::parse(
        r#"{"version":1,"writable":["/tmp"],"readable":null,"scopes":["signals","abstract_sockets","unix_paths"]}"#,
    )
    .expect("valid writes rules");
    let full_all_scopes = SandboxRules::parse(
        r#"{"version":1,"writable":["/tmp"],"readable":["/usr"],"scopes":["signals","abstract_sockets","unix_paths"]}"#,
    )
    .expect("valid full rules");
    let full_no_scopes = SandboxRules::parse(r#"{"version":1,"writable":["/tmp"],"readable":["/usr"],"scopes":[]}"#)
        .expect("valid full rules without scopes");

    let files_only = KernelSupport::Landlock(LandlockCapabilities {
        fs_write: true,
        fs_read: true,
        ioctl_dev: false,
        scopes: SupportedScopes {
            signals: false,
            abstract_sockets: false,
            unix_paths: false,
        },
    });
    let abi_v8 = KernelSupport::Landlock(LandlockCapabilities {
        fs_write: true,
        fs_read: true,
        ioctl_dev: true,
        scopes: SupportedScopes {
            signals: true,
            abstract_sockets: true,
            unix_paths: false,
        },
    });
    let abi_v9 = KernelSupport::Landlock(LandlockCapabilities {
        fs_write: true,
        fs_read: true,
        ioctl_dev: true,
        scopes: SupportedScopes {
            signals: true,
            abstract_sockets: true,
            unix_paths: true,
        },
    });
    let write_only = KernelSupport::Landlock(LandlockCapabilities {
        fs_write: true,
        fs_read: false,
        ioctl_dev: false,
        scopes: SupportedScopes {
            signals: false,
            abstract_sockets: false,
            unix_paths: false,
        },
    });
    let pre_v3 = KernelSupport::Landlock(LandlockCapabilities {
        fs_write: false,
        fs_read: true,
        ioctl_dev: false,
        scopes: SupportedScopes {
            signals: false,
            abstract_sockets: false,
            unix_paths: false,
        },
    });
    let signals_only = KernelSupport::Landlock(LandlockCapabilities {
        fs_write: true,
        fs_read: true,
        ioctl_dev: true,
        scopes: SupportedScopes {
            signals: true,
            abstract_sockets: false,
            unix_paths: false,
        },
    });
    let abstract_only = KernelSupport::Landlock(LandlockCapabilities {
        fs_write: true,
        fs_read: true,
        ioctl_dev: true,
        scopes: SupportedScopes {
            signals: false,
            abstract_sockets: true,
            unix_paths: false,
        },
    });
    let unix_paths_only = KernelSupport::Landlock(LandlockCapabilities {
        fs_write: true,
        fs_read: true,
        ioctl_dev: true,
        scopes: SupportedScopes {
            signals: false,
            abstract_sockets: false,
            unix_paths: true,
        },
    });

    // Refusal cases.
    let refusal_cases: &[(&str, &SandboxRules, KernelSupport, SandboxUnavailableError)] = &[
        (
            "non-linux writes",
            &writes_all_scopes,
            KernelSupport::UnsupportedOs,
            SandboxUnavailableError::UnsupportedOs,
        ),
        (
            "non-linux full",
            &full_all_scopes,
            KernelSupport::UnsupportedOs,
            SandboxUnavailableError::UnsupportedOs,
        ),
        (
            "no landlock writes",
            &writes_all_scopes,
            KernelSupport::NoLandlock,
            SandboxUnavailableError::NoLandlock,
        ),
        (
            "no landlock full",
            &full_all_scopes,
            KernelSupport::NoLandlock,
            SandboxUnavailableError::NoLandlock,
        ),
        (
            "pre-v3 missing write support in writes",
            &writes_all_scopes,
            pre_v3,
            SandboxUnavailableError::MissingWriteSupport,
        ),
        (
            "pre-v3 missing write support in full",
            &full_all_scopes,
            pre_v3,
            SandboxUnavailableError::MissingWriteSupport,
        ),
        (
            "write-only kernel refused for full",
            &full_all_scopes,
            write_only,
            SandboxUnavailableError::MissingReadSupport,
        ),
    ];

    for &(name, rules, support, expected) in refusal_cases {
        let err = decide(rules, support).expect_err(&format!("case {name:?} must be refused"));
        assert_eq!(err, expected, "case {name:?}");
    }

    // Acceptance cases.
    let ok_cases: &[(&str, &SandboxRules, KernelSupport, &[SandboxScope], &str)] = &[
        (
            "write-only kernel accepts writes",
            &writes_all_scopes,
            write_only,
            &[],
            "sandbox: writes (files)",
        ),
        (
            "files-only ABI in writes",
            &writes_all_scopes,
            files_only,
            &[],
            "sandbox: writes (files)",
        ),
        (
            "files-only ABI in full",
            &full_all_scopes,
            files_only,
            &[],
            "sandbox: full (files)",
        ),
        (
            "signals only in full",
            &full_all_scopes,
            signals_only,
            &[SandboxScope::Signals],
            "sandbox: full (files, signals)",
        ),
        (
            "abstract sockets only in full",
            &full_all_scopes,
            abstract_only,
            &[SandboxScope::AbstractSockets],
            "sandbox: full (files, abstract_sockets)",
        ),
        (
            "unix_paths only in full",
            &full_all_scopes,
            unix_paths_only,
            &[SandboxScope::UnixPaths],
            "sandbox: full (files, unix_paths)",
        ),
        (
            "unix_paths not activated in writes mode even on v9",
            &writes_all_scopes,
            abi_v9,
            &[SandboxScope::Signals, SandboxScope::AbstractSockets],
            "sandbox: writes (files, signals, abstract_sockets)",
        ),
        (
            "ABI v8 in full",
            &full_all_scopes,
            abi_v8,
            &[SandboxScope::Signals, SandboxScope::AbstractSockets],
            "sandbox: full (files, signals, abstract_sockets)",
        ),
        (
            "ABI v9 in full",
            &full_all_scopes,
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
            &full_no_scopes,
            abi_v9,
            &[],
            "sandbox: full (files)",
        ),
    ];

    for &(name, rules, support, expected_scopes, expected_line) in ok_cases {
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
