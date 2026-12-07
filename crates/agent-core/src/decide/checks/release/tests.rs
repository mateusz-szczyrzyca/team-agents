use super::*;
use crate::decide::checks::{Change, CrateVersion, Judge, Lines};
use crate::fragment::FragmentReason;
use crate::repo_path::PathPattern;

fn path(text: &str) -> RepoPath {
    text.parse().unwrap()
}
fn file(text: &str) -> FileChange {
    FileChange {
        path: path(text),
        change: Change::Modified,
        lines: Lines::Text { added: 1, removed: 1 },
    }
}
fn settings() -> Release {
    Release {
        whatsnew: path("WhatsNew.md"),
        fragment: path("changes/next.md"),
        tags: vec!["agent".into(), "agent-core".into(), "agentbus".into()],
    }
}
fn rules() -> Checks {
    Checks {
        test_paths: vec!["**/tests.rs".parse::<PathPattern>().unwrap()].try_into().unwrap(),
        code_paths: vec!["**/*.rs".parse::<PathPattern>().unwrap()].try_into().unwrap(),
        protected_paths: PathPatterns::default(),
    }
}
fn version() -> CrateVersion {
    CrateVersion {
        major: 0,
        minor: 10,
        patch: 0,
    }
}
fn versions() -> Vec<DirVersions> {
    vec![DirVersions {
        dir: path("crates/agent-core"),
        base: Some(version()),
        head: Some(version()),
    }]
}
fn text(pathname: &str, base: &str, head: &str) -> ReleaseText {
    ReleaseText {
        path: path(pathname),
        base: base.into(),
        head: head.into(),
    }
}
fn fragment(notes: &str) -> ReleaseText {
    text("changes/next.md", "", notes)
}
fn check(files: &[FileChange], texts: &[ReleaseText], enabled: bool) -> Vec<Issue> {
    let settings = settings();
    let release = ReleaseRound {
        settings: &settings,
        texts,
    };
    let versioned = vec!["crates/*".parse::<PathPattern>().unwrap()].try_into().unwrap();
    let rules = rules();
    let versions = versions();
    version_or_release_issues(
        &VersionRound {
            versioned: &versioned,
            rules: &rules,
            files,
            versions: &versions,
            target: &[],
        },
        enabled.then_some(&release),
    )
}

#[test]
fn release_checks_require_a_changed_fragment_when_code_changes() {
    assert_eq!(
        check(&[file("crates/agent-core/src/lib.rs")], &[], true),
        vec![Issue::ReleaseFragmentMissing {
            fragment: path("changes/next.md"),
            whatsnew: path("WhatsNew.md")
        }]
    );
}

#[test]
fn release_checks_report_syntax_errors_and_tag_mismatches() {
    let files = [file("crates/agent-core/src/lib.rs"), file("changes/next.md")];
    assert_eq!(
        check(&files, &[fragment("### Other\n")], true),
        vec![Issue::ReleaseFragmentInvalid {
            fragment: path("changes/next.md"),
            line: 1,
            reason: FragmentReason::UnknownHeading
        }]
    );
    assert_eq!(
        check(&files, &[fragment("### Bug fixes\n- [agent] Fixed.\n")], true),
        vec![Issue::ReleaseFragmentTags {
            fragment: path("changes/next.md"),
            missing: vec!["agent-core".into()],
            extra: vec!["agent".into()]
        }]
    );
}

#[test]
fn release_checks_accept_notes_without_a_version_raise_and_legacy_still_requires_it() {
    let files = [file("crates/agent-core/src/lib.rs"), file("changes/next.md")];
    assert_eq!(
        check(
            &files,
            &[fragment("### Enhancements\n- [agent-core] Improved.\n")],
            true
        ),
        vec![]
    );
    assert_eq!(
        check(&files, &[], false),
        vec![Issue::VersionNotRaised {
            dir: path("crates/agent-core"),
            base: version(),
            head: version()
        }]
    );
}

