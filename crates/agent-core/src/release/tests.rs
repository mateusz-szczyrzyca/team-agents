use super::*;

/// Copy of this repository's `crates/agent/Cargo.toml` at baseline.
const REAL_AGENT_MANIFEST: &str = r#"[package]
name = "agent"
description = "The agent command: CLI commands and the daemon"
version = "0.246.0"
edition.workspace = true
rust-version.workspace = true
license.workspace = true
publish.workspace = true

[dependencies]
agent-core.workspace = true
agent-runtime.workspace = true
agent-web.workspace = true
clap.workspace = true
# The daemon watches the questions files for the human's saves: inotify only, without the default features.
notify.workspace = true
# The daemon draws its IDs from the operating system's entropy: `sys_rng` and `std_rng` give `StdRng::try_from_rng`.
rand = { workspace = true, features = ["std", "std_rng", "sys_rng"] }
# `process` for the user ID of the daemon, which names the runtime directory of its session, and for the SIGTERM the tests
# send to a daemon they started.
rustix.workspace = true
serde_json.workspace = true
thiserror.workspace = true
# `local-offset`: a reset time without a zone in a provider's message is read in the machine's time zone.
time = { workspace = true, features = ["local-offset"] }
# `net` for the daemon's Unix socket and its client, `signal` for SIGTERM and SIGINT, `rt` and `time` come from the workspace.
tokio = { workspace = true, features = ["net", "signal"] }
tokio-util.workspace = true
tracing.workspace = true
tracing-subscriber.workspace = true

[dev-dependencies]
rusqlite.workspace = true
tempfile.workspace = true
# `test-util` for the paused clock of the timeout tests.
tokio = { workspace = true, features = ["net", "signal", "test-util"] }

[lints]
workspace = true
"#;

const fn ver(major: u64, minor: u64, patch: u64) -> CrateVersion {
    CrateVersion { major, minor, patch }
}