#[test]
fn release_checks_reserve_history_and_workspace_package_version_lines() {
    let manifest = "[package]\nname = \"agent-core\"\nversion = \"0.10.0\"\n";
    let lock = "version = 4\n\n[[package]]\nname = \"agent-core\"\nversion = \"0.10.0\"\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\nsource = \"registry+https://example.com/index\"\n";
    for (name, base, head) in [
        ("WhatsNew.md", "History\n", "Changed history\n".to_owned()),
        (
            "crates/agent-core/Cargo.toml",
            manifest,
            manifest.replace("0.10.0", "0.11.0"),
        ),
        ("Cargo.lock", lock, lock.replace("0.10.0", "0.11.0")),
        ("Cargo.lock", lock, lock.replace("version = \"0.10.0\"\n", "")),
        (
            "crates/agent-core/Cargo.toml",
            manifest,
            manifest.replace("version = \"0.10.0\"\n", ""),
        ),
    ] {
        assert_eq!(
            check(&[file(name)], &[text(name, base, &head)], true),
            vec![Issue::ReleaseFileTouched { path: path(name) }],
            "{name}"
        );
    }
    assert_eq!(
        check(
            &[file("Cargo.lock")],
            &[text("Cargo.lock", lock, &lock.replace("1.0.0", "1.1.0"))],
            true
        ),
        vec![]
    );
    assert_eq!(
        check(
            &[file("crates/agent-core/Cargo.toml")],
            &[text(
                "crates/agent-core/Cargo.toml",
                manifest,
                &format!("{manifest}description = \"edited\"\n")
            )],
            true
        ),
        vec![]
    );
}

#[test]
fn release_checks_use_test_paths_and_renamed_source_paths() {
    assert_eq!(check(&[file("crates/agent-core/tests.rs")], &[], true), vec![]);
    let mut renamed = file("outside/lib.rs");
    renamed.change = Change::Renamed {
        from: path("crates/agent-core/src/lib.rs"),
    };
    assert_eq!(
        check(&[renamed], &[], true),
        vec![Issue::ReleaseFragmentMissing {
            fragment: path("changes/next.md"),
            whatsnew: path("WhatsNew.md")
        }]
    );
}

#[test]
fn release_issues_are_actionable_team_issues_with_path_subjects() {
    let issues = [
        Issue::ReleaseFragmentMissing {
            fragment: path("changes/next.md"),
            whatsnew: path("WhatsNew.md"),
        },
        Issue::ReleaseFragmentInvalid {
            fragment: path("changes/next.md"),
            line: 1,
            reason: FragmentReason::InvalidBullet,
        },
        Issue::ReleaseFragmentTags {
            fragment: path("changes/next.md"),
            missing: vec![],
            extra: vec![],
        },
        Issue::ReleaseFileTouched {
            path: path("Cargo.lock"),
        },
    ];
    for issue in &issues {
        assert_eq!(issue.judge(), Judge::Team);
        assert_eq!(issue.allowed_beforehand(&[]), None);
        assert_eq!(
            issue.subject(),
            crate::decide::checks::Subject::Path(match issue {
                Issue::ReleaseFileTouched { path } => path.clone(),
                _ => path("changes/next.md"),
            })
        );
    }
    let expected = issues.to_vec();
    assert_eq!(crate::decide::checks::commits::split(issues.into()).rest, expected);
    assert_ne!(expected[0].kind(), expected[1].kind());
}

#[test]
fn release_checks_protect_all_workspace_lock_versions_regardless_of_directory_name() {
    let lock = "version = 4\n\n[[package]]\nname = \"different-package-name\"\nversion = \"0.10.0\"\n";
    assert_eq!(
        check(
            &[file("Cargo.lock")],
            &[text("Cargo.lock", lock, &lock.replace("0.10.0", "0.11.0"))],
            true,
        ),
        vec![Issue::ReleaseFileTouched {
            path: path("Cargo.lock")
        }],
    );
}

#[test]
fn a_package_header_with_a_comment_still_guards_the_version_line() {
    let name = "crates/agent-core/Cargo.toml";
    let manifest = "[package] # the crate\nname = \"agent-core\"\nversion = \"0.10.0\"\n";

    assert_eq!(
        check(
            &[file(name)],
            &[text(name, manifest, &manifest.replace("0.10.0", "0.11.0"))],
            true
        ),
        vec![Issue::ReleaseFileTouched { path: path(name) }]
    );
}

#[test]
fn reserved_release_issues_flag_a_whatsnew_manifest_or_lock_version_change_after_a_release() {
    let texts = vec![
        text("WhatsNew.md", "## agent 0.1.0\n", "## agent 0.2.0\n"),
        text(
            "crates/agent-core/Cargo.toml",
            "[package]\nname = \"agent-core\"\nversion = \"0.10.0\"\n",
            "[package]\nname = \"agent-core\"\nversion = \"0.11.0\"\n",
        ),
        text(
            "Cargo.lock",
            "[[package]]\nname = \"agent-core\"\nversion = \"0.10.0\"\n",
            "[[package]]\nname = \"agent-core\"\nversion = \"0.11.0\"\n",
        ),
    ];
    assert_eq!(
        reserved_release_issues(&settings(), &[path("crates/agent-core")], &texts),
        vec![
            Issue::ReleaseFileTouched {
                path: path("WhatsNew.md"),
            },
            Issue::ReleaseFileTouched {
                path: path("crates/agent-core/Cargo.toml"),
            },
            Issue::ReleaseFileTouched {
                path: path("Cargo.lock"),
            },
        ]
    );
}

#[test]
fn reserved_release_issues_ignore_the_fragment_and_a_manifest_without_a_version_change() {
    let texts = vec![
        fragment("### Bug fixes\n- [agent-core] A fix.\n"),
        text(
            "crates/agent-core/Cargo.toml",
            "[package]\nname = \"agent-core\"\nversion = \"0.10.0\"\n\n[dependencies]\n",
            "[package]\nname = \"agent-core\"\nversion = \"0.10.0\"\n\n[dependencies]\nserde = \"1\"\n",
        ),
    ];
    assert_eq!(
        reserved_release_issues(&settings(), &[path("crates/agent-core")], &texts),
        Vec::new()
    );
}

// Rule: a branch that changes the code of no versioned crate has no release, so its fragment is to be removed (#672).
#[test]
fn a_fragment_on_a_branch_without_crate_code_is_to_be_removed() {
    let files = [file("README.long.md"), file("changes/next.md")];
    assert_eq!(
        check(
            &files,
            &[fragment("### Enhancements\n- [agent] [agent-core] Documented.\n")],
            true
        ),
        vec![Issue::ReleaseFragmentWithoutCode {
            fragment: path("changes/next.md")
        }]
    );
}

#[test]
fn an_invalid_fragment_on_a_branch_without_crate_code_is_to_be_removed_too() {
    let files = [file("docs/log.md"), file("changes/next.md")];
    assert_eq!(
        check(&files, &[fragment("### Other\n")], true),
        vec![Issue::ReleaseFragmentWithoutCode {
            fragment: path("changes/next.md")
        }]
    );
}

#[test]
fn a_branch_without_crate_code_and_without_a_fragment_has_no_release_issue() {
    assert_eq!(check(&[file("README.long.md")], &[], true), vec![]);
}

#[test]
fn a_fragment_without_code_is_judged_by_the_team() {
    use crate::decide::checks::{IssueKind, Subject};
    let issue = Issue::ReleaseFragmentWithoutCode {
        fragment: path("changes/next.md"),
    };
    assert_eq!(issue.judge(), Judge::Team);
    assert_eq!(issue.kind(), IssueKind::ReleaseFragmentWithoutCode);
    assert_eq!(issue.subject(), Subject::Path(path("changes/next.md")));
}