#[test]
fn raise_manifest_replaces_only_package_version_in_real_agent_manifest() {
    let updated = raise_manifest(REAL_AGENT_MANIFEST, ver(0, 247, 0)).expect("raise real manifest");
    let expected = REAL_AGENT_MANIFEST.replacen(r#"version = "0.246.0""#, r#"version = "0.247.0""#, 1);
    assert_eq!(updated, expected);
}

#[test]
fn raise_manifest_preserves_inline_comment_spacing_and_crlf() {
    let manifest = "[package]\r\nname = \"demo\"\r\n  version  =  \"1.2.3\"  # keep me\r\n";
    let updated = raise_manifest(manifest, ver(1, 3, 0)).expect("raise crlf manifest");
    assert_eq!(
        updated,
        "[package]\r\nname = \"demo\"\r\n  version  =  \"1.3.0\"  # keep me\r\n"
    );
}

#[test]
fn raise_manifest_ignores_version_lines_outside_package_table() {
    let manifest = "\
[workspace.package]
version = \"9.9.9\"

[package]
name = \"demo\"
version = \"0.1.0\"

[package.metadata]
version = \"8.8.8\"

[dependencies]
foo = { version = \"1.0.0\" }
";
    let expected = "\
[workspace.package]
version = \"9.9.9\"

[package]
name = \"demo\"
version = \"0.2.0\"

[package.metadata]
version = \"8.8.8\"

[dependencies]
foo = { version = \"1.0.0\" }
";
    let updated = raise_manifest(manifest, ver(0, 2, 0)).expect("raise package version only");
    assert_eq!(updated, expected);
}

#[test]
fn raise_manifest_rejects_missing_package_or_missing_version() {
    let no_package = "[workspace]\nmembers = [\"crates/a\"]\n";
    assert_eq!(
        raise_manifest(no_package, ver(0, 1, 0)),
        Err(ReleaseError::MissingManifestVersion)
    );

    let inherited = "[package]\nname = \"demo\"\nversion.workspace = true\n";
    assert_eq!(
        raise_manifest(inherited, ver(0, 1, 0)),
        Err(ReleaseError::MissingManifestVersion)
    );
}

#[test]
fn raise_manifest_rejects_non_semver_or_table_version() {
    let table_version = "[package]\nname = \"demo\"\nversion = { workspace = true }\n";
    assert_eq!(
        raise_manifest(table_version, ver(0, 1, 0)),
        Err(ReleaseError::InvalidManifestVersion {
            found: "{ workspace = true }".to_owned(),
        })
    );

    let bad_semver = "[package]\nname = \"demo\"\nversion = \"1.2\"\n";
    assert_eq!(
        raise_manifest(bad_semver, ver(0, 1, 0)),
        Err(ReleaseError::InvalidManifestVersion {
            found: "\"1.2\"".to_owned(),
        })
    );
}

#[test]
fn raise_manifest_rejects_duplicate_package_version() {
    let dup = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nversion = \"0.2.0\"\n";
    assert_eq!(
        raise_manifest(dup, ver(0, 3, 0)),
        Err(ReleaseError::DuplicateManifestVersion)
    );
}

#[test]
fn raise_manifest_preserves_non_ascii_comments_and_description() {
    let manifest = "# Komentarz: żółć — 日本語\n[package]\nname = \"demo\"\ndescription = \"Narzędzie — ツール\"\nversion = \"0.4.0\" # wersja\n";
    let updated = raise_manifest(manifest, ver(0, 5, 0)).expect("raise non-ascii manifest");
    assert_eq!(
        updated,
        "# Komentarz: żółć — 日本語\n[package]\nname = \"demo\"\ndescription = \"Narzędzie — ツール\"\nversion = \"0.5.0\" # wersja\n"
    );
}

/// Real excerpt of this repository's `Cargo.lock` with added registry packages matching workspace crate names.
const REAL_LOCK_EXCERPT: &str = r#"# This file is automatically @generated by Cargo.
# It is not intended for manual editing.
version = 4

[[package]]
name = "agent"
version = "0.246.0"
dependencies = [
 "agent-core",
 "agent-runtime",
 "agent-web",
 "clap",
 "notify",
 "rand",
 "rusqlite",
 "rustix",
 "serde_json",
 "tempfile",
 "thiserror",
 "time",
 "tokio",
 "tokio-util",
 "tracing",
 "tracing-subscriber",
]

[[package]]
name = "agent"
version = "0.246.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "0000000000000000000000000000000000000000000000000000000000000001"

[[package]]
name = "agent-core"
version = "0.222.0"
dependencies = [
 "rand",
 "serde",
 "serde_json",
 "strum",
 "thiserror",
 "time",
 "toml",
]

[[package]]
name = "agent-runtime"
version = "0.181.0"
dependencies = [
 "agent-core",
 "rand",
 "reqwest",
 "rusqlite",
 "rustix",
 "serde",
 "serde_json",
 "strum",
 "tempfile",
 "thiserror",
 "time",
 "tokio",
 "tokio-util",
 "tracing",
 "tracing-subscriber",
]

[[package]]
name = "agent-runtime"
version = "0.181.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "0000000000000000000000000000000000000000000000000000000000000002"

[[package]]
name = "agent-web"
version = "0.136.0"
dependencies = [
 "agent-core",
 "agent-runtime",
 "axum",
 "clap",
 "notify",
 "reqwest",
 "rustix",
 "serde_json",
 "tempfile",
 "thiserror",
 "time",
 "tokio",
 "tokio-util",
 "tracing",
 "tracing-subscriber",
]

[[package]]
name = "anstyle"
version = "1.0.14"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "940b3a0ca603d1eade50a4846a2afffd5ef57a9feac2c0e2ec2e14f9ead76000"
"#;

fn bump(name: &str, old: CrateVersion, new: CrateVersion) -> RaisedCrate {
    RaisedCrate {
        name: name.to_owned(),
        old,
        new,
    }
}

#[test]
fn raise_lock_updates_workspace_crates_and_leaves_registry_package_unchanged() {
    let crates = [
        bump("agent", ver(0, 246, 0), ver(0, 247, 0)),
        bump("agent-runtime", ver(0, 181, 0), ver(0, 182, 0)),
    ];
    let updated = raise_lock(REAL_LOCK_EXCERPT, &crates).expect("raise workspace crates in lock");
    let expected = REAL_LOCK_EXCERPT
        .replacen(
            "name = \"agent\"\nversion = \"0.246.0\"\ndependencies",
            "name = \"agent\"\nversion = \"0.247.0\"\ndependencies",
            1,
        )
        .replacen(
            "name = \"agent-runtime\"\nversion = \"0.181.0\"\ndependencies",
            "name = \"agent-runtime\"\nversion = \"0.182.0\"\ndependencies",
            1,
        );
    assert_eq!(updated, expected);
}

#[test]
fn raise_lock_with_empty_crates_returns_input_unchanged() {
    let updated = raise_lock(REAL_LOCK_EXCERPT, &[]).expect("empty raises keep lock unchanged");
    assert_eq!(updated, REAL_LOCK_EXCERPT);
}

#[test]
fn raise_lock_rejects_missing_workspace_crate() {
    let missing = [bump("agent-missing", ver(0, 1, 0), ver(0, 2, 0))];
    assert_eq!(
        raise_lock(REAL_LOCK_EXCERPT, &missing),
        Err(ReleaseError::MissingLockPackage {
            crate_name: "agent-missing".to_owned(),
        })
    );

    // `anstyle` exists only as a registry package (with `source =`), never as a workspace crate.
    let registry_only = [bump("anstyle", ver(1, 0, 14), ver(1, 1, 0))];
    assert_eq!(
        raise_lock(REAL_LOCK_EXCERPT, &registry_only),
        Err(ReleaseError::MissingLockPackage {
            crate_name: "anstyle".to_owned(),
        })
    );
}

#[test]
fn raise_lock_rejects_mismatched_old_version() {
    let wrong_old = [bump("agent", ver(0, 245, 0), ver(0, 246, 0))];
    assert_eq!(
        raise_lock(REAL_LOCK_EXCERPT, &wrong_old),
        Err(ReleaseError::LockVersionMismatch {
            crate_name: "agent".to_owned(),
            expected: ver(0, 245, 0),
            found: ver(0, 246, 0),
        })
    );
}

#[test]
fn raise_lock_rejects_duplicate_crate_request_or_duplicate_workspace_stanza() {
    let dup_request = [
        bump("agent", ver(0, 246, 0), ver(0, 247, 0)),
        bump("agent", ver(0, 246, 0), ver(0, 247, 0)),
    ];
    assert_eq!(
        raise_lock(REAL_LOCK_EXCERPT, &dup_request),
        Err(ReleaseError::DuplicateLockPackage {
            crate_name: "agent".to_owned(),
        })
    );

    let dup_stanza = "\
[[package]]
name = \"agent\"
version = \"0.246.0\"

[[package]]
name = \"agent\"
version = \"0.246.0\"
";
    assert_eq!(
        raise_lock(dup_stanza, &[bump("agent", ver(0, 246, 0), ver(0, 247, 0))]),
        Err(ReleaseError::DuplicateLockPackage {
            crate_name: "agent".to_owned(),
        })
    );
}

#[test]
fn raise_lock_rejects_missing_or_invalid_version_in_workspace_stanza() {
    let no_version = "[[package]]\nname = \"agent\"\n";
    assert_eq!(
        raise_lock(no_version, &[bump("agent", ver(0, 1, 0), ver(0, 2, 0))]),
        Err(ReleaseError::InvalidLockVersion {
            crate_name: "agent".to_owned(),
            found: String::new(),
        })
    );

    let bad_version = "[[package]]\nname = \"agent\"\nversion = \"not-semver\"\n";
    assert_eq!(
        raise_lock(bad_version, &[bump("agent", ver(0, 1, 0), ver(0, 2, 0))]),
        Err(ReleaseError::InvalidLockVersion {
            crate_name: "agent".to_owned(),
            found: "\"not-semver\"".to_owned(),
        })
    );
}

/// Copy of the first 30 lines of this repository's `WhatsNew.md` at baseline.
const REAL_WHATSNEW_HEAD: &str = r#"# What is new in `agent`

Newest first. One entry per version, written by the pull request that raises it — the rule and the form are in
[`AGENTS.md`](AGENTS.md), "Commits and pull requests". Every line names in brackets the crates or modules the
change is in: `[agent]`, `[agent-core]`, `[agent-runtime]`, `[agent-web]`, `[agentbus]`. The entries start with
0.16.0; what came before is in the merged pull requests.

From PR #271 every crate has a version of its own: a pull request raises by `0.1.0` the version of each crate whose
code it changes, and only those, and the heading names them (`## agent 0.109.0 · agent-core 0.109.0 — ...`). Until
0.108.0 the four crates shared one version, and the heading gave that one.

## agent 0.246.0 · agent-core 0.222.0 · agent-runtime 0.181.0 — 06.12.2026 — PR #620

### Bug fixes
- [agent] [agent-core] [agent-runtime] A lead that rewrote commits it had already pushed is no longer stuck at "remote has diverged": the harness puts its work back on top of the pushed branch and publishes it.
- [agent] A lead that changed the tree of a commit it had already pushed still gets a refusal, now with its own message that says to put the rewritten commits back on top of the pushed head and never to force-push.

### Enhancements
- [agent] [agent-core] The lead and developer prompts now say never to rewrite commits that were already pushed.

## agent 0.245.0 — 06.12.2026 — PR #617

### Bug fixes
- [agent] A member that finished every step of its plan is no longer reported as stuck, and a stuck member is announced to you once per item.

## agent 0.244.0 · agent-core 0.221.0 — 06.12.2026 — PR #616

### Bug fixes
- [agent] [agent-core] The correction of a fix response no longer asks about findings it then refuses as unknown.
- [agent] [agent-core] Your answers are no longer refused as written by the agent when its run only read the questions file.
"#;

#[test]
fn prepend_entry_inserts_before_first_h2_in_real_whatsnew_head() {
    let entry = "\
## agent 0.247.0 — 06.12.2026 — PR #622

### Enhancements
- [agent] Automated release edits raise crate versions right before merge.
";
    let updated = prepend_entry(REAL_WHATSNEW_HEAD, entry).expect("prepend entry to real WhatsNew head");
    let expected = REAL_WHATSNEW_HEAD.replacen(
        "## agent 0.246.0",
        "## agent 0.247.0 — 06.12.2026 — PR #622\n\n### Enhancements\n- [agent] Automated release edits raise crate versions right before merge.\n\n## agent 0.246.0",
        1,
    );
    assert_eq!(updated, expected);
}

#[test]
fn prepend_entry_appends_after_introduction_when_no_h2_exists() {
    let intro_only = "# What is new\n\nIntro paragraph.\n\n### Notes\nStill intro.\n";
    let entry = "## agent 0.1.0 — 06.12.2026 — PR #1\n\n### New features\n- [agent] First release.\n";
    let updated = prepend_entry(intro_only, entry).expect("prepend after intro");
    assert_eq!(
        updated,
        "# What is new\n\nIntro paragraph.\n\n### Notes\nStill intro.\n\n## agent 0.1.0 — 06.12.2026 — PR #1\n\n### New features\n- [agent] First release.\n"
    );
}

#[test]
fn prepend_entry_handles_empty_whatsnew_or_no_introduction() {
    let entry = "## agent 0.1.0 — 06.12.2026 — PR #1\n\n### Bug fixes\n- [agent] Fix.\n";
    let into_empty = prepend_entry("", entry).expect("prepend into empty file");
    assert_eq!(into_empty, entry);

    let no_intro = "## agent 0.0.1 — 05.12.2026 — PR #1\n\n### Bug fixes\n- [agent] Old.\n";
    let prepended = prepend_entry(no_intro, entry).expect("prepend before leading h2");
    assert_eq!(prepended, format!("{entry}\n{no_intro}"));
}

#[test]
fn prepend_entry_rejects_empty_or_whitespace_entry() {
    assert_eq!(prepend_entry(REAL_WHATSNEW_HEAD, ""), Err(ReleaseError::EmptyEntry));
    assert_eq!(
        prepend_entry(REAL_WHATSNEW_HEAD, "  \n\t\n"),
        Err(ReleaseError::EmptyEntry)
    );
}

#[test]
fn prepend_entry_preserves_non_ascii_text() {
    let whatsnew = "# Nowości — 新機能\n\nWprowadzenie.\n\n## agent 0.1.0 — 01.12.2026 — PR #1\n";
    let entry = "## agent 0.2.0 — 06.12.2026 — PR #2\n\n### Bug fixes\n- [agent] Poprawka żółć — 修正。\n";
    let updated = prepend_entry(whatsnew, entry).expect("prepend non-ascii entry");
    assert_eq!(
        updated,
        "# Nowości — 新機能\n\nWprowadzenie.\n\n## agent 0.2.0 — 06.12.2026 — PR #2\n\n### Bug fixes\n- [agent] Poprawka żółć — 修正。\n\n## agent 0.1.0 — 01.12.2026 — PR #1\n"
    );
}

fn path(raw: &str) -> RepoPath {
    raw.parse().expect("valid repo path")
}

#[test]
fn raised_crates_raises_only_changed_dirs_using_raised_minor() {
    let base_versions = [
        BaseCrateVersion {
            dir: path("crates/agent"),
            name: "agent".to_owned(),
            version: ver(0, 224, 3),
        },
        BaseCrateVersion {
            dir: path("crates/agent-core"),
            name: "agent-core".to_owned(),
            version: ver(0, 222, 0),
        },
        BaseCrateVersion {
            dir: path("crates/agent-runtime"),
            name: "agent-runtime".to_owned(),
            version: ver(0, 171, 0),
        },
    ];
    let changed = [
        path("crates/agent-runtime"),
        path("docs"),
        path("crates/agent"),
        path("crates/agent"),
    ];
    let raised = raised_crates(&changed, &base_versions);
    assert_eq!(
        raised,
        vec![
            bump("agent", ver(0, 224, 3), ver(0, 225, 0)),
            bump("agent-runtime", ver(0, 171, 0), ver(0, 172, 0)),
        ]
    );
}

#[test]
fn raised_crates_returns_empty_when_no_dirs_match() {
    let base_versions = [BaseCrateVersion {
        dir: path("crates/agent-core"),
        name: "agent-core".to_owned(),
        version: ver(0, 222, 0),
    }];
    assert_eq!(raised_crates(&[], &base_versions), Vec::new());
    assert_eq!(raised_crates(&[path("docs")], &base_versions), Vec::new());
}

fn configured_tags() -> Vec<String> {
    ["agent", "agent-core", "agent-runtime", "agent-web", "agentbus"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

fn pr(number: u32) -> PrNumber {
    PrNumber::new(std::num::NonZeroU32::new(number).expect("non-zero PR number"))
}

fn calendar_date(year: i32, month: time::Month, day: u8) -> Date {
    Date::from_calendar_date(year, month, day).expect("valid calendar date")
}

#[test]
fn whatsnew_entry_matches_literal_expected_text_for_agent_and_runtime() {
    let tags = configured_tags();
    let fragment = crate::fragment::parse_fragment(
        "### Enhancements\n- [agent] [agent-runtime] The harness raises crate versions and writes WhatsNew entries before merge.\n",
        &tags,
    )
    .expect("valid fragment");
    let raised = [
        bump("agent-runtime", ver(0, 171, 0), ver(0, 172, 0)),
        bump("agent", ver(0, 224, 0), ver(0, 225, 0)),
    ];
    let entry = whatsnew_entry(
        &raised,
        &tags,
        calendar_date(2026, time::Month::December, 4),
        pr(582),
        &fragment,
    );
    let expected = "\
## agent 0.225.0 · agent-runtime 0.172.0 — 04.12.2026 — PR #582

### Enhancements
- [agent] [agent-runtime] The harness raises crate versions and writes WhatsNew entries before merge.
";
    assert_eq!(entry, expected);
}

#[test]
fn whatsnew_entry_renders_all_present_sections_in_standard_order_and_omits_empty_ones() {
    let tags = configured_tags();
    let fragment = crate::fragment::parse_fragment(
        "\
### Configuration
- [agent] **Action:** Set `[repos.NAME.release]` to enable automated release commits.

### New features
- [agent-core] Pure release text helpers for manifests, lockfiles, and release notes.

### Bug fixes
- [agent-core] [agent-runtime] Fixed stale version conflicts between queued PRs.
",
        &tags,
    )
    .expect("valid multi-section fragment");
    let raised = [
        bump("agent-runtime", ver(0, 181, 0), ver(0, 182, 0)),
        bump("agent-core", ver(0, 222, 0), ver(0, 223, 0)),
        bump("agent", ver(0, 246, 0), ver(0, 247, 0)),
    ];
    let entry = whatsnew_entry(
        &raised,
        &tags,
        calendar_date(2026, time::Month::December, 6),
        pr(625),
        &fragment,
    );
    let expected = "\
## agent 0.247.0 · agent-core 0.223.0 · agent-runtime 0.182.0 — 06.12.2026 — PR #625

### New features
- [agent-core] Pure release text helpers for manifests, lockfiles, and release notes.

### Bug fixes
- [agent-core] [agent-runtime] Fixed stale version conflicts between queued PRs.

### Configuration
- [agent] **Action:** Set `[repos.NAME.release]` to enable automated release commits.
";
    assert_eq!(entry, expected);
}

#[test]
fn whatsnew_entry_prepends_cleanly_into_real_whatsnew_head() {
    let tags = configured_tags();
    let fragment = crate::fragment::parse_fragment(
        "### Enhancements\n- [agent] [agent-runtime] Queue merges raise versions automatically.\n",
        &tags,
    )
    .expect("valid fragment");
    let raised = [
        bump("agent", ver(0, 246, 0), ver(0, 247, 0)),
        bump("agent-runtime", ver(0, 181, 0), ver(0, 182, 0)),
    ];
    let entry = whatsnew_entry(
        &raised,
        &tags,
        calendar_date(2026, time::Month::December, 6),
        pr(626),
        &fragment,
    );
    let updated = prepend_entry(REAL_WHATSNEW_HEAD, &entry).expect("prepend rendered entry");
    let expected = REAL_WHATSNEW_HEAD.replacen("## agent 0.246.0", &format!("{entry}\n## agent 0.246.0"), 1);
    assert_eq!(updated, expected);
}
